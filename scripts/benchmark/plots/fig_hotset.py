#!/usr/bin/env python3
"""hotset.sh: a cold node's launch of S3 by mode (V4, Exp-3).

  fig_hotset.py [LABEL=]OUT ... [-o DIR]

OUT is a hotset.sh output directory; its report.json (written by
hotset_report.py) holds the recall and precision, results.jsonl the rest.
One group of bars per mode (eager, nohot, stale, hot), one bar per OUT (e.g.
d20=..., d2=... for the two delays): time to ready, the first step's wall
time, and the bytes reads waited for (demand). Recall/precision are written
over the first step's bars.
"""

import json

import common

MODES = ["eager", "nohot", "stale", "hot"]


def load(path):
    report = path / "report.json"
    if report.exists():
        return {r["mode"]: r for r in json.loads(report.read_text())}
    rows = [json.loads(l) for l in (path / "results.jsonl").read_text().splitlines() if l.strip()]
    return {r["mode"]: r for r in rows}


def main():
    args = common.parser(__doc__).parse_args()
    common.style()
    runs = [(label, load(path)) for label, path in common.roots(args)]
    modes = [m for m in MODES if any(m in r for _, r in runs)]
    panels = [("ready_ms", "launch to ready (s)", 1e-3), ("first_step_wall_ms", "first step (s)", 1e-3),
              ("demand_bytes", "fetched on demand (MiB)", 1 / 2**20)]
    fig, axes = common.plt.subplots(1, len(panels), figsize=(7.5, 2.4))
    width = 0.8 / len(runs)
    for ax, (key, ylabel, scale) in zip(axes, panels):
        for i, (label, run) in enumerate(runs):
            xs = [k + i * width for k in range(len(modes))]
            ys = [(run.get(m) or {}).get(key, 0) * scale for m in modes]
            bars = ax.bar(xs, ys, width, label=label)
            if key == "first_step_wall_ms":
                for x, y, m in zip(xs, ys, modes):
                    r = run.get(m) or {}
                    if r.get("recall") is not None:
                        ax.annotate(f"r{r['recall']:.0%}\np{r['precision']:.0%}", (x, y),
                                    ha="center", va="bottom", fontsize=6)
            del bars
        ax.set_xticks([k + width * (len(runs) - 1) / 2 for k in range(len(modes))], modes)
        ax.set_ylabel(ylabel)
    if len(runs) > 1:
        axes[0].legend()
    common.save(fig, args, "hotset")


if __name__ == "__main__":
    main()
