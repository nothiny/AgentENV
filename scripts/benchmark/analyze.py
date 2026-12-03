#!/usr/bin/env python3
"""Summarizes benchmark rounds (spec section 6).

  analyze.py ROOT [--baseline CT-runc] [--out ROOT/summary]

Reads every samples.jsonl and checks.jsonl under ROOT and writes:
  summary.csv   exp, config, metric, params -> n, rounds, p50, p95, p99, mean,
                min, max, and the per-round medians' min and max
  ratios.csv    each config's p50 over the baseline's for the same exp,
                metric and params, with a bootstrap 95% interval (n >= 10)
  checks.csv    failed correctness checks
Warm-up samples and samples with ok=false are left out of the statistics.
"""

import argparse
import csv
import json
import random
import statistics
from collections import defaultdict
from pathlib import Path

PARAMS = ("n", "G", "concurrency", "permille", "kind", "state", "mode", "where", "stride",
          "level", "image", "task", "budget_mib", "write_permille", "op", "cache", "runtime",
          "lang", "phase", "cycle", "mode", "K", "park_tau", "think_scale", "start")
SKIP_PARAMS = {"task"}  # summarized across tasks


def percentile(values, q):
    if not values:
        return None
    values = sorted(values)
    k = (len(values) - 1) * q
    lo, hi = int(k), min(int(k) + 1, len(values) - 1)
    return values[lo] + (values[hi] - values[lo]) * (k - lo)


def load(root):
    samples, checks = [], []
    for path in Path(root).rglob("samples.jsonl"):
        for line in path.read_text().splitlines():
            try:
                samples.append(json.loads(line))
            except ValueError:
                pass
    for path in Path(root).rglob("checks.jsonl"):
        for line in path.read_text().splitlines():
            try:
                checks.append(json.loads(line))
            except ValueError:
                pass
    return samples, checks


def key(row):
    params = tuple((p, row.get(p)) for p in PARAMS if p not in SKIP_PARAMS and row.get(p) is not None)
    return row["exp"], row["config"], row["metric"], params


def without_runtime(params):
    return tuple(p for p in params if p[0] != "runtime")


def bootstrap_ratio(a, b, iterations=1000, seed=7):
    rng = random.Random(seed)
    ratios = []
    for _ in range(iterations):
        ma = statistics.median(rng.choices(a, k=len(a)))
        mb = statistics.median(rng.choices(b, k=len(b)))
        if mb:
            ratios.append(ma / mb)
    if not ratios:
        return None, None
    return percentile(ratios, 0.025), percentile(ratios, 0.975)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("root", type=Path)
    ap.add_argument("--baseline", default="CT-runc")
    ap.add_argument("--out", type=Path)
    args = ap.parse_args()
    out = args.out or args.root / "summary"
    out.mkdir(parents=True, exist_ok=True)
    samples, checks = load(args.root)
    groups = defaultdict(list)
    by_round = defaultdict(lambda: defaultdict(list))
    for row in samples:
        if row.get("warmup") or not row.get("ok", True) or not isinstance(row.get("value"), (int, float)):
            continue
        k = key(row)
        groups[k].append(float(row["value"]))
        by_round[k][row.get("round")].append(float(row["value"]))
    with (out / "summary.csv").open("w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["exp", "config", "metric", "params", "n", "rounds", "p50", "p95", "p99", "mean",
                    "min", "max", "round_median_min", "round_median_max"])
        for k in sorted(groups, key=str):
            v = groups[k]
            medians = [statistics.median(x) for x in by_round[k].values()]
            w.writerow([k[0], k[1], k[2], ";".join(f"{a}={b}" for a, b in k[3]), len(v),
                        len(by_round[k]), percentile(v, .5), percentile(v, .95), percentile(v, .99),
                        statistics.fmean(v), min(v), max(v), min(medians), max(medians)])
    with (out / "ratios.csv").open("w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["exp", "metric", "params", "config", "baseline", "ratio_p50", "ci_low", "ci_high",
                    "n", "n_baseline"])
        for k, v in sorted(groups.items(), key=lambda kv: str(kv[0])):
            exp, config, metric, params = k
            # The runtime names a profile's own runtime (firecracker, runc):
            # match the baseline on the workload's parameters only.
            base = groups.get((exp, args.baseline, metric, params)) or next(
                (v2 for (e2, c2, m2, p2), v2 in groups.items()
                 if (e2, c2, m2) == (exp, args.baseline, metric)
                 and without_runtime(p2) == without_runtime(params)), None)
            if config == args.baseline or not base:
                continue
            mb = statistics.median(base)
            ratio = statistics.median(v) / mb if mb else None
            lo, hi = bootstrap_ratio(v, base) if min(len(v), len(base)) >= 10 else (None, None)
            w.writerow([exp, metric, ";".join(f"{a}={b}" for a, b in params), config, args.baseline,
                        ratio, lo, hi, len(v), len(base)])
    failed = [c for c in checks if not c.get("ok")]
    with (out / "checks.csv").open("w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["exp", "config", "round", "check", "detail"])
        for c in failed:
            detail = {k: v for k, v in c.items() if k not in ("exp", "config", "round", "check", "ok")}
            w.writerow([c.get("exp"), c.get("config"), c.get("round"), c.get("check"), json.dumps(detail)])
    total = len(checks)
    print(f"{len(samples)} samples, {len(groups)} groups; {len(failed)} of {total} checks failed -> {out}")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
