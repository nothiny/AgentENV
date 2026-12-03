#!/usr/bin/env python3
"""Integration test of collect_r2e.py against the real rLLM code, offline.

  python test_collect_r2e.py --tokenizer Qwen/Qwen3-8B   # any Qwen3 tokenizer in the HF cache

Real: rllm's AgentExecutionEngine, OpenAIEngine (HTTP to /v1/completions),
ChatTemplateParser, SWEAgent, SWEEnv; R2E-Gym's Action. Fake: the vLLM server
(a local HTTP server answering with R2E-format actions) and R2E's RepoEnv
(no Docker). Runs collect -> r2e2trace -> exp0 in sync and async mode and
checks the records. Needs no GPU, no Docker, no network.
"""

import argparse
import json
import os
import random
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

MODEL = "test-model"
SEEN = {"models": set(), "paths": set(), "n": 0}

ACTIONS = [
    "<function=file_editor>\n<parameter=command>view</parameter>\n<parameter=path>/testbed</parameter>\n</function>",
    "<function=search>\n<parameter=search_term>def add</parameter>\n<parameter=path>/testbed</parameter>\n</function>",
    "<function=execute_bash>\n<parameter=cmd>python -m pytest -q</parameter>\n</function>",
    "<function=file_editor>\n<parameter=command>str_replace</parameter>\n<parameter=path>/testbed/calc.py</parameter>\n"
    "<parameter=old_str>a - b</parameter>\n<parameter=new_str>a + b</parameter>\n</function>",
    "no action this time, thinking",                       # model forgets the function call
    "<function=finish>\n<parameter=command>submit</parameter>\n</function>",
]


class FakeVLLM(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        body = ("# HELP x\nvllm:num_requests_running{model_name=\"m\"} 3.0\n"
                "vllm:num_requests_waiting{model_name=\"m\"} 0.0\nvllm:kv_cache_usage_perc{model_name=\"m\"} 0.25\n").encode()
        self.send_response(200); self.send_header("Content-Type", "text/plain"); self.end_headers(); self.wfile.write(body)

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        SEEN["models"].add(req.get("model")); SEEN["paths"].add(self.path); SEEN["n"] += 1
        # step number = how many assistant turns the prompt already holds
        turn = str(req.get("prompt", "")).count("<|im_start|>assistant") - 1
        text = ACTIONS[min(max(turn, 0), len(ACTIONS) - 1)] if random.random() > 0.15 else ACTIONS[-1]
        time.sleep(random.uniform(0.05, 0.25))
        out = {"id": "x", "object": "text_completion", "created": 0, "model": req.get("model"),
               "choices": [{"index": 0, "text": "<think>hmm</think>\n" + text, "finish_reason": "stop", "logprobs": None}],
               "usage": {"prompt_tokens": 1000 + 300 * turn, "completion_tokens": 40, "total_tokens": 1040 + 300 * turn}}
        b = json.dumps(out).encode()
        self.send_response(200); self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)


class FakeRuntime:
    def __init__(self, image):
        self.container_name = "wtrace-test-" + image.split(":")[-1][:8] + f"-{random.randrange(1 << 30):x}"
        self.docker_image = image


class FakeRepoEnv:
    """The parts of r2egym.agenthub.environment.env.RepoEnv that SWEEnv uses."""

    def __init__(self, env_args, backend="docker", step_timeout=90, reward_timeout=300, verbose=False):
        time.sleep(0.05)  # container start
        self.runtime = FakeRuntime(env_args.ds["docker_image"])
        self.observation = None

    def add_commands(self, files):
        pass

    def get_task_instruction(self):
        return "Fix add()."

    def step(self, action):
        time.sleep(random.uniform(0.005, 0.03))
        code = "0" if action.function_name != "execute_bash" else "Error: Exit code 1"
        self.observation = SimpleNamespace(error_code=code)
        obs = f"Exit code: {code}\nExecution output of [{action.function_name}]:\nok"
        done = action.function_name == "finish"
        return obs, 0, done, {"total_time": 0.01}

    def compute_reward(self, timeout=None):
        time.sleep(0.02)
        return 1.0

    def reset(self):
        pass

    def close(self):
        pass


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tokenizer", default="Qwen/Qwen3-8B")
    args = ap.parse_args()
    os.environ.setdefault("HF_HUB_OFFLINE", "1")

    import collect_r2e as C
    from rllm.environments.swe import swe
    from r2egym.agenthub.action import Action
    swe.RepoEnv = FakeRepoEnv                        # no Docker
    swe.EnvArgs = lambda ds: SimpleNamespace(ds=ds)
    swe.Action = Action                              # swe.py sets it to None if RepoEnv's imports fail
    C.load_tasks = lambda a: [{"repo_name": f"repo{i}", "docker_image": f"namanjain12/repo{i}_final:{i:040x}",
                               "commit_hash": f"{i:040x}", "problem_statement": "[ISSUE]Fix add()[/ISSUE]"}
                              for i in range(a.tasks)]

    srv = ThreadingHTTPServer(("127.0.0.1", 0), FakeVLLM)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{srv.server_address[1]}/v1"
    tmp = Path(tempfile.mkdtemp(prefix="wtrace-test-"))
    fails = []

    def check(cond, what):
        print(("ok   " if cond else "FAIL ") + what)
        if not cond:
            fails.append(what)

    for mode, tasks, B in (("sync", 3, 1), ("async", 2, 1)):
        out = tmp / mode
        sys.argv = ["collect_r2e.py", "--base-url", base, "--model", MODEL, "--tokenizer", args.tokenizer,
                    "--mode", mode, "--tasks", str(tasks), "--B", str(B), "--G", "4", "--max-steps", "8",
                    "--out", str(out)]
        C.LOG.recs.clear()
        C.main()
        recs = [json.loads(l) for l in Path(f"{out}.raw.jsonl").read_text().splitlines()]
        check(len(recs) == tasks * 4, f"{mode}: {len(recs)} episodes == {tasks}x4")
        check(all(r["trajectory_steps"] for r in recs), f"{mode}: every episode has steps")
        st = [s for r in recs for s in r["trajectory_steps"]]
        check(all(s["t_llm0"] <= s["t_llm1"] <= s["t_env0"] <= s["t_env1"] for s in st), f"{mode}: llm then env, in order")
        check(all(s["token_usage_prompt"] and s["token_usage_completion"] == 40 for s in st), f"{mode}: token counts from vLLM usage")
        check(any(s["bash_cmd"].startswith("file_editor view") for s in st), f"{mode}: R2E to_bashcmd recorded")
        for r in recs:
            c = r["collect"]
            ok = c["t_reset0"] <= c["t_reset1"] <= r["trajectory_steps"][0]["t_llm0"] and c["t_close0"] <= c["t_close1"]
            if not ok:
                break
        check(ok, f"{mode}: reset < first llm call; close recorded")
        check(all(r["collect"].get("end") for r in recs), f"{mode}: end reason captured: " +
              str(sorted({r['collect']['end'] for r in recs})))
        check(all(r["reward"] in (0.0, 1.0) for r in recs), f"{mode}: reward recorded")
        if mode == "sync":
            steps_of = {}
            for r in recs:
                c = r["collect"]
                steps_of.setdefault(c["train_step"], []).append(c)
            order = sorted(steps_of)
            barrier = all(max(x["t_close1"] for x in steps_of[a]) <= min(x["t_reset0"] for x in steps_of[b])
                          for a, b in zip(order, order[1:]))
            check(barrier, "sync: step k+1 starts after all of step k closed")
            check({len(v) for v in steps_of.values()} == {4}, "sync: G=4 rollouts per step")
        samples = Path(f"{out}.samples.csv").read_text()
        check("vllm,num_requests_running" in samples, f"{mode}: vLLM metrics sampled")
        subprocess.run([sys.executable, str(HERE / "r2e2trace.py"), f"{out}.raw.jsonl", "--out", str(out),
                        "--meta", f"{out}.meta.json"], check=True)
        t = [json.loads(l) for l in Path(f"{out}.tasks.jsonl").read_text().splitlines()]
        eps = [e for x in t for e in x["episodes"]]
        check(len(eps) == tasks * 4 and all(e["timing"] == "abs" for e in eps), f"{mode}: converted, timing=abs")
        check({e["end"] for e in eps} <= {"finish", "max_steps"}, f"{mode}: end reasons mapped: {sorted({e['end'] for e in eps})}")
        check(all(0 <= e["arrive_ms"] < 600_000 for e in eps), f"{mode}: arrive_ms relative to t0")
        check(all(len(x["trajectories"]) == len(x["episodes"]) for x in t), f"{mode}: trajectories aligned with episodes")
        r = subprocess.run([sys.executable, str(HERE / "exp0.py"), f"{out}.tasks.jsonl", "--outdir", f"{out}-exp0"],
                           capture_output=True, text=True)
        check(r.returncode == 0, f"{mode}: exp0 runs")
        s = json.loads(Path(f"{out}-exp0/summary.json").read_text())[mode]
        check(s["groups"].get("n") == tasks and s["concurrency"] is not None, f"{mode}: groups and concurrency profile computed")

    check(SEEN["models"] == {MODEL}, f"requests carry model={MODEL!r}: {SEEN['models']}")
    check(SEEN["paths"] == {"/v1/completions"}, f"endpoint {SEEN['paths']}")
    print(f"\n{SEEN['n']} LLM requests; output in {tmp}")
    print("FAILED: " + "; ".join(fails) if fails else "ALL OK")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
