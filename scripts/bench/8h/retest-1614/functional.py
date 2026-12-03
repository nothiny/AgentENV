"""Render functional verdicts from per-attempt records, preserving retries."""
from collections import defaultdict
from pathlib import Path
import json
import re
import sys

base = Path(sys.argv[1])
dest = base/"H"
groups = defaultdict(list)
for r in json.loads((dest/"suites.json").read_text()):
    groups[r["mode"],r["suite"]].append(r)


def brief(text):
    return text.replace("|","\\|").replace("\n"," ")[:150]


with (dest/"functional.md").open("w") as f:
    print("| 配置 / 套件 | 各次退出码 | 各次 PASS/FAIL | 状态与失败证据 | 日志目录 |",
          "|---|---|---|---|---|",sep="\n",file=f)
    for (mode,suite),runs in groups.items():
        codes=[r["rc"] for r in runs]
        state = "通过" if not any(codes) else ("有通过也有失败" if 0 in codes else f"已记录 {len(codes)} 次失败")
        notes=[]
        if suite=="review":
            notes.append("跳过链接穿越检查")
        if suite=="c2" and any(codes):
            notes.append("P3-001" if any("outbound HTTP" in line for r in runs for line in r["fail"]) else "")
        if suite=="multinode-chain-runc" and mode=="userns":
            notes.append("P2-001")
        if any(codes):
            first=next((r for r in runs if r["rc"]),None)
            if first and first["fail"]:
                notes.append(brief(first["fail"][0]))
            if first:
                path=dest/f"{mode}-{suite}-r{first['trial']}.txt"
                excerpt=path.read_text(errors="replace") if path.is_file() else ""
                if "Unable to set a monotonic clock offset" in excerpt:
                    notes.append("CRIU timens 设时钟偏移失败")
                if "Failed getting raw image fd" in excerpt:
                    notes.append("raw image fd 错误")
        print(f"| {mode} / {suite} | "+", ".join(map(str,codes))+" | "+
              ", ".join(f"{r['pass']}/{len(r['fail'])}" for r in runs)+" | "+state+
              ("，"+"，".join(n for n in notes if n) if notes else "")+
              f" | B/{mode}/{suite}/r*/ |",file=f)
    print("| 两种配置 / c2b | — | — | 原套件需在开发容器设备路径上 bind 并打开设备，本轮跳过 | B/skipped.tsv |",file=f)
