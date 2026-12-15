"""Render multi-process benchmark results.json into GitHub-ready Markdown tables."""
import argparse
import json
from pathlib import Path


def _fmt_ms(summary: dict | None, key: str) -> str:
    if not summary or key not in summary:
        return "—"
    return f"{summary[key]['p50']:.1f} ms"


def _fmt_mib(summary: dict | None, key: str) -> str:
    if not summary or key not in summary:
        return "—"
    return f"{summary[key]['p50']:.1f} MiB"


def _fmt_bytes(summary: dict | None, key: str) -> str:
    if not summary or key not in summary:
        return "—"
    mb = summary[key]["p50"] / (1024 * 1024)
    return f"{mb:.1f} MiB"


def render_markdown(manifest: dict, results: list[dict]) -> str:
    by_wl: dict[str, dict[str, dict]] = {}
    order: list[str] = []
    for r in results:
        w = r["workload"]
        if w not in by_wl:
            by_wl[w] = {}
            order.append(w)
        by_wl[w][r["profile"]] = r

    lines = [
        "# Multi-Process & Real-Agent Workload Benchmark Report",
        "",
        f"- **Host**: `{manifest.get('machine')}`, Linux `{manifest.get('kernel')}`, `{manifest.get('cpus')}` CPUs",
        f"- **Config**: `count={manifest.get('count')}` concurrent restores/forks, "
        f"`rounds={manifest.get('rounds')}` measured rounds (+ warmup w/ server restart), "
        f"`tree_mib={manifest.get('tree_mib')} MiB`",
        "",
        "## 1. Compatibility & Measured Process-Tree Complexity",
        "",
        "| Workload | RAM | Procs | Threads | VMAs | Open FDs | Guest RSS | Firecracker | Baseline CRIU (`copy`) | Optimized CRIU (`shared`) |",
        "|---|---:|---:|---:|---:|---:|---:|:---:|:---:|:---:|",
    ]

    for w in order:
        cells = by_wl[w]
        sample_cell = next((c for c in cells.values() if c.get("tree_stats")), next(iter(cells.values())))
        ts = sample_cell.get("tree_stats") or {}
        ram = f"{sample_cell.get('memory_mb', '?')} MiB"
        status = []
        for p in ("firecracker", "copy", "shared"):
            c = cells.get(p)
            if not c:
                status.append("—")
            elif c["ok"]:
                status.append(f"✅ ({c['passed_rounds']}/{c['rounds']})")
            else:
                status.append("❌")
        lines.append(
            f"| `{w}` | {ram} | {ts.get('proc_count', '—')} | {ts.get('thread_count', '—')} | "
            f"{ts.get('vma_count', '—')} | {ts.get('fd_count', '—')} | {ts.get('guest_rss_mib', '—')} MiB | "
            f"{status[0]} | {status[1]} | {status[2]} |"
        )

    lines += [
        "",
        "## 2. Lifecycle Performance Summary (Medians, p50)",
        "",
        "| Workload | Profile | Capture API | Frozen | Launch API | Launch→Cmd | Verified×N | Total PSS×N | Recapture API | Delta Packed | Pause | Resume→Cmd | Fork×N API |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for w in order:
        for p in ("firecracker", "copy", "shared"):
            c = by_wl[w].get(p)
            if not c:
                continue
            if not c["ok"]:
                err_short = (c.get("error") or "failed").splitlines()[0][:80]
                lines.append(f"| `{w}` | `{p}` | FAILED: `{err_short}` | — | — | — | — | — | — | — | — | — | — |")
                continue
            s = c["summary"]
            lines.append(
                f"| `{w}` | `{p}` | {_fmt_ms(s, 'capture_api_ms')} | {_fmt_ms(s, 'capture_frozen_ms')} | "
                f"{_fmt_ms(s, 'launch_api_ms')} | {_fmt_ms(s, 'launch_to_command_ms')} | "
                f"{_fmt_ms(s, 'launch_all_verified_ms')} | {_fmt_mib(s, 'launch_total_pss_mib')} | "
                f"{_fmt_ms(s, 'recapture_api_ms')} | {_fmt_bytes(s, 'recapture_packed_bytes')} | "
                f"{_fmt_ms(s, 'pause_api_ms')} | {_fmt_ms(s, 'resume_to_command_ms')} | {_fmt_ms(s, 'fork_api_ms')} |"
            )

    failures = [r for r in results if not r["ok"]]
    if failures:
        lines += ["", "## 3. Failure Diagnostics", ""]
        for r in failures:
            lines.append(f"### `{r['workload']}` / `{r['profile']}`")
            lines.append(f"- **Error**: `{r.get('error')}`")
            diag = r.get("diagnostics") or []
            if diag:
                lines.append("- **Log excerpts**:")
                lines.append("```")
                lines.extend(diag[-12:])
                lines.append("```")
            lines.append("")

    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results_json", type=Path)
    args = parser.parse_args()
    payload = json.loads(args.results_json.read_text())
    print(render_markdown(payload["manifest"], payload["results"]))


if __name__ == "__main__":
    main()
