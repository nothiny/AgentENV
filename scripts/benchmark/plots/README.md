# Figures

Scripts that draw the paper's figures straight from bench data, so a rerun
is a re-plot (no numbers copied by hand). They need matplotlib, which the dev
container lacks: run them on the host (`python3 fig_x.py …`). Container paths
(`/state/…`) are mapped to the host's state directory (`--state`, default
yzd_106's).

| Script | Data | Figure |
|---|---|---|
| `fig_scaling.py [--exp E3\|E4]` | E3 or E4 run directories | time to N verified sandboxes, and PSS per sandbox, by N (V3, main figure 1's start) |
| `fig_evolution.py` | E5 run directories | resume time and the mapped share, pause after pause (A2) |
| `fig_runtime_mem.py` | E18 run directory | RSS and PSS per sandbox through the cycles, per runtime (V2) |
| `fig_hotset.py` | hotset.sh output directories (`hotset_report.py` first) | ready time, first step, demand bytes by mode; recall/precision (V4) |

Each takes one or more `[LABEL=]ROOT` (a label names the root in the legend
when there are several) and `-o OUT_DIR` (default `./figures`), and writes
PDF and PNG. Lines are medians over every sample of every round, with
bootstrap 95% intervals (`common.py`, which reuses `analyze.py`'s loader).

Examples:

```bash
python3 fig_scaling.py /state/bench/week1/V3/E3 -o /tmp/fig
python3 fig_evolution.py naive=/state/bench/A2/naive rootmap=/state/bench/A2/rootmap ours=/state/bench/A2/ours
python3 fig_runtime_mem.py /state/bench/week1/E18
python3 fig_hotset.py d20=/state/bench/week1/V4/d20 d2=/state/bench/week1/V4/d2
```
