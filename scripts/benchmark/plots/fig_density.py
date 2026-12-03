#!/usr/bin/env python3
"""E15 / Exp-1: what a node holds, and what it costs each step, by concurrency.

  fig_density.py [LABEL=]ROOT ... [-o DIR] [--budget-mib M] [--slo-ms S]

One line per configuration and park_tau (and root label, with several
roots). x is the number of trainers K (node concurrency is K x the episodes
of a logical step). Panels: the node's peak memory; the p99 of the time a
step's action waited on the environment (step_extra_ms); the median
training-step inflation (wall over ideal). With --budget-mib and --slo-ms,
prints each line's largest K whose peak memory and p99 fit both.
"""

from collections import defaultdict

import common
from analyze import percentile


def series_of(rows, labels):
    def name(r):
        tau = r.get("park_tau")
        park = "keep" if tau is None or tau < 0 else f"park {tau:g}s"
        base = f"{r['config']} {park}"
        return f"{r['src']}: {base}" if len(labels) > 1 else base
    return name


def stat(rows, metric, series, fn):
    data = defaultdict(lambda: defaultdict(list))
    for r in rows:
        if r.get("metric") == metric and r.get("K") is not None and r.get("ok", True):
            data[series(r)][r["K"]].append(r["value"])
    return {s: {k: fn(v) for k, v in pts.items()} for s, pts in data.items()}


def plot(ax, data, ylabel, logy=False):
    for i, (name, pts) in enumerate(sorted(data.items())):
        xs = sorted(pts)
        ax.plot(xs, [pts[x] for x in xs], marker=common.MARKERS[i % len(common.MARKERS)], markersize=3.5,
                linewidth=1.2, label=name, color=common.color(name.split(" park")[0].split(" keep")[0]))
    ax.set_xlabel("trainers K")
    ax.set_ylabel(ylabel)
    ax.set_xscale("log", base=2)
    if logy:
        ax.set_yscale("log")


def main():
    p = common.parser(__doc__)
    p.add_argument("--budget-mib", type=float)
    p.add_argument("--slo-ms", type=float)
    args = p.parse_args()
    common.style()
    rows = common.rows(args, "E15")
    labels = {r["src"] for r in rows}
    series = series_of(rows, labels)
    peak = stat(rows, "peak_node_mem_mib", series, max)
    p99 = stat(rows, "step_extra_ms", series, lambda v: percentile(v, 0.99))
    infl = stat(rows, "train_step_inflation", series, lambda v: percentile(v, 0.5))
    fig, axes = common.plt.subplots(1, 3, figsize=(9, 2.7))
    plot(axes[0], {k: {x: v / 1024 for x, v in pts.items()} for k, pts in peak.items()}, "peak node memory (GiB)")
    plot(axes[1], p99, "step wait p99 (ms)", logy=True)
    plot(axes[2], infl, "training step / ideal")
    axes[0].legend(loc="upper left", fontsize=7)
    common.save(fig, args, "density-E15")
    if args.budget_mib and args.slo_ms:
        print(f"largest K within {args.budget_mib:g} MiB and p99 {args.slo_ms:g} ms:")
        for name in sorted(peak):
            fits = [k for k in peak[name] if peak[name][k] <= args.budget_mib
                    and p99.get(name, {}).get(k, float("inf")) <= args.slo_ms]
            print(f"  {name}: {max(fits) if fits else 'none'}")


if __name__ == "__main__":
    main()
