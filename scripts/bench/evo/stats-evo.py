"""Summarize measured E5 cycles and the three 20-cycle reference rounds."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
from statistics import mean, median, quantiles

from importlib import import_module

cycles = import_module("plot-evo").cycles


def stats(values):
    return f"median {median(values):.1f}, p90 {quantiles(values, n=10, method='inclusive')[8]:.1f}"


def analyze(rows):
    measured = [row for row in rows if not row["warmup"] and "resume_ms" in row]
    values = [row["resume_ms"] for row in measured]
    print(f"resume ms: {len(values)} cycles, {stats(values)}; "
          f"first/last 10 avg {mean(values[:10]):.1f}/{mean(values[-10:]):.1f}")
    for metric in ("chain_depth", "pause_dump_mib", "pause_ms", "store_mib"):
        samples = [(row[metric], row["iteration"]) for row in rows if metric in row]
        if samples:
            print(f"{metric}: min {min(samples)}, max {max(samples)}, last {samples[-1]}")
    full = [(row["iteration"], round(row["pause_dump_mib"], 1), round(row["pause_ms"], 1))
            for row in rows if row.get("shared_parent") is False and "pause_dump_mib" in row]
    print(f"Full captures (iteration, dump MiB, pause ms): {full}")
    climbs = defaultdict(list)
    for prev, row in zip(measured, measured[1:]):
        if row.get("chain_depth", 0) == prev.get("chain_depth", 0) + 1:
            climbs[row["chain_depth"]].append(row["resume_ms"] - prev["resume_ms"])
    deltas = [delta for group in climbs.values() for delta in group]
    if deltas:
        print(f"Adjacent cycles where depth rose by one: {len(deltas)} pairs, "
              f"mean {mean(deltas):.1f}, median {median(deltas):.1f} ms")
    ratios = [(row["iteration"], row["share_mapped_pages"] /
               (row["share_mapped_pages"] + row["share_read_pages"]))
              for row in measured if "share_mapped_pages" in row and "share_read_pages" in row
              and row["share_mapped_pages"] + row["share_read_pages"]]
    if ratios:
        print(f"Mapped ratio: first {ratios[0]}, last {ratios[-1]}, range "
              f"{min(r for _, r in ratios):.2%}–{max(r for _, r in ratios):.2%}; "
              f"first/last 10 average {mean(r for _, r in ratios[:10]):.2%}/"
              f"{mean(r for _, r in ratios[-10:]):.2%}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    base = parser.parse_args().base
    rows = list(cycles(base))
    for version in ("new", "old"):
        print(version)
        selected = [row for row in rows if row["version"] == version]
        if any("resume_ms" in row and not row["warmup"] for row in selected):
            analyze(selected)
        reference = base.parent / "perf-1201-final" / version / "E5/CT-share-u"
        for path in sorted(reference.glob("r*/samples.jsonl")):
            samples = defaultdict(list)
            for line in path.read_text().splitlines():
                row = json.loads(line)
                if row["ok"] and not row["warmup"] and row["value"] is not None:
                    samples[row["metric"]].append(row["value"])
            print(f"Reference {path.parent.name}: resume ms {stats(samples['resume_ms'])}; "
                  f"max pause {max(samples['pause_ms']):.1f} ms; "
                  f"max dump {max(samples['pause_dump_mib']):.1f} MiB")


if __name__ == "__main__":
    main()
