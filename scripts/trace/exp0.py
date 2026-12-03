#!/usr/bin/env python3
"""Exp-0 / V6: offline characterization of W-Trace files (no server needed).

  exp0.py A.tasks.jsonl [B.tasks.jsonl ...] --outdir DIR [--restore-cap 14.5]
          [--taus 0,2,10] [--label NAME ...]

Each input is one trace (label = file stem unless --label). Writes to DIR:

  steps.csv      one row per step: think_ms, exec_ms_rec, tool, tokens
  episodes.csv   one row per episode: steps, lifetime, idle fraction,
                 parkable fraction and resumes per tau
  groups.csv     one row per group: size, duration spread, common action prefix
  tools.csv      exec time by tool
  summary.json   the numbers results/V6-idle.md and results/Exp0-trace.md quote
  *.png          CDFs and histograms (if matplotlib is installed)

Definitions (see ../trace-format.md):
  lifetime L   timing=abs: end_ms (arrive -> close).
               timing=dur: sum(think)+sum(exec)+reward_ms (no reset/close known).
  idle         sum(think_ms) / L. Framework gaps between steps count as busy,
               so this is a lower bound on idleness.
  parkable(t)  sum(max(0, think - t)) / L: the share of the lifetime a sandbox
               could spend paused if it is parked t seconds after going idle.
  resumes(t)   number of think gaps longer than t (each costs one resume).
  N_max(t)     restore_cap / (resumes per sandbox-second): how many concurrent
               sandboxes one node can rotate before its resume throughput
               (V3: ~14-15/s on yzd_106) saturates.
"""

import argparse
import csv
import json
import math
import statistics as st
from collections import Counter, defaultdict
from pathlib import Path


def q(xs, p):
    if not xs:
        return None
    xs = sorted(xs)
    k = (len(xs) - 1) * p
    lo, hi = math.floor(k), math.ceil(k)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def lcp(seqs):
    n = 0
    for col in zip(*seqs):
        if all(c == col[0] for c in col):
            n += 1
        else:
            break
    return n


def load(path):
    eps = []
    for line in Path(path).read_text().splitlines():
        if not line.strip():
            continue
        t = json.loads(line)
        for ep in t.get("episodes", []):
            ep = dict(ep)
            ep["task_id"] = t["task_id"]
            ep["steps"] = t["trajectories"][ep["traj"]]
            eps.append(ep)
    return eps


def episode_row(ep, taus):
    steps = ep["steps"]
    think = [s.get("think_ms") or 0.0 for s in steps]
    exe = [s.get("exec_ms_rec") or 0.0 for s in steps]
    rew = ep.get("reward_ms") or 0.0
    if ep.get("timing") == "abs":
        life = ep["end_ms"]
    else:
        life = sum(think) + sum(exe) + rew
    life = max(life, 1e-9)
    row = {"episode_id": ep["episode_id"], "task_id": ep["task_id"], "group_id": ep.get("group_id"),
           "timing": ep.get("timing"), "end": ep.get("end"), "reward": ep.get("reward_rec"),
           "n_steps": len(steps), "life_s": life / 1000, "think_s": sum(think) / 1000,
           "exec_s": sum(exe) / 1000, "reset_s": (ep.get("ready_ms") or 0) / 1000, "reward_s": rew / 1000,
           "idle": sum(think) / life}
    for tau in taus:
        tm = tau * 1000
        row[f"park_{tau:g}"] = sum(max(0.0, x - tm) for x in think) / life
        row[f"resumes_{tau:g}"] = sum(1 for x in think if x > tm)
    return row


def concurrency_profile(eps):
    """For timing=abs: time-weighted mean of live sandboxes and of those not in a think gap."""
    ev = []
    for ep in eps:
        if ep.get("timing") != "abs" or ep.get("arrive_ms") is None:
            continue
        a = ep["arrive_ms"]
        ev += [(a, 1, 0), (a + ep["end_ms"], -1, 0)]
        for s in ep["steps"]:
            if s.get("t_think_ms") is not None:
                t0 = a + s["t_think_ms"]
                ev += [(t0, 0, 1), (t0 + s["think_ms"], 0, -1)]
    if not ev:
        return None
    ev.sort()
    live = thinking = 0
    area_live = area_busy = 0.0
    peak_live = peak_busy = 0
    prev = ev[0][0]
    for t, dl, dt in ev:
        dtm = t - prev
        area_live += live * dtm
        area_busy += (live - thinking) * dtm
        live += dl
        thinking += dt
        peak_live = max(peak_live, live)
        peak_busy = max(peak_busy, live - thinking)
        prev = t
    span = ev[-1][0] - ev[0][0]
    return {"span_s": span / 1000, "mean_live": area_live / span, "mean_not_thinking": area_busy / span,
            "peak_live": peak_live, "peak_not_thinking": peak_busy}


def analyze(label, eps, taus, cap, out):
    rows = [episode_row(ep, taus) for ep in eps]
    steps = [(ep, s) for ep in eps for s in ep["steps"]]
    think = [s.get("think_ms") or 0.0 for _, s in steps]
    exe = [s.get("exec_ms_rec") or 0.0 for _, s in steps]
    life_total = sum(r["life_s"] for r in rows)

    tools = defaultdict(list)
    for _, s in steps:
        tools[s.get("tool", "?")].append(s.get("exec_ms_rec") or 0.0)

    groups = defaultdict(list)
    for ep, r in zip(eps, rows):
        groups[ep.get("group_id")].append((ep, r))
    grows = []
    for gid, members in groups.items():
        if len(members) < 2:
            continue
        durs = [r["life_s"] for _, r in members]
        cmds = [[s["cmd"] for s in ep["steps"]] for ep, _ in members]
        pair = [lcp([a, b]) for i, a in enumerate(cmds) for b in cmds[i + 1:]]
        grows.append({"group_id": gid, "kind": members[0][0].get("group_kind"), "size": len(members),
                      "dur_med_s": st.median(durs), "dur_max_over_med": max(durs) / max(st.median(durs), 1e-9),
                      "dur_cv": (st.pstdev(durs) / st.mean(durs)) if st.mean(durs) else 0,
                      "steps_min": min(len(c) for c in cmds), "steps_max": max(len(c) for c in cmds),
                      "lcp_all": lcp(cmds), "lcp_pair_mean": st.mean(pair),
                      "lcp_pair_mutating": st.mean([sum(1 for s in members[0][0]["steps"][:k] if s.get("mutates"))
                                                   for k in pair]) if pair else 0})

    per_tok = [s["think_ms"] / s["tok_out"] for _, s in steps if s.get("tok_out")]
    summ = {
        "label": label, "episodes": len(rows), "tasks": len({ep["task_id"] for ep in eps}),
        "steps": len(steps), "timing": sorted({r["timing"] for r in rows}),
        "think_ms": {p: q(think, p) for p in (0.1, 0.5, 0.9, 0.99)},
        "exec_ms": {p: q(exe, p) for p in (0.1, 0.5, 0.9, 0.99)},
        "think_mean_ms": st.mean(think) if think else None, "exec_mean_ms": st.mean(exe) if exe else None,
        "ms_per_out_token_median": q(per_tok, 0.5),
        "steps_per_episode": {p: q([r["n_steps"] for r in rows], p) for p in (0.1, 0.5, 0.9)},
        "life_s": {p: q([r["life_s"] for r in rows], p) for p in (0.1, 0.5, 0.9)},
        "idle_per_episode": {p: q([r["idle"] for r in rows], p) for p in (0.1, 0.5, 0.9)},
        "idle_time_weighted": sum(r["think_s"] for r in rows) / life_total if life_total else None,
        "ends": dict(sorted(Counter(str(r["end"]) for r in rows).items())),
        "park": {}, "groups": {},
    }
    for tau in taus:
        res = sum(r[f"resumes_{tau:g}"] for r in rows)
        rate = res / life_total if life_total else 0  # resumes per sandbox-second
        summ["park"][f"{tau:g}"] = {
            "parkable_time_weighted": sum(r[f"park_{tau:g}"] * r["life_s"] for r in rows) / life_total,
            "resumes_per_sandbox_s": rate,
            "N_max_at_cap": (cap / rate) if rate else None,
        }
    if grows:
        summ["groups"] = {"n": len(grows), "kinds": sorted({g["kind"] for g in grows}),
                          "size_median": st.median([g["size"] for g in grows]),
                          "dur_max_over_med_median": st.median([g["dur_max_over_med"] for g in grows]),
                          "dur_cv_median": st.median([g["dur_cv"] for g in grows]),
                          "lcp_all_median": st.median([g["lcp_all"] for g in grows]),
                          "lcp_pair_mean_median": st.median([g["lcp_pair_mean"] for g in grows])}
    summ["concurrency"] = concurrency_profile(eps)
    MB = 1 / 2 ** 20
    anon_idle = [s["mem_anon_idle"] * MB for _, s in steps if s.get("mem_anon_idle") is not None]
    file_idle = [s["mem_file_idle"] * MB for _, s in steps if s.get("mem_file_idle") is not None]
    peaks = [ep["container_mem_peak"] * MB for ep in eps if ep.get("container_mem_peak")]
    summ["mem_mib"] = None if not anon_idle else {
        "anon_idle": {p: q(anon_idle, p) for p in (0.1, 0.5, 0.9, 0.99)},
        "file_idle": {p: q(file_idle, p) for p in (0.5, 0.9)},
        "episode_peak": {p: q(peaks, p) for p in (0.5, 0.9, 1.0)},
        "note": "anon_idle/file_idle: sandbox cgroup at the end of each think gap; peak: memory.peak per episode"}
    summ["net_steps"] = sum(1 for _, s in steps if s.get("net"))

    out.mkdir(parents=True, exist_ok=True)
    with open(out / f"{label}.steps.csv", "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["episode_id", "step", "tool", "think_ms", "exec_ms_rec", "tok_in", "tok_out", "out_len"])
        for ep in eps:
            for i, s in enumerate(ep["steps"]):
                w.writerow([ep["episode_id"], i, s.get("tool"), s.get("think_ms"), s.get("exec_ms_rec"),
                            s.get("tok_in"), s.get("tok_out"), s.get("out_len")])
    for name, data in (("episodes", rows), ("groups", grows)):
        if data:
            with open(out / f"{label}.{name}.csv", "w", newline="") as f:
                w = csv.DictWriter(f, fieldnames=list(data[0]))
                w.writeheader()
                w.writerows(data)
    with open(out / f"{label}.tools.csv", "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["tool", "n", "p50_ms", "p90_ms", "p99_ms"])
        for tool, xs in sorted(tools.items(), key=lambda kv: -len(kv[1])):
            w.writerow([tool, len(xs), q(xs, .5), q(xs, .9), q(xs, .99)])
    return summ, think, exe, rows


def plots(results, out, taus):
    try:
        import matplotlib
        matplotlib.use("Agg")
        import matplotlib.pyplot as plt
    except ImportError:
        return False
    fig, ax = plt.subplots(figsize=(5, 3.2))
    for label, (_, think, exe, _) in results.items():
        for xs, ls, what in ((think, "-", "think"), (exe, "--", "exec")):
            xs = sorted(x / 1000 for x in xs if x > 0)
            if xs:
                ax.plot(xs, [(i + 1) / len(xs) for i in range(len(xs))], ls, label=f"{label} {what}")
    ax.set_xscale("log"); ax.set_xlabel("seconds per step"); ax.set_ylabel("CDF")
    ax.legend(fontsize=6); ax.grid(alpha=.3); fig.tight_layout(); fig.savefig(out / "cdf_think_exec.png", dpi=150)
    plt.close(fig)

    fig, ax = plt.subplots(figsize=(5, 3.2))
    for label, (_, _, _, rows) in results.items():
        xs = sorted(r["idle"] for r in rows)
        ax.plot(xs, [(i + 1) / len(xs) for i in range(len(xs))], label=label)
    ax.axvline(0.5, color="gray", ls=":")
    ax.set_xlabel("idle fraction per episode (think / lifetime)"); ax.set_ylabel("CDF")
    ax.legend(fontsize=6); ax.grid(alpha=.3); fig.tight_layout(); fig.savefig(out / "cdf_idle.png", dpi=150)
    plt.close(fig)

    fig, axs = plt.subplots(1, 2, figsize=(8, 3))
    for label, (_, _, _, rows) in results.items():
        axs[0].hist([r["n_steps"] for r in rows], bins=20, alpha=.5, label=label)
        axs[1].hist([r["life_s"] / 60 for r in rows], bins=20, alpha=.5, label=label)
    axs[0].set_xlabel("steps per episode"); axs[1].set_xlabel("episode lifetime (min)")
    axs[0].legend(fontsize=6); fig.tight_layout(); fig.savefig(out / "episode_len.png", dpi=150)
    plt.close(fig)
    return True


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("inputs", nargs="+")
    ap.add_argument("--outdir", required=True)
    ap.add_argument("--label", action="append")
    ap.add_argument("--taus", default="0,2,10")
    ap.add_argument("--drop-end", action="append", default=[],
                    help="leave out episodes with this end reason (e.g. llm_error: the LLM call timed out)")
    ap.add_argument("--restore-cap", type=float, default=14.5, help="node resume throughput, per s (V3)")
    args = ap.parse_args()
    taus = [float(x) for x in args.taus.split(",")]
    out = Path(args.outdir)
    labels = args.label or [Path(p).name.replace(".tasks.jsonl", "") for p in args.inputs]
    results = {}
    for label, path in zip(labels, args.inputs):
        eps = [ep for ep in load(path) if ep.get("end") not in args.drop_end]
        results[label] = analyze(label, eps, taus, args.restore_cap, out)
    summary = {k: v[0] for k, v in results.items()}
    summary["_params"] = {"taus": taus, "restore_cap": args.restore_cap, "inputs": args.inputs,
                          "drop_end": args.drop_end}
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    drew = plots(results, out, taus)

    print(f"| trace | eps | steps/ep p50 | think p50/p90 s | exec p50/p90 s | idle (time-wtd) | idle/ep p10 | "
          + " | ".join(f"parkable τ={t:g}s" for t in taus) + " | " + " | ".join(f"N_max τ={t:g}s" for t in taus) + " |")
    print("|" + "---|" * (7 + 2 * len(taus)))
    for label, (s, *_ ) in results.items():
        f = lambda x, d=1: "—" if x is None else f"{x:.{d}f}"
        print(f"| {label} | {s['episodes']} | {f(s['steps_per_episode'][0.5],0)} | "
              f"{f(s['think_ms'][0.5]/1000)}/{f(s['think_ms'][0.9]/1000)} | "
              f"{f(s['exec_ms'][0.5]/1000,2)}/{f(s['exec_ms'][0.9]/1000,2)} | {f(s['idle_time_weighted'],3)} | "
              f"{f(s['idle_per_episode'][0.1],3)} | "
              + " | ".join(f(s['park'][f'{t:g}']['parkable_time_weighted'], 3) for t in taus) + " | "
              + " | ".join(f(s['park'][f'{t:g}']['N_max_at_cap'], 0) for t in taus) + " |")
    for label, (s, *_) in results.items():
        if s.get("mem_mib"):
            m = s["mem_mib"]
            print(f"{label}: idle anon p50/p90 = {m['anon_idle'][0.5]:.1f}/{m['anon_idle'][0.9]:.1f} MiB, "
                  f"idle file p50 = {m['file_idle'][0.5]:.1f} MiB, episode peak p50/max = "
                  f"{m['episode_peak'][0.5] or 0:.0f}/{m['episode_peak'][1.0] or 0:.0f} MiB")
    print(f"\nwrote {out}/summary.json, per-trace CSVs" + (", PNGs" if drew else " (no matplotlib: no PNGs)"))


if __name__ == "__main__":
    main()
