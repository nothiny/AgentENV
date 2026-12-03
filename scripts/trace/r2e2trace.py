#!/usr/bin/env python3
"""R2E-Gym rollout records -> W-Trace (see ../trace-format.md).

  r2e2trace.py IN.jsonl [IN2.jsonl ...] --out NAME [--r2e-src R2E-Gym/] [--limit N]

Reads two kinds of records, one JSON object per line:

  * collect_r2e.py output (source "r2e-collect"): every step has absolute
    timestamps; episodes carry group_id / rollout_idx / train_step.
  * the public R2E-Gym rollout dumps (e.g. YWZBrandon/r2e-gym-train-trajectories,
    source "r2e-public"): only per-step durations (llm_exec_time,
    env_exec_time). Rollouts of one instance in one file are put in a
    "pseudo" group; there is no arrival time.

Writes NAME.tasks.jsonl and NAME.meta.json. With --r2e-src (a checkout of
R2E-Gym) the setup of every task installs R2E's four agent tools in
/usr/local/bin, so each step's cmd (Action.to_bashcmd(), verbatim) replays
with the same semantics as during collection.
"""

import argparse
import base64
import collections
import json
import re
import shlex
import sys
from pathlib import Path

DOCKER_PATH = ("/root/.venv/bin:/root/.local/bin:/root/.cargo/bin:/usr/local/sbin:"
               "/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
R2E_TOOLS = ["agenthub/tools/r2egym/file_editor.py", "agenthub/tools/search.py",
             "agenthub/tools/r2egym/execute_bash.py", "agenthub/tools/finish.py"]
STEP_TIMEOUT = 90
READ_ONLY = {"file_editor:view", "search", "finish", "submit"}
# actions whose result depends on the network (package indexes, remotes): replay may differ
NET = re.compile(r"\b(pip3?|uv pip|conda|mamba|npm|yarn|apt(-get)?)\s+(install|download|update)\b"
                 r"|\bgit\s+(fetch|pull|clone|ls-remote)\b|\b(curl|wget)\b")


# ---- R2E Action, mirrored from r2egym/agenthub/action/action.py ----------
def parse_action(text):
    fn = re.search(r"<function\s*=\s*([^>]+)>", text or "")
    name = fn.group(1).strip() if fn else ""
    params = {}
    for k, v in re.findall(r"<parameter\s*=\s*([^>]+)>(.*?)</parameter>", text or "", flags=re.S):
        params[k.strip()] = v.strip()
    return name, params


def to_bashcmd(name, params):
    if not name:
        return ""
    if name in ("finish", "submit"):
        return "echo '<<<Finished>>>'"
    parts = [shlex.quote(name)]
    if params.get("command") is not None:
        parts.append(shlex.quote(params["command"]))
    for k, v in params.items():
        if k != "command":
            parts += [f"--{k}", shlex.quote(str(v))]
    return " ".join(parts)


def tool_of(name, params):
    if name == "file_editor":
        return f"file_editor:{params.get('command', '?')}"
    return name or "none"


# ---- setup: what R2E's DockerRuntime.setup_env + add_commands do ----------
def r2e_setup(r2e_src):
    """Mirror DockerRuntime.setup_env (non-SWE-bench images) and RepoEnv.add_commands, in order."""
    cmds = ["ln -s /testbed/.venv /root/.venv",
            "ln -s /testbed/.venv/bin/python /root/.local/bin/python",
            "ln -s /testbed/.venv/bin/python /root/.local/bin/python3",
            "find /testbed/.venv/bin -type f -executable -exec ln -sf {} /root/.local/bin/ \\;",
            "cd /testbed && uv pip install chardet",
            "cd /testbed && find . -name '*.pyc' -delete",
            "cd /testbed && find . -name '__pycache__' -exec rm -rf {} +",
            "find /r2e_tests -name '*.pyc' -delete",
            "find /r2e_tests -name '__pycache__' -exec rm -rf {} +"]
    skip = ["run_tests.sh", "r2e_tests"]  # r2egym.agenthub.SKIP_FILES_NEW
    if r2e_src:
        m = re.search(r"SKIP_FILES_NEW\s*=\s*(\[[^\]]*\])", (Path(r2e_src) / "src/r2egym/agenthub/__init__.py").read_text())
        if m:
            skip = json.loads(re.sub(r",\s*\]", "]", m.group(1)).replace("'", '"'))
    cmds += [f"mv /testbed/{f} /root/{f}" for f in skip]
    cmds += ["mv /r2e_tests /root/r2e_tests", "ln -s /root/r2e_tests /testbed/r2e_tests"]
    # R2E ignores the exit status of every setup command; so do we.
    cmds = [f"export PATH={DOCKER_PATH}; ({c}) >/dev/null 2>&1; true" for c in cmds]
    if r2e_src:
        root = Path(r2e_src) / "src" / "r2egym"
        for rel in R2E_TOOLS:
            src = root / rel
            b64 = base64.b64encode(src.read_bytes()).decode()
            cmds.append(f"echo {b64} | base64 -d > /usr/local/bin/{src.stem} && chmod +x /usr/local/bin/{src.stem}")
    return cmds


# rLLM's termination reasons (agent_execution_engine.py) -> trace-format names
RLLM_END = {"env_done": "finish", "max_steps": "max_steps", "timeout": "timeout", "truncation": "truncation",
            "prompt_truncation": "truncation", "env_timeout": "env_timeout", "error": "error"}


def end_of(rec, steps):
    reason = (rec.get("exit_reason") or rec.get("termination_reason") or "").lower()
    for key, val in (("finish", "finish"), ("agent", "finish"), ("max_step", "max_steps"),
                     ("timeout", "timeout"), ("truncat", "truncation"), ("llm", "llm_error")):
        if key in reason:
            if val == "finish" and "max_step" in reason:
                continue
            return val
    if steps and steps[-1].get("tool") in ("finish", "submit"):
        return "finish"
    return reason or "unknown"


def convert(rec, file_tag, line_no):
    collected = "collect" in rec
    steps_in = rec.get("trajectory_steps") or []
    ds = rec.get("ds") or {}
    image = rec.get("docker_image") or ds.get("docker_image")
    repo = ds.get("repo_name") or image.split("/")[-1].split("_")[0]
    commit = ds.get("commit_hash") or image.split(":")[-1]
    steps = []
    for s in steps_in:
        name, params = parse_action(s.get("action", ""))
        cmd = s.get("bash_cmd") or to_bashcmd(name, params)
        tool = tool_of(name, params)
        st = {"kind": "bash", "cmd": f"timeout {STEP_TIMEOUT} {cmd}" if cmd else "true",
              "timeout": STEP_TIMEOUT + 10, "tool": tool,
              "think_ms": round(1000 * float(s.get("llm_exec_time") or 0), 1),
              "exec_ms_rec": round(1000 * float(s.get("env_exec_time") or 0), 1),
              "tok_in": s.get("token_usage_prompt", s.get("tok_in")),
              "tok_out": s.get("token_usage_completion", s.get("tok_out")),
              "out_len": s.get("observation_len", len(s.get("observation") or "")),
              "exit": s.get("exit_code"), "out_sha": s.get("out_sha"),
              "mutates": tool not in READ_ONLY, "net": bool(NET.search(cmd or ""))}
        mb, ma = s.get("mem_before") or {}, s.get("mem_after") or {}
        if mb or ma:
            # anon/file in bytes from the sandbox cgroup: before = end of the think gap (idle),
            # after = right after the action; peak = cgroup high-water mark so far
            st.update(mem_anon_idle=mb.get("anon"), mem_file_idle=mb.get("file"),
                      mem_anon_after=ma.get("anon"), mem_file_after=ma.get("file"), mem_peak=ma.get("peak"))
        if collected:
            st["t_think_ms"] = s["t_llm0"] - rec["collect"]["t_reset0"]
            st["t_exec_ms"] = s["t_env0"] - rec["collect"]["t_reset0"]
        steps.append(st)
    ep = {"end": end_of(rec, steps), "reward_rec": rec.get("reward")}
    if collected:
        c = rec["collect"]
        a = c["t_reset0"]
        ep.update(episode_id=c["episode_id"], group_id=c["group_id"], group_kind="real",
                  rollout_idx=c["rollout_idx"], train_step=c.get("train_step"),
                  arrive_ms=a - c.get("t0_epoch_ms", 0), ready_ms=c["t_reset1"] - a,
                  reward_ms=(c["t_reward1"] - c["t_reward0"]) if c.get("t_reward0") else None,
                  end_ms=c["t_close1"] - a, timing="abs",
                  container_mem_peak=c.get("mem_peak") or max([x.get("mem_peak") or 0 for x in steps] or [0]) or None,
                  mem_ready=c.get("mem_ready"), image_digests=c.get("image_digests"))
        ep["end"] = RLLM_END.get(c.get("end"), c.get("end")) or ep["end"]
    else:
        ep.update(episode_id=f"{file_tag}:{line_no}", group_id=f"{file_tag}:{repo}:{commit}",
                  group_kind="pseudo", rollout_idx=None, train_step=None, arrive_ms=None,
                  ready_ms=0.0, reward_ms=(1000 * rec["reward_calc_time"]) if rec.get("reward_calc_time") else None,
                  end_ms=sum(x["think_ms"] + x["exec_ms_rec"] for x in steps), timing="dur",
                  container_mem_peak=None)
    task_id = f"r2e:{repo}:{commit}"
    return task_id, image, repo, steps, ep, (rec.get("agent_args") or {}).get("llm_name") or rec.get("model")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("inputs", nargs="+")
    ap.add_argument("--out", required=True, help="output prefix NAME (writes NAME.tasks.jsonl, NAME.meta.json)")
    ap.add_argument("--r2e-src", help="R2E-Gym checkout: embed its tools in each task's setup")
    ap.add_argument("--limit", type=int, help="records per input file")
    ap.add_argument("--meta", help="meta.json from collect_r2e.py to carry over")
    args = ap.parse_args()

    setup = r2e_setup(args.r2e_src)
    tasks = collections.OrderedDict()
    models, empty, n, bad = collections.Counter(), collections.Counter(), 0, 0
    for path in args.inputs:
        tag = Path(path).stem
        with open(path, "rb") as f:
            for i, line in enumerate(f):
                if args.limit and i >= args.limit:
                    break
                try:
                    rec = json.loads(line)
                except ValueError:
                    bad += 1          # e.g. a truncated last line of a partial download
                    continue
                if not rec.get("trajectory_steps"):
                    # nothing to replay: e.g. the initial prompt exceeded max_prompt_length
                    # (rLLM raises before the first step; DeepSWE filtered such tasks out)
                    empty[(rec.get("collect") or {}).get("end") or rec.get("exit_reason") or "?"] += 1
                    continue
                task_id, image, repo, steps, ep, model = convert(rec, tag, i)
                models[model] += 1
                t = tasks.setdefault(task_id, {"task_id": task_id, "image": image, "workdir": "/testbed",
                                               "env": f"export PATH={DOCKER_PATH}; ", "setup": setup,
                                               "source": "r2e-collect" if ep["timing"] == "abs" else "r2e-public",
                                               "repo": repo, "trajectories": [], "episodes": []})
                ep["traj"] = len(t["trajectories"])
                t["trajectories"].append(steps)
                t["episodes"].append(ep)
                n += 1
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    with open(f"{out}.tasks.jsonl", "w") as f:
        for t in tasks.values():
            f.write(json.dumps(t) + "\n")
    meta = json.loads(Path(args.meta).read_text()) if args.meta else {}
    meta.setdefault("format", "wtrace/1")
    meta.setdefault("source", "r2e-public" if not args.meta else "r2e-collect")
    meta["converted_from"] = [str(p) for p in args.inputs]
    meta["models_seen"] = dict(models)
    meta["tools_embedded"] = bool(args.r2e_src)
    meta["dropped_without_steps"] = dict(empty)
    Path(f"{out}.meta.json").write_text(json.dumps(meta, indent=2) + "\n")
    print(f"{n} episodes, {len(tasks)} tasks -> {out}.tasks.jsonl  (skipped {bad} unparsable lines, {sum(empty.values())} episodes without steps: {dict(empty)})", file=sys.stderr)


if __name__ == "__main__":
    main()
