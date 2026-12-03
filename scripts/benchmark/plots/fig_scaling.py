#!/usr/bin/env python3
"""E3 (or E4): time to have N sandboxes verified, and each one's PSS, by N.

  fig_scaling.py [LABEL=]ROOT ... [-o DIR] [--exp E3|E4]

Left: launch_all_ms (E3) or fork_all_ms (E4), median and 95% interval over
the rounds. Right: PSS per sandbox after the verify.
"""

import common


def main():
    p = common.parser(__doc__)
    p.add_argument("--exp", default="E3", choices=["E3", "E4"])
    args = p.parse_args()
    common.style()
    rows = common.rows(args, args.exp)
    labels = {r["src"] for r in rows}
    series = lambda r: common.series_name(r, labels)  # noqa: E731
    metric = "launch_all_ms" if args.exp == "E3" else "fork_all_ms"
    fig, (a, b) = common.plt.subplots(1, 2, figsize=(7, 2.6))
    common.line(a, {k: {x: [v / 1000 for v in vs] for x, vs in pts.items()}
                    for k, pts in common.by(rows, metric, "n", series).items()},
                ylabel="all verified (s)", xlabel="N", logx=True)
    common.line(b, common.by(rows, "pss_mib", "n", series, lambda r: r.get("state") == "after-verify"),
                ylabel="PSS per sandbox (MiB)", xlabel="N", logx=True)
    b.set_yscale("log")
    a.legend(loc="upper left")
    common.save(fig, args, f"scaling-{args.exp}")


if __name__ == "__main__":
    main()
