#!/usr/bin/env python3
"""E5: resume time and the share of memory mapped, pause after pause (A2).

  fig_evolution.py [LABEL=]ROOT ... [-o DIR]

Give one root per configuration (or one root holding several) to draw A2's
lines: CT-share-u-naive, CT-share-u-rootmap, CT-share-u. Top: resume_ms per
iteration, median and 95% interval over the rounds. Bottom: mapped share of
the restore (share_mapped_ratio; computed from the page counts for data
recorded before the ratio was).
"""

from collections import defaultdict

import common


def ratios(rows, series):
    """{series: {iteration: [ratio]}}, from share_mapped_ratio or the counts."""
    direct = common.by(rows, "share_mapped_ratio", "iteration", series)
    if direct:
        return direct
    pages = defaultdict(dict)
    for r in rows:
        if r.get("metric", "").startswith("share_") and r.get("iteration") is not None:
            pages[(series(r), r["round"], r["iteration"])][r["metric"]] = r["value"]
    out = defaultdict(lambda: defaultdict(list))
    for (name, _round, it), m in pages.items():
        mapped = m.get("share_mapped_pages", 0)
        total = mapped + m.get("share_overlaid_pages", 0) + m.get("share_read_pages", 0)
        if total:
            out[name][it].append(mapped / total)
    return out


def main():
    args = common.parser(__doc__).parse_args()
    common.style()
    rows = common.rows(args, "E5")
    labels = {r["src"] for r in rows}
    series = lambda r: common.series_name(r, labels)  # noqa: E731
    fig, (a, b) = common.plt.subplots(2, 1, figsize=(7, 4.2), sharex=True)
    common.line(a, common.by(rows, "resume_ms", "iteration", series), ylabel="resume (ms)")
    common.line(b, ratios(rows, series), ylabel="mapped share", xlabel="pause")
    b.set_ylim(0, 1.02)
    a.legend(loc="upper left")
    common.save(fig, args, "evolution-E5")


if __name__ == "__main__":
    main()
