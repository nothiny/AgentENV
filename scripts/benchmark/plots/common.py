"""Shared loading, statistics and style for the paper's figures.

Every figure script takes one or more data roots, each optionally labelled:

  fig_x.py [LABEL=]ROOT ... [-o OUT_DIR] [--state /var/tmp/i_yinzida/aenv-ct/state]

A ROOT is a run.sh output directory (or anything above it: every
samples.jsonl below it is read). Paths starting with /state (container
paths) are mapped to --state, so the scripts also run on the host, where
matplotlib is (the dev container has none).
"""

import argparse
import random
import statistics
import sys
from collections import defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

from analyze import load, percentile  # noqa: E402

import matplotlib  # noqa: E402

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402

# One colour per configuration, the same in every figure.
COLORS = {
    "CT-share-u": "#1f77b4", "CT-share": "#4a98c9", "CT-share-u-rootmap": "#9467bd",
    "CT-share-u-naive": "#c5b0d5", "CT-runc-u": "#ff7f0e", "CT-runc": "#ffbb78",
    "CT-reread": "#8c564b", "CT-uffd": "#e377c2", "FC": "#2ca02c",
}
MARKERS = "osD^v<>p*h"


def style():
    plt.rcParams.update({
        "font.size": 9, "axes.titlesize": 9, "axes.labelsize": 9, "legend.fontsize": 8,
        "xtick.labelsize": 8, "ytick.labelsize": 8, "figure.dpi": 150,
        "axes.grid": True, "grid.alpha": 0.3, "axes.spines.top": False, "axes.spines.right": False,
        "pdf.fonttype": 42, "ps.fonttype": 42,
    })


def parser(doc):
    p = argparse.ArgumentParser(description=doc, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("roots", nargs="+", help="[LABEL=]ROOT")
    p.add_argument("-o", "--out", default="figures", help="output directory (default ./figures)")
    p.add_argument("--state", default="/var/tmp/i_yinzida/aenv-ct/state",
                   help="host path of the container's /state")
    return p


def host_path(path, state):
    path = str(path)
    if path.startswith("/state/") and not Path(path).exists():
        return Path(state) / path[len("/state/"):]
    return Path(path)


def roots(args):
    """[(label, path)]; the label defaults to the root's name."""
    out = []
    for spec in args.roots:
        label, _, path = spec.rpartition("=")
        path = host_path(path, args.state)
        out.append((label or path.name, path))
    return out


def rows(args, exp=None):
    """Samples of every root, each with its root's label in "src"; warm-up
    samples and ok=false samples are kept (figures decide)."""
    out = []
    for label, path in roots(args):
        samples, _ = load(path)
        for r in samples:
            if exp and r.get("exp") != exp:
                continue
            r["src"] = label
            out.append(r)
    if not out:
        raise SystemExit(f"no samples{f' of {exp}' if exp else ''} under {', '.join(args.roots)}")
    return out


def series_name(row, labels):
    """The line a row belongs to: its config, prefixed by the root's label
    when there is more than one root."""
    return f"{row['src']}: {row['config']}" if len(labels) > 1 else row["config"]


def color(name):
    config = name.split(": ")[-1]
    return COLORS.get(config)


def median_ci(values, iterations=1000, seed=7):
    """Median and a bootstrap 95% interval of it (None, None under 3 values)."""
    values = [v for v in values if v is not None]
    if not values:
        return None, None, None
    m = statistics.median(values)
    if len(values) < 3:
        return m, None, None
    rng = random.Random(seed)
    meds = [statistics.median(rng.choices(values, k=len(values))) for _ in range(iterations)]
    return m, percentile(meds, 0.025), percentile(meds, 0.975)


def by(rows_, metric, x, series, where=None):
    """{series: {x: [values]}} for one metric."""
    out = defaultdict(lambda: defaultdict(list))
    for r in rows_:
        if r.get("metric") != metric or r.get(x) is None:
            continue
        if not r.get("ok", True) or (where and not where(r)):
            continue
        out[series(r)][r[x]].append(r["value"])
    return out


def line(ax, data, ylabel=None, xlabel=None, logx=False):
    """One line per series: medians with their 95% intervals."""
    names = sorted(data)
    colors = [color(n) for n in names]
    if None in colors or len(set(colors)) < len(colors):
        # A config in several roots (old vs new): let each line have its own.
        colors = [f"C{i % 10}" for i in range(len(names))]
    for i, (name, points) in enumerate((n, data[n]) for n in names):
        xs = sorted(points)
        stats = [median_ci(points[x]) for x in xs]
        ys = [s[0] for s in stats]
        lo = [s[0] - s[1] if s[1] is not None else 0 for s in stats]
        hi = [s[2] - s[0] if s[2] is not None else 0 for s in stats]
        ax.errorbar(xs, ys, yerr=[lo, hi], label=name, color=colors[i],
                    marker=MARKERS[i % len(MARKERS)], markersize=3.5, linewidth=1.2, capsize=2)
    if logx:
        ax.set_xscale("log", base=2)
    if xlabel:
        ax.set_xlabel(xlabel)
    if ylabel:
        ax.set_ylabel(ylabel)


def save(fig, args, name):
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    fig.tight_layout()
    for ext in ("pdf", "png"):
        fig.savefig(out / f"{name}.{ext}", bbox_inches="tight")
    print(f"wrote {out / name}.pdf and .png")
