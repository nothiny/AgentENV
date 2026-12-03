#!/usr/bin/env python3
"""A small synthetic W-Trace, for smoke-testing E15 without R2E images.

  synth_trace.py OUT_PREFIX [--src TASKS.jsonl] [--groups 8] [--G 4]
                 [--think-median-s 2] [--think-sigma 0.8] [--exec-ms 100]
                 [--mode sync|async] [--arrival-gap-s 1] [--seed 1]

Writes OUT_PREFIX.tasks.jsonl and OUT_PREFIX.meta.json (paper/trace-format.md
on the atc branch). Each source task (default: scripts/benchmark/rl/
sample-tasks.jsonl, on python:3.12) gets --groups GRPO groups of --G
episodes; episode r replays the task's trajectory r mod n, with lognormal
think times (median --think-median-s). Group g is training step g; in async
mode episodes arrive --arrival-gap-s apart on average (exponential gaps).
Recorded exit codes and output hashes are left out (nothing to compare).
"""

import argparse
import json
import math
import random
from pathlib import Path

HERE = Path(__file__).resolve().parent


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("out")
    p.add_argument("--src", default=str(HERE.parent.parent / "benchmark/rl/sample-tasks.jsonl"))
    p.add_argument("--groups", type=int, default=8)
    p.add_argument("--G", type=int, default=4)
    p.add_argument("--think-median-s", type=float, default=2.0)
    p.add_argument("--think-sigma", type=float, default=0.8)
    p.add_argument("--exec-ms", type=float, default=100.0)
    p.add_argument("--mode", choices=["sync", "async"], default="sync")
    p.add_argument("--arrival-gap-s", type=float, default=1.0)
    p.add_argument("--seed", type=int, default=1)
    a = p.parse_args()

    rng = random.Random(a.seed)
    mu = math.log(a.think_median_s * 1000)
    tasks_out, arrive = [], 0.0
    for line in Path(a.src).read_text().splitlines():
        if not line.strip():
            continue
        task = json.loads(line)
        src = task["trajectories"]
        trajs, eps = [], []
        for g in range(a.groups):
            for r in range(a.G):
                steps = []
                for step in src[(g * a.G + r) % len(src)]:
                    s = dict(step)
                    s["think_ms"] = round(rng.lognormvariate(mu, a.think_sigma), 1)
                    s["exec_ms_rec"] = a.exec_ms
                    steps.append(s)
                if a.mode == "async":
                    arrive += rng.expovariate(1 / a.arrival_gap_s) * 1000
                eps.append({"traj": len(trajs), "episode_id": f"{task['task_id']}-g{g}-r{r}",
                            "group_id": f"{task['task_id']}-g{g}", "group_kind": "real", "rollout_idx": r,
                            "train_step": g if a.mode == "sync" else None,
                            "arrive_ms": round(arrive, 1) if a.mode == "async" else 0.0,
                            "ready_ms": 0.0, "reward_ms": 0.0, "timing": "abs", "end": "finish",
                            "end_ms": round(sum(s["think_ms"] + s["exec_ms_rec"] for s in steps), 1)})
                trajs.append(steps)
        tasks_out.append({**task, "source": "synthetic", "trajectories": trajs, "episodes": eps})

    out = Path(a.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    Path(f"{out}.tasks.jsonl").write_text("".join(json.dumps(t) + "\n" for t in tasks_out))
    meta = {"format": "wtrace/1", "source": "synthetic", "model": "synthetic", "mode": a.mode,
            "B": 1, "G": a.G, "t0_epoch_ms": 0,
            "notes": f"synth_trace.py: think lognormal(median {a.think_median_s} s, sigma {a.think_sigma}), "
                     f"exec {a.exec_ms} ms, seed {a.seed}"}
    Path(f"{out}.meta.json").write_text(json.dumps(meta, indent=2) + "\n")
    n = sum(len(t["episodes"]) for t in tasks_out)
    print(f"wrote {out}.tasks.jsonl ({len(tasks_out)} tasks, {n} episodes) and {out}.meta.json")


if __name__ == "__main__":
    main()
