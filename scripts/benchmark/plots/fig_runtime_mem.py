#!/usr/bin/env python3
"""E18: each runtime's memory per sandbox through the cycles (V2).

  fig_runtime_mem.py [LABEL=]ROOT ... [-o DIR]

One column per runtime (py, pyjemalloc, go). Top: RSS per sandbox; bottom:
PSS per sandbox; one line per configuration (CT-share-u, CT-runc-u). The x
axis is the cycle: 0 launched, 1..n-1 steps, n the shrink (half the heap
freed), where what the allocator could not return shows.
"""

import common


def main():
    args = common.parser(__doc__).parse_args()
    common.style()
    rows = [r for r in common.rows(args, "E18") if r.get("state") != "source"]
    labels = {r["src"] for r in rows}
    series = lambda r: common.series_name(r, labels)  # noqa: E731
    langs = [l for l in ("py", "pyjemalloc", "go") if any(r.get("lang") == l for r in rows)]
    fig, axes = common.plt.subplots(2, len(langs), figsize=(2.6 * len(langs) + 0.6, 4.2),
                                    squeeze=False, sharex=True)
    for j, lang in enumerate(langs):
        for i, metric in enumerate(("rss_mib", "pss_mib")):
            ax = axes[i][j]
            common.line(ax, common.by(rows, metric, "cycle", series, lambda r: r.get("lang") == lang),
                        ylabel=f"{metric[:3].upper()} per sandbox (MiB)" if j == 0 else None,
                        xlabel="cycle (last: shrink)" if i == 1 else None)
            if i == 0:
                ax.set_title(lang)
    axes[0][0].legend(loc="lower left")
    common.save(fig, args, "runtime-mem-E18")


if __name__ == "__main__":
    main()
