"""Export the E5 cycles and plot the measured iterations."""
import argparse
import csv
import json
from pathlib import Path

COLUMNS = (
    "version iteration warmup chain_depth pause_ms pause_capture_ms shared_parent "
    "pause_dump_mib resume_ms resume_ready_ms store_mib share_mapped_pages "
    "share_overlaid_pages share_read_pages"
).split()


def cycles(base):
    for version in ("new", "old"):
        path = base / version / "E5/CT-share-u/r1/samples.jsonl"
        if not path.exists():
            continue
        rows = {}
        for line in path.read_text().splitlines():
            sample = json.loads(line)
            if "iteration" not in sample:
                continue
            row = rows.setdefault(sample["iteration"], {
                "version": version, "iteration": sample["iteration"], "warmup": sample["warmup"],
            })
            if sample["ok"]:
                row[sample["metric"]] = sample["value"]
                if "shared_parent" in sample:
                    row["shared_parent"] = sample["shared_parent"]
        yield from (rows[i] for i in sorted(rows))


def plot(rows, target):
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt

    fig, (resume, dump) = plt.subplots(2, 1, sharex=True, figsize=(10, 6),
                                      layout="constrained")
    for version, color in (("new", "#176D86"), ("old", "#B34F2A")):
        measured = [row for row in rows if row["version"] == version and not row["warmup"]]
        if not measured:
            continue
        ticks = [row["iteration"] for row in measured]
        for metric, style, label in (("resume_ms", "-", "resume"),
                                     ("resume_ready_ms", "--", "ready")):
            resume.plot(ticks, [row.get(metric, float("nan")) for row in measured],
                        style, color=color, label=f"{version} CRIU {label}")
        dump.plot(ticks, [row.get("pause_dump_mib", float("nan")) for row in measured],
                  color=color, label=f"{version} CRIU")
    resume.set_ylabel("Latency (ms)")
    dump.set(ylabel="Pause dump (MiB)", yscale="log", xlabel="Iteration (0-based, warmup omitted)")
    for axis in (resume, dump):
        axis.grid(alpha=.25)
        if axis.lines:
            axis.legend()
    fig.suptitle("CT-share-u, 1 GiB, 1% written per cycle, release build, 1 round")
    fig.savefig(target, dpi=170)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    base = parser.parse_args().base
    rows = list(cycles(base))
    with (base / "evolution.csv").open("w", newline="") as out:
        writer = csv.DictWriter(out, fieldnames=COLUMNS)
        writer.writeheader()
        writer.writerows(rows)
    plot(rows, base / "evolution.png")


if __name__ == "__main__":
    main()
