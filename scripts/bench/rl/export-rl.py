"""Export every recorded RL sample and summarize passing main rounds."""
import argparse
import csv
import json
from pathlib import Path
from statistics import median, quantiles

PROFILES = ("FC", "CT-runc-u", "CT-share-u")
EXPERIMENTS = ("E11", "E13", "E12")
BASE_COLUMNS = "exp profile task G mode metric value ok".split()


def jsonl(path):
    return [json.loads(line) for line in path.read_text().splitlines()] if path.is_file() else []


def select(rows, metric, **filters):
    return [row["value"] for row in rows if row["metric"] == metric and row["ok"]
            and row["value"] is not None and all(row.get(k) == v for k, v in filters.items())]


def load_rounds(base, task):
    for status_path in sorted(base.rglob("r1/exit-status")):
        directory = status_path.parent
        relative = directory.relative_to(base)
        phase = relative.parts[0]
        exp, profile = relative.parts[-3:-1]
        if exp not in EXPERIMENTS:
            continue
        rows = jsonl(directory / "samples.jsonl")
        run = relative.as_posix()
        status = int(status_path.read_text())
        samples = [
            {"task": task, **row, "profile": profile, "phase": phase, "run": run,
             "round_exit_status": status}
            for row in rows
        ]
        yield exp, profile, phase, run, status, samples, jsonl(
            directory / "checks.jsonl")


def fmt(values, p90=False):
    if not values:
        return "—"
    m = median(values)
    if p90 and len(values) > 1:
        return f"{m:.1f} / {quantiles(values, n=10, method='inclusive')[8]:.1f}"
    return f"{m:.1f}"


def report(rounds):
    passed = {}
    counts = {}
    for exp, profile, phase, run, status, rows, checks in rounds:
        ok = sum(check["ok"] for check in checks)
        print(f"{run}: exit {status}, checks {ok}/{len(checks)}, "
              f"samples {sum(row['ok'] for row in rows)}/{len(rows)}")
        if phase == "main":
            counts[exp, profile] = f"{ok}/{len(checks)}"
            if status == 0 and ok == len(checks) and all(sample["ok"] for sample in rows):
                passed[exp, profile] = rows
            else:
                passed.pop((exp, profile), None)
    print("\n| 指标 | " + " | ".join(PROFILES) + " |")
    print("| --- | ---: | ---: | ---: |")

    def row(exp, label, metric, p90=False, **filters):
        cells = []
        for profile in PROFILES:
            samples = passed.get((exp, profile), [])
            values = select(samples, metric, **filters)
            if metric in ("pss_mib", "private_mib") and 0 in select(samples, "rss_mib", **filters):
                values = []  # At least one sandbox had no usable process-memory reading.
            cells.append(fmt(values, p90))
        print(f"| {exp} {label} | " + " | ".join(cells) + " |")

    for g in (8, 16):
        for metric in ("t_first_action_ms", "t_all_started_ms", "group_wall_s", "steps_per_s",
                       "pss_mib", "private_mib"):
            row("E11", f"G={g} {metric}", metric, G=g)
    for mode in ("launch", "cold"):
        reset = {"mode": mode, "warmup": False} if mode == "launch" else {"mode": mode}
        row("E13", f"{mode} reset_ms（中位数 / p90）", "reset_ms", True, **reset)
        row("E13", f"{mode} episodes_per_h", "episodes_per_h", mode=mode)
    levels = sorted({r["level"] for (exp, _), rows in passed.items() if exp == "E12"
                     for r in rows if "level" in r})
    for level in levels:
        for metric in ("tree_pause_ms", "tree_fork_ms", "tree_snapshot_ms", "tree_capture_ms",
                       "tree_store_mib", "pss_mib", "private_mib", "tree_resume_ms"):
            row("E12", f"层 {level} {metric}", metric, level=level)
    for exp in EXPERIMENTS:
        cells = [counts.get((exp, profile), "—") for profile in PROFILES]
        print(f"| {exp} checks | " + " | ".join(cells) + " |")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("--task", default="sample-calc")
    args = parser.parse_args()
    rounds = list(load_rounds(args.base, args.task))
    samples = [row for *_, rows, checks in rounds for row in rows]
    extras = sorted({key for row in samples for key in row} - set(BASE_COLUMNS))
    with (args.base / "rl.csv").open("w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=BASE_COLUMNS + extras)
        writer.writeheader()
        writer.writerows(samples)
    report(rounds)


if __name__ == "__main__":
    main()
