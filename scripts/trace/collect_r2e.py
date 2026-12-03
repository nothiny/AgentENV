#!/usr/bin/env python3
"""Collect timed agentic-RL rollouts with rLLM's rollout engine on R2E-Gym.

The rollout loop is rLLM's own AgentExecutionEngine (the engine DeepSWE was
trained with, rllm v0.2.x examples/swe/train_deepswe_32b.sh); this script
only adds timestamps around the LLM call and every environment operation,
and schedules episodes like a GRPO trainer does:

  sync   per training step: B tasks x G rollouts start together; the next
         step starts when all of them have finished (verl/rLLM default).
  async  B*G slots kept full; a finished rollout is replaced at once
         (AReaL/slime-style); G rollouts of a task are submitted together.

  collect_r2e.py --base-url http://127.0.0.1:8000/v1 --model agentica-org/DeepSWE-Preview \
      --mode sync --tasks 100 --B 1 --G 8 --out runs/deepswe-sync

  collect_r2e.py ... --dry-run     # fake LLM + fake sandbox: tests this file only

Writes, appending as episodes finish (safe to Ctrl-C and resume with --resume):

  OUT.raw.jsonl     one record per episode (R2E-Gym rollout schema plus a
                    "collect" block with epoch-ms timestamps)
  OUT.meta.json     configuration (see paper/trace-format.md, section 3)
  OUT.samples.csv   vLLM load and TTFT/queue histograms every second; sandbox cgroup
                    memory (anon, file, current) every --mem-every s

Then: r2e2trace.py OUT.raw.jsonl --out OUT --meta OUT.meta.json --r2e-src R2E-Gym/
"""

import argparse
import asyncio
import csv
import hashlib
import json
import os
import platform
import random
import re
import subprocess
import sys
import threading
import time
import types
import urllib.request
from pathlib import Path

DEEPSWE = dict(max_steps=50, trajectory_timeout=5400, step_timeout=90, reward_timeout=300,
               max_prompt_length=4096, max_response_length=32768, temperature=1.0)


def now_ms():
    return time.time() * 1000.0


# --------------------------------------------------------------------------
# Timing log shared by the engine and env subclasses: key -> record
# --------------------------------------------------------------------------
class Log:
    def __init__(self):
        self.lock = threading.Lock()
        self.recs = {}
        self.slot_key = {}  # engine slot index -> episode key (for termination messages)

    def get(self, key):
        with self.lock:
            return self.recs.setdefault(key, {"llm": [], "env": [], "collect": {}})


LOG = Log()
OPTS = {}  # env construction options, set in main()


# --------------------------------------------------------------------------
# Sandbox memory from the container's cgroup (v2). anon and file are kept
# apart: page cache is reclaimable, anonymous memory is what parking frees.
# --------------------------------------------------------------------------
def cgroup_dir(pid):
    try:
        for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines():
            if line.startswith("0::"):
                d = "/sys/fs/cgroup" + line[3:]
                return d if os.path.exists(d + "/memory.stat") else None
    except OSError:
        return None
    return None


def cg_mem(d):
    """{anon, file, shmem, cur, peak} in bytes, or None. peak (memory.peak) is the
    high-water mark since the container started (kernel >= 5.19; not reset per step)."""
    if not d:
        return None
    try:
        st = dict(l.split() for l in Path(d, "memory.stat").read_text().splitlines())
        m = {"anon": int(st.get("anon", 0)), "file": int(st.get("file", 0)), "shmem": int(st.get("shmem", 0)),
             "cur": int(Path(d, "memory.current").read_text())}
        try:
            m["peak"] = int(Path(d, "memory.peak").read_text())
        except (OSError, ValueError):
            m["peak"] = None
        return m
    except (OSError, ValueError):
        return None


def container_info(rt):
    """Container id, cgroup dir and image digest of an R2E DockerRuntime (best effort)."""
    info = {}
    ctr = getattr(rt, "container", None)
    if ctr is None:
        return info
    try:
        ctr.reload()
        info["container_id"] = ctr.id
        info["cgroup"] = cgroup_dir(ctr.attrs["State"]["Pid"])
        info["image_id"] = ctr.attrs.get("Image")
        img = rt.client.images.get(ctr.attrs.get("Image"))
        info["image_digests"] = img.attrs.get("RepoDigests") or []
    except Exception as e:  # noqa: BLE001
        info["info_error"] = repr(e)[:200]
    return info


def wrap_rollout_engine(eng):
    """Time every call to the rollout engine (the HTTP request to vLLM).

    rLLM's AgentExecutionEngine.get_model_response calls
    rollout_engine.get_model_response(prompt, application_id=..., ...), and
    execute_tasks passes the task index as application_id; eng._keys maps it
    to the episode key. The ModelOutput carries vLLM's token counts.
    """
    inner = eng.rollout_engine.get_model_response

    async def timed(prompt, *a, application_id=None, **kw):
        key = eng._keys[application_id]
        t0, out, err = now_ms(), None, None
        try:
            out = await inner(prompt, *a, application_id=application_id, **kw)
            return out
        except BaseException as e:  # recorded, then re-raised
            err = repr(e)[:300]
            raise
        finally:
            LOG.get(key)["llm"].append({"t0": t0, "t1": now_ms(), "err": err,
                                        "tok_in": getattr(out, "prompt_length", None),
                                        "tok_out": getattr(out, "completion_length", None),
                                        "finish": getattr(out, "finish_reason", None)})

    eng.rollout_engine.get_model_response = timed


def make_classes(dry):
    """Return (EngineClass, EnvClass, AgentClass, Action) — real rLLM/R2E or fakes."""
    if dry:
        return fake_classes()
    from rllm.agents.swe_agent import SWEAgent
    from rllm.engine import agent_execution_engine as aee
    from rllm.engine.agent_execution_engine import AgentExecutionEngine
    from rllm.environments.swe.swe import SWEEnv
    from r2egym.agenthub.action import Action

    # Termination reasons are only printed by rLLM; capture them.
    orig_print = aee.colorful_print
    pat = re.compile(r"Trajectory (\d+) completed due to: (\w+)")

    def colorful_print(msg, *a, **kw):
        m = pat.search(str(msg))
        if m:
            key = LOG.slot_key.get(int(m.group(1)))
            if key:
                LOG.get(key)["collect"]["end"] = m.group(2).lower()
        return orig_print(msg, *a, **kw)

    aee.colorful_print = colorful_print

    class TimedEngine(AgentExecutionEngine):
        def __init__(self, *a, **kw):
            super().__init__(*a, **kw)
            wrap_rollout_engine(self)

    class TimedSWEEnv(SWEEnv):
        @staticmethod
        def from_dict(extra_info):
            if isinstance(extra_info, str):
                extra_info = json.loads(extra_info)
            entry = dict(extra_info)
            key = entry.pop("_key")
            env = TimedSWEEnv(entry=entry, backend=OPTS["backend"], step_timeout=OPTS["step_timeout"],
                              reward_timeout=OPTS["reward_timeout"], scaffold="r2egym")
            env._key = key
            return env

        def _rec(self):
            return LOG.get(self._key)

        def reset(self):
            c = self._rec()["collect"]
            c["t_reset0"] = now_ms()
            try:
                return super().reset()
            finally:
                c["t_reset1"] = now_ms()
                rt = getattr(self.env, "runtime", None)
                c["container"] = getattr(rt, "container_name", None) or getattr(getattr(rt, "container", None), "name", None)
                c.update(container_info(rt))
                c["mem_ready"] = cg_mem(c.get("cgroup"))

        def step(self, action):
            cg = self._rec()["collect"].get("cgroup")
            mem0 = cg_mem(cg)  # end of the think gap: what an idle (parkable) sandbox holds
            t0 = now_ms()
            a = action if not isinstance(action, str) else Action.from_string(action)
            cmd = a.to_bashcmd() if a.function_name else ""
            out = super().step(action)
            t1 = now_ms()
            mem1 = cg_mem(cg)  # right after the action; peak = high-water mark so far
            obs = out[0]
            # RepoEnv keeps the last Observation; its error_code is "0", "Error: Exit code N" or "-1"
            code = str(getattr(getattr(self.env, "observation", None), "error_code", "")) if cmd else ""
            m = re.search(r"(-?\d+)\s*$", code)
            self._rec()["env"].append({"t0": t0, "t1": t1, "bash_cmd": cmd, "action": a.to_xml_string() if a.function_name else "",
                                       "obs_len": len(obs or ""), "obs_head": (obs or "")[:2000],
                                       "out_sha": hashlib.sha256((obs or "").encode("utf-8", "surrogateescape")).hexdigest()[:16],
                                       "mem0": mem0, "mem1": mem1,
                                       "exit": int(m.group(1)) if m else None, "done": bool(out[2])})
            return out

        def compute_final_reward(self):
            c = self._rec()["collect"]
            c["t_reward0"] = now_ms()
            try:
                return super().compute_final_reward()
            finally:
                c["t_reward1"] = now_ms()

        def close(self):
            c = self._rec()["collect"]
            c["t_close0"] = now_ms()
            try:
                super().close()
            finally:
                c["t_close1"] = now_ms()

    return TimedEngine, TimedSWEEnv, SWEAgent, Action


# --------------------------------------------------------------------------
# Scheduling
# --------------------------------------------------------------------------
def build_engine(Engine, Env, Agent, args, tokenizer, n_slots):
    eng = Engine(
        engine_name="openai", tokenizer=tokenizer,
        sampling_params={"temperature": args.temperature, "model": args.model},
        # OpenAIEngine sends its own `model` and drops the one in sampling_params
        # (rllm v0.2.1 openai_engine.completion), so it has to be given here.
        rollout_engine_args={"model": args.model, "base_url": args.base_url, "api_key": "None"},
        n_parallel_agents=n_slots, max_workers=max(64, 2 * n_slots),
        trajectory_timeout=args.trajectory_timeout, max_steps=args.max_steps,
        max_response_length=args.max_response_length, max_prompt_length=args.max_prompt_length,
        overlong_filter=True, agent_class=Agent, env_class=Env, agent_args={}, env_args={},
    )
    eng._keys = {}
    # map slot -> key at the moment a trajectory starts (for termination messages)
    orig = eng.run_agent_trajectory_async

    async def run(idx, application_id, **kw):
        key = eng._keys[application_id]
        LOG.slot_key[idx] = key
        try:
            return await orig(idx, application_id=application_id, **kw)
        except Exception as e:  # noqa: BLE001
            # rLLM lets an exception (e.g. vLLM unreachable after retries) escape and
            # abort the whole batch. Record it, release the sandbox, keep collecting.
            c = LOG.get(key)["collect"]
            c["end"], c["error"] = "error", repr(e)[:500]
            print(f"!! {key}: {c['error']}", file=sys.stderr, flush=True)
            env = eng.envs[idx]
            if env is not None and "t_close1" not in c:
                try:
                    await asyncio.get_event_loop().run_in_executor(None, env.close)
                except Exception as e2:  # noqa: BLE001
                    c["close_error"] = repr(e2)[:300]
            return types.SimpleNamespace(reward=None)

    eng.run_agent_trajectory_async = run
    return eng


def entry_for(task, key):
    e = dict(task)
    e["_key"] = key
    return e


async def run_batch(eng, entries, sink):
    """entries: list of (key, meta, task). Runs them with the engine's slot limit."""
    eng._keys = {i: key for i, (key, _, _) in enumerate(entries)}
    for key, meta, _ in entries:
        LOG.get(key)["collect"].update(meta, t_submit=now_ms())
    trajs = await eng.execute_tasks([entry_for(t, k) for k, _, t in entries])
    for (key, meta, task), traj in zip(entries, trajs):
        sink(key, task, traj)


def record_of(key, task, traj, model, max_steps):
    rec = LOG.get(key)
    c = rec["collect"]
    llm, env = rec["llm"], rec["env"]
    steps = []
    for i, call in enumerate(llm):
        e = env[i] if i < len(env) else None
        steps.append({"step_idx": i, "action": e["action"] if e else "", "bash_cmd": e["bash_cmd"] if e else "",
                      "observation_len": e["obs_len"] if e else 0, "observation": e["obs_head"] if e else "",
                      "exit_code": e["exit"] if e else None, "out_sha": e.get("out_sha") if e else None,
                      "mem_before": e.get("mem0") if e else None, "mem_after": e.get("mem1") if e else None,
                      "llm_exec_time": (call["t1"] - call["t0"]) / 1000, "env_exec_time": ((e["t1"] - e["t0"]) / 1000) if e else 0.0,
                      "t_llm0": call["t0"], "t_llm1": call["t1"], "t_env0": e["t0"] if e else None, "t_env1": e["t1"] if e else None,
                      "token_usage_prompt": call.get("tok_in"), "token_usage_completion": call.get("tok_out"),
                      "finish_reason": call.get("finish"), "llm_error": call["err"]})
    # an LLM call that got no env step (truncation / timeout / error): keep its think time
    # in the episode, not as a step (there is no action to replay)
    if len(llm) > len(env):
        c["tail_llm_ms"] = sum(x["t1"] - x["t0"] for x in llm[len(env):])
        steps = steps[:len(env)]
    reward = getattr(traj, "reward", None)
    if not c.get("end"):
        c["end"] = "finish" if env and env[-1]["done"] else ("max_steps" if len(env) >= max_steps else "unknown")
    mp = MEM_PEAK.get(c.get("container"))
    if mp:
        c["mem_peak"] = mp
    ds = {k: task.get(k) for k in ("repo_name", "docker_image", "commit_hash")}
    return {"docker_image": task.get("docker_image"), "ds": ds, "agent_args": {"llm_name": model},
            "trajectory_steps": steps, "reward": reward, "exit_reason": c["end"], "collect": c}


# --------------------------------------------------------------------------
# Background samplers
# --------------------------------------------------------------------------
MEM_PEAK = {}
def sampler(args, t0, stop, path):
    metrics_url = args.base_url.rstrip("/").removesuffix("/v1") + "/metrics"
    want = {"vllm:num_requests_running": "num_requests_running", "vllm:num_requests_waiting": "num_requests_waiting",
            "vllm:gpu_cache_usage_perc": "kv_cache_usage", "vllm:kv_cache_usage_perc": "kv_cache_usage",
            # cumulative histograms: per-window mean = d(sum)/d(count)
            "vllm:time_to_first_token_seconds_sum": "ttft_sum", "vllm:time_to_first_token_seconds_count": "ttft_count",
            "vllm:request_queue_time_seconds_sum": "queue_sum", "vllm:request_queue_time_seconds_count": "queue_count",
            "vllm:e2e_request_latency_seconds_sum": "e2e_sum", "vllm:e2e_request_latency_seconds_count": "e2e_count"}
    last_mem = 0.0
    with open(path, "a", newline="") as f:
        w = csv.writer(f)
        while not stop.is_set():
            t = now_ms() - t0
            if not args.dry_run:
                try:
                    body = urllib.request.urlopen(metrics_url, timeout=2).read().decode()
                    agg = {}
                    for line in body.splitlines():
                        if line.startswith("#"):
                            continue
                        name = line.split("{")[0].split(" ")[0]
                        if name in want:
                            agg[want[name]] = agg.get(want[name], 0.0) + float(line.rsplit(" ", 1)[1])
                    for k, v in agg.items():
                        w.writerow([round(t, 1), "vllm", k, v])
                except Exception:  # noqa: BLE001 - sampler must never kill the run
                    pass
                if t - last_mem >= args.mem_every * 1000:
                    last_mem = t
                    # only this run's live sandboxes, never other containers on the host
                    with LOG.lock:
                        live = [(k, r["collect"]) for k, r in LOG.recs.items()
                                if r["collect"].get("container") and "t_close0" not in r["collect"]]
                    for key, c in live:
                        m = cg_mem(c.get("cgroup"))
                        if m:
                            for field in ("anon", "file", "cur"):
                                w.writerow([round(t, 1), "mem_" + field, key, m[field]])
                            MEM_PEAK[c["container"]] = max(MEM_PEAK.get(c["container"], 0), m["peak"] or m["cur"])
            f.flush()
            stop.wait(1.0)


# --------------------------------------------------------------------------
# Tasks
# --------------------------------------------------------------------------
def load_tasks(args):
    if args.dry_run:
        return [{"repo_name": f"fake{i % 3}", "docker_image": f"fake/repo{i % 3}_final:{i:040x}",
                 "commit_hash": f"{i:040x}", "problem_statement": "fix it"} for i in range(args.tasks)]
    from datasets import load_dataset
    ds = load_dataset(args.dataset, split=args.split)
    idx = list(range(len(ds)))
    random.Random(args.task_seed).shuffle(idx)
    return [dict(ds[i]) for i in idx[: args.tasks]]


def git_sha(module):
    try:
        import importlib.util
        d = Path(importlib.util.find_spec(module).origin).resolve().parent  # no import side effects
        return subprocess.run(["git", "-C", str(d), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip() or None
    except Exception:  # noqa: BLE001
        return None


def write_meta(args, t0, path, n_tasks):
    meta = {"format": "wtrace/1", "source": "r2e-collect", "t0_epoch_ms": t0, "model": args.model,
            "serving": {"engine": "vllm", "base_url": args.base_url, "tp": args.tp, "replicas": args.replicas,
                        "gpus": args.gpus, "notes": args.serving_notes},
            "harness": {"rllm": git_sha("rllm"), "r2egym": git_sha("r2egym"), "scaffold": "r2egym",
                        "max_steps": args.max_steps, "trajectory_timeout_s": args.trajectory_timeout,
                        "step_timeout_s": args.step_timeout, "reward_timeout_s": args.reward_timeout,
                        "max_prompt_length": args.max_prompt_length, "max_response_length": args.max_response_length,
                        "temperature": args.temperature, "backend": args.backend},
            "mode": args.mode, "B": args.B, "G": args.G, "concurrency": args.B * args.G, "steps": args.steps,
            "tasks_from": args.dataset, "split": args.split, "task_seed": args.task_seed, "n_tasks": n_tasks,
            "host": {"node": platform.node(), "cpus": os.cpu_count()}, "dry_run": args.dry_run,
            "argv": sys.argv}
    Path(path).write_text(json.dumps(meta, indent=2) + "\n")


async def amain(args):
    Engine, Env, Agent, Action = make_classes(args.dry_run)
    OPTS.update(backend=args.backend, step_timeout=args.step_timeout, reward_timeout=args.reward_timeout)
    tokenizer = None
    if not args.dry_run:
        from transformers import AutoTokenizer
        tokenizer = AutoTokenizer.from_pretrained(args.tokenizer or args.model)
    tasks = load_tasks(args)
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    raw = Path(f"{out}.raw.jsonl")
    done = set()
    if args.resume and raw.exists():
        done = {json.loads(l)["collect"]["episode_id"] for l in raw.read_text().splitlines() if l.strip()}
    meta_path = Path(f"{out}.meta.json")
    t0 = json.loads(meta_path.read_text())["t0_epoch_ms"] if args.resume and meta_path.exists() else now_ms()
    write_meta(args, t0, meta_path, len(tasks))

    lock = threading.Lock()

    def sink(key, task, traj):
        rec = record_of(key, task, traj, args.model, args.max_steps)
        rec["collect"]["t0_epoch_ms"] = t0
        with lock, open(raw, "a") as f:
            f.write(json.dumps(rec) + "\n")
        c = rec["collect"]
        print(f"[{(now_ms() - t0) / 1000:8.1f}s] {key}: {len(rec['trajectory_steps'])} steps, end={c['end']}, "
              f"reward={rec['reward']}", flush=True)

    stop = threading.Event()
    th = threading.Thread(target=sampler, args=(args, t0, stop, f"{out}.samples.csv"), daemon=True)
    th.start()
    try:
        def entries_for(step, batch):
            es = []
            for b, task in enumerate(batch):
                gid = f"s{step}-{task['docker_image'].split('/')[-1]}"
                for r in range(args.G):
                    key = f"{gid}-r{r}"
                    if key in done:
                        continue
                    es.append((key, {"episode_id": key, "group_id": gid, "rollout_idx": r,
                                     "train_step": step if args.mode == "sync" else None}, task))
            return es

        if args.mode == "sync":
            n_steps = args.steps or (len(tasks) + args.B - 1) // args.B
            eng = build_engine(Engine, Env, Agent, args, tokenizer, args.B * args.G)
            for step in range(n_steps):
                batch = tasks[step * args.B:(step + 1) * args.B]
                if not batch:
                    break
                es = entries_for(step, batch)
                if es:
                    print(f"== train step {step}: {len(batch)} tasks x G={args.G}", flush=True)
                    await run_batch(eng, es, sink)
        else:
            eng = build_engine(Engine, Env, Agent, args, tokenizer, args.B * args.G)
            es = [e for step, task in enumerate(tasks) for e in entries_for(step, [task])]
            await run_batch(eng, es, sink)
    finally:
        stop.set()
        th.join(timeout=5)


# --------------------------------------------------------------------------
# Dry run: fake engine/env/agent with the same call pattern as rLLM v0.2
# --------------------------------------------------------------------------
def fake_classes():
    class Action:
        def __init__(self, name, params):
            self.function_name, self.parameters = name, params

        @classmethod
        def from_string(cls, s):
            fn = re.search(r"<function=([^>]+)>", s)
            return cls(fn.group(1) if fn else "", dict(re.findall(r"<parameter=([^>]+)>(.*?)</parameter>", s, re.S)))

        def to_bashcmd(self):
            return "echo '<<<Finished>>>'" if self.function_name == "finish" else f"{self.function_name} --cmd '{self.parameters.get('cmd', '')}'"

        def to_xml_string(self):
            return f"<function={self.function_name}>" + "".join(f"<parameter={k}>{v}</parameter>" for k, v in self.parameters.items()) + "</function>"

    class Traj:
        reward = 0.0

    class Agent:
        pass

    class Env:
        def __init__(self, entry):
            self.entry, self.n, self.env = entry, 0, None

        @staticmethod
        def from_dict(d):
            d = dict(d)
            key = d.pop("_key")
            e = Env(d)
            e._key = key
            return e

        def reset(self):
            c = LOG.get(self._key)["collect"]
            c["t_reset0"] = now_ms(); time.sleep(0.05); c["t_reset1"] = now_ms(); c["container"] = self._key

        def step(self, action):
            t0 = now_ms(); a = Action.from_string(action); time.sleep(random.uniform(0.005, 0.03)); self.n += 1
            done = a.function_name == "finish"
            LOG.get(self._key)["env"].append({"t0": t0, "t1": now_ms(), "bash_cmd": a.to_bashcmd(), "action": action,
                                              "obs_len": 10, "obs_head": "ok", "exit": 0, "done": done})
            return "ok", 0, done, {}

        def compute_final_reward(self):
            c = LOG.get(self._key)["collect"]; c["t_reward0"] = now_ms(); time.sleep(0.02); c["t_reward1"] = now_ms(); return 1.0

        def close(self):
            c = LOG.get(self._key)["collect"]; c["t_close0"] = now_ms(); c["t_close1"] = now_ms()

    class FakeRollout:  # stands in for rllm's OpenAIEngine
        def __init__(self):
            self.calls = {}

        async def get_model_response(self, prompt, application_id=None, **kw):
            await asyncio.sleep(random.uniform(0.05, 0.3))
            k = self.calls[application_id] = self.calls.get(application_id, 0) + 1
            text = ("<function=finish></function>" if k >= random.randint(3, 8)
                    else f"<function=execute_bash><parameter=cmd>ls {k}</parameter></function>")
            return types.SimpleNamespace(text=text, prompt_length=1000 * k, completion_length=100, finish_reason="stop")

    class Engine:  # same call pattern as rllm v0.2.1 AgentExecutionEngine
        def __init__(self, n_parallel_agents, max_steps, env_class, **kw):
            self.n, self.max_steps, self.env_class, self._keys = n_parallel_agents, max_steps, env_class, {}
            self.envs = [None] * n_parallel_agents
            self.rollout_engine = FakeRollout()
            wrap_rollout_engine(self)

        async def get_model_response(self, prompt, application_id, **kw):
            out = await self.rollout_engine.get_model_response(prompt, application_id=application_id, enforce_max_prompt_length=False)
            return out.text

        async def run_agent_trajectory_async(self, idx, application_id, **kw):
            env = self.envs[idx]; loop = asyncio.get_event_loop()
            await loop.run_in_executor(None, env.reset)
            for _ in range(self.max_steps):
                r = await self.get_model_response([], application_id)
                _, _, done, _ = await loop.run_in_executor(None, env.step, r)
                if done:
                    break
            await loop.run_in_executor(None, env.compute_final_reward)
            await loop.run_in_executor(None, env.close)
            return Traj()

        async def execute_tasks(self, tasks):
            sem, free = asyncio.Semaphore(self.n), list(range(self.n))

            async def one(i, t):
                async with sem:
                    idx = free.pop()
                    try:
                        self.envs[idx] = self.env_class.from_dict(t)
                        res = await self.run_agent_trajectory_async(idx, application_id=i)
                        res.task = t
                        return res
                    finally:
                        free.append(idx)
            return await asyncio.gather(*[one(i, t) for i, t in enumerate(tasks)])

    return Engine, Env, Agent, Action


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--base-url", default="http://127.0.0.1:8000/v1")
    ap.add_argument("--model", default="agentica-org/DeepSWE-Preview")
    ap.add_argument("--tokenizer")
    ap.add_argument("--mode", choices=["sync", "async"], default="sync")
    ap.add_argument("--dataset", default="R2E-Gym/R2E-Gym-Subset")
    ap.add_argument("--split", default="train")
    ap.add_argument("--tasks", type=int, default=100)
    ap.add_argument("--task-seed", type=int, default=0)
    ap.add_argument("--B", type=int, default=1, help="tasks per training step (per vLLM replica: see trace-format.md 5)")
    ap.add_argument("--G", type=int, default=8, help="rollouts per task (GRPO group)")
    ap.add_argument("--steps", type=int, help="sync: number of training steps (default: tasks/B)")
    ap.add_argument("--backend", default="docker", choices=["docker", "kubernetes"])
    for k, v in DEEPSWE.items():
        ap.add_argument("--" + k.replace("_", "-"), type=type(v), default=v)
    ap.add_argument("--tp", type=int, default=8)
    ap.add_argument("--replicas", type=int, default=1)
    ap.add_argument("--gpus", default="8xH100-80G")
    ap.add_argument("--serving-notes", default="")
    ap.add_argument("--mem-every", type=float, default=1.0, help="seconds between cgroup memory samples")
    ap.add_argument("--out", required=True)
    ap.add_argument("--resume", action="store_true")
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--list-images", action="store_true",
                    help="print the docker images of the selected tasks and exit (pre-pull them first: "
                         "a pull inside reset() would show up as sandbox start time)")
    args = ap.parse_args()
    if args.list_images:
        for t in load_tasks(args):
            print(t["docker_image"])
        return
    asyncio.run(amain(args))


if __name__ == "__main__":
    main()
