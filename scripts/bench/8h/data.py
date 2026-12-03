"""Create tables and figures from the preserved benchmark records."""
import argparse
from collections import defaultdict, Counter
import csv
import json
from pathlib import Path
import statistics


def jsonl(path):
    if not path.is_file():
        return []
    rows = []
    for line in path.read_text().splitlines():
        try:
            rows.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    return rows


def quantile(values, fraction):
    values = sorted(values)
    index = (len(values) - 1) * fraction
    low = int(index)
    high = min(low + 1, len(values) - 1)
    return values[low] + (values[high] - values[low]) * (index - low)


def samples(base, phase, tag, profile="*"):
    for path in sorted((base / phase / tag).glob(f"{profile}/r*/samples.jsonl")):
        yield from jsonl(path)


def vals(base, phase, tag, profile, metric, **filters):
    return [r["value"] for r in samples(base, phase, tag, profile)
            if r["metric"] == metric and r["ok"] and not r["warmup"]
            and isinstance(r["value"], (int, float))
            and all(r.get(k) == v for k, v in filters.items())]


def stats(values):
    if not values:
        return "—"
    return f"{quantile(values,.5):.1f} / {quantile(values,.9):.1f} / {max(values):.1f} [n={len(values)}]"


def table(base):
    profiles = ["FC", "CT-runc-u", "CT-share-u"]
    print("| 标签 | 指标 | FC | CT-runc-u | CT-share-u |")
    print("| --- | --- | ---: | ---: | ---: |")
    specs = [("E1", "create_ready_ms", {}), ("E1", "create_ms", {}),
             ("E5-fc + E5-current", "pause_ms", {}), ("E5-fc + E5-current", "resume_ms", {}),
             ("E5-fc + E5-current", "resume_ready_ms", {}),
             ("E6", "store_growth_mib", {"permille": 1000, "kind": "snapshot"}),
             ("E9", "exec_ms", {}), ("E9", "syscall_ns", {"where": "sandbox"}),
             ("E13", "reset_ms", {"mode": "launch"})]
    specs.extend(("E3", metric, {"n": n}) for n in (1, 8, 32)
                 for metric in ("launch_all_ms", "pss_mib"))
    specs.extend(("E4", metric, {"n": n}) for n in (1, 4, 16)
                 for metric in ("fork_ms", "fork_all_ms"))
    specs.extend(("E11", metric, {"G": g}) for g in (8, 16)
                 for metric in ("t_first_action_ms", "group_wall_s", "pss_mib"))
    for tag, metric, filters in specs:
        caption = " ".join(f"{key}={value}" for key, value in filters.items())
        cells = []
        for p in profiles:
            use = tag
            if tag.startswith("E5-fc"):
                use = {"FC": "E5-fc", "CT-runc-u": "E5-runc", "CT-share-u": "E5-current"}[p]
            cells.append(stats(vals(base, "E", use, p, metric, **filters)))
        print("| " + " | ".join((tag, f"{metric} {caption}", *cells)) + " |")


def merge_table(base):
    print("| E5 环境 | 深度 | pause_ms | resume_ms |")
    print("| --- | ---: | ---: | ---: |")
    all_events = []
    for tag in ("E5-current", "E5-before", "E5-old-criu"):
        by_iteration = defaultdict(dict)
        for row in samples(base, "E", tag, "CT-share-u"):
            if "iteration" in row and row["ok"] and not row["warmup"]:
                by_iteration[row["iteration"]][row["metric"]] = row["value"]
        groups = defaultdict(list)
        for row in by_iteration.values():
            groups[row.get("chain_depth")].append(row)
        for depth, rows in sorted(groups.items(), key=lambda kv: (kv[0] is None, kv[0] or 0)):
            cells = [stats([r[name] for r in rows if name in r]) for name in ("pause_ms", "resume_ms")]
            print(f"| {tag} | {depth} | " + " | ".join(cells) + " |")
        path = base / "E" / tag / "CT-share-u/r1/server.log"
        if path.is_file():
            messages = Counter(x.get("fields", {}).get("message") for x in jsonl(path))
            all_events.append((tag, [messages[key] for key in (
                "dump chain merged; later dumps build on it",
                "later dumps build on the merged chain", "dump chain is long; dumping everything")]))
    print("\n| E5 环境 | 合并成功日志 | 采纳日志 | MAX_DEPTH 全量日志 |")
    print("| --- | ---: | ---: | ---: |")
    for tag, counts in all_events:
        print("| " + " | ".join((tag, *(str(n) for n in counts))) + " |")


def grouped_csv(base):
    grouped = defaultdict(list)
    for path in sorted((base / "E").rglob("samples.jsonl")):
        tag, profile, round_name = path.relative_to(base / "E").parts[:3]
        for row in jsonl(path):
            if row["ok"] and not row["warmup"] and isinstance(row["value"], (float, int)):
                params = tuple((k, row[k]) for k in ("n", "G", "kind", "mode", "permille", "where")
                               if row.get(k) is not None)
                grouped[tag, profile, row["metric"], params].append(row["value"])
    with (base / "E/percentiles.csv").open("w", newline="") as target:
        writer = csv.writer(target)
        writer.writerow(["tag", "profile", "metric", "parameters", "n", "p50", "p90", "max"])
        for (tag, profile, metric, params), group in sorted(grouped.items(), key=lambda x: str(x[0])):
            writer.writerow((tag, profile, metric, dict(params), len(group),
                             quantile(group, .5), quantile(group, .9), max(group)))


def figures(base):
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt

    profiles = ["FC", "CT-runc-u", "CT-share-u"]
    for metric, ylabel, filename in (
        ("launch_all_ms", "Launch all and verify (ms)", "launch-concurrency.png"),
        ("pss_mib", "PSS per instance (MiB)", "pss-concurrency.png"),
    ):
        fig, ax = plt.subplots(layout="constrained")
        drawn = False
        for profile in profiles:
            data = [(level, vals(base, "E", "E3", profile, metric, n=level)) for level in (1, 8, 32)]
            data = [(level, group) for level, group in data if group]
            if data:
                shown, groups = zip(*data)
                ax.plot(shown, [statistics.median(group) for group in groups], marker="o", label=profile)
                drawn = True
        if drawn:
            ax.set(xlabel="Concurrent launches", ylabel=ylabel, xticks=[1, 8, 32])
            ax.legend()
            ax.grid(alpha=.2)
            fig.savefig(base / "E" / filename, dpi=160)
        plt.close(fig)
    fig, ax = plt.subplots(layout="constrained")
    drawn = False
    for tag, label in (("E5-current", "1363145 + new CRIU"),
                       ("E5-before", "a9023b5 + new CRIU"),
                       ("E5-old-criu", "1363145 + old CRIU")):
        points = [(r["iteration"], r["value"]) for r in samples(base, "E", tag, "CT-share-u")
                  if r["metric"] == "resume_ms" and r["ok"] and not r["warmup"]]
        if points:
            ax.plot(*zip(*points), label=label)
            drawn = True
    if drawn:
        ax.set(xlabel="Iteration (zero-based, warmups omitted)", ylabel="Resume API (ms)")
        ax.legend()
        ax.grid(alpha=.2)
        fig.savefig(base / "E/e5-resume.png", dpi=160)
    plt.close(fig)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    args = parser.parse_args()
    if (args.base / "E").is_dir():
        grouped_csv(args.base)
        table(args.base)
        print()
        merge_table(args.base)
        figures(args.base)


if __name__ == "__main__":
    main()
