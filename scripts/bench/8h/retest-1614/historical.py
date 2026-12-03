"""Collect the pre-existing workload parameters and distributions used for comparison."""
import csv
import json
from pathlib import Path
from collections import defaultdict
import statistics
import sys

out = Path(sys.argv[1])
parent = out.parent.parent
with (out / "historical.csv").open("w") as target:
    csvout = csv.writer(target)
    csvout.writerow(("run", "profile", "experiment", "metric", "filter", "success_n", "p50",
                     "min", "max", "load", "commit", "criu_binary_sha256", "requested_samples"))
    configs = [
        ("perf-1130", "E1", {"create_ready_ms"}, []),
        ("perf-1201-v3", "E6", {"store_growth_mib"}, ["kind", "permille", "rep"]),
        ("perf-1201-final/old", "E6", {"store_growth_mib"}, ["kind", "permille", "rep"]),
        ("perf-1201-final/new", "E6", {"store_growth_mib"}, ["kind", "permille", "rep"]),
        ("rl-2026-12-02/main", "E11", {"t_first_action_ms", "group_wall_s", "steps_per_s"}, ["G"]),
        ("rl-2026-12-02/main", "E13", {"reset_ms", "episode_s", "episodes_per_h"}, ["mode"])]
    for old, exp, measures, keys in configs:
        for file in sorted((parent / old / exp).glob("*/r*/samples.jsonl")):
            by = defaultdict(list)
            for line in file.open():
                row = json.loads(line)
                if row.get("warmup") or not row.get("ok") or row["metric"] not in measures:
                    continue
                if exp == "E6" and (row.get("kind") != "snapshot" or row.get("permille") != 1000):
                    continue
                if isinstance(row["value"], (float, int)):
                    by[(row["metric"], tuple((k, row.get(k)) for k in keys))].append(row["value"])
            env = json.loads(file.with_name("env.json").read_text())
            for (metric, params), values in by.items():
                csvout.writerow((file.parent.relative_to(parent), env["profile"], exp, metric,
                                 json.dumps(dict(params)), len(values), statistics.median(values),
                                 min(values), max(values), env["uptime"], env.get("commit"),
                                 env.get("criu_binary_sha256"), env.get("args",{}).get("samples")))
