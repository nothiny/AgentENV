"""Align back-to-back E5 pauses with successful merge completion and estimated active intervals."""
from bisect import bisect_right
from collections import Counter, defaultdict
import csv
from datetime import datetime
import json
from pathlib import Path
from statistics import median
import sys

b=Path(sys.argv[1])
h=b/"H"
def rows(p):
    if p.is_file():
        for line in p.open(errors="replace"):
            try:yield json.loads(line)
            except ValueError:continue

summary=defaultdict(list)
counts={}
requests=[]
for tag in ("E5-current","E5-before","E5-old-criu"):
    rd=b/"E"/tag/"CT-share-u/r1"
    if not (rd/"server.log").is_file():continue
    counts[tag]=True
    records=list(rows(rd/"server.log"))
    sids=Counter(e["fields"]["container"] for e in records if e.get("fields",{}).get("message")=="container paused" and e["fields"].get("container"))
    sid=sids.most_common(1)[0][0] if sids else None
    periods=[]
    for e in records:
        f=e.get("fields",{})
        if f.get("message")=="dump chain merged into the cache" and isinstance(f.get("bytes"),int):
            summary[tag,"output_mib"].append(f["bytes"]/2**20)
        if f.get("message")!="dump chain merged; later dumps build on it" or f.get("container")!=sid:continue
        end=datetime.fromisoformat(e["timestamp"].replace("Z","+00:00")).timestamp()*1000
        duration=f.get("elapsed_ms")
        if isinstance(duration,(int,float)):
            periods.append((end-duration,end))
            summary[tag,"merge_ms"].append(duration)
    completed=sorted(z for _,z in periods)
    verified={c["iteration"] for c in rows(rd/"checks.jsonl") if c["check"]=="resumed verifies" and c["ok"]}
    prior=None
    for r in rows(rd/"samples.jsonl"):
        if r["metric"]!="pause_ms" or not r.get("ok"):continue
        finish=r["ts_ns"]/1e6
        start=finish-r["value"]
        latest=bisect_right(completed,start)
        follows=prior is not None and latest>bisect_right(completed,prior)
        overlap=any(max(lo,start)<min(hi,finish) for lo,hi in periods)
        if not r.get("warmup") and r["iteration"] in verified:
            summary[tag,"first" if follows else "other"].append(r["value"])
            summary[tag,"overlap" if overlap else "outside"].append(r["value"])
            requests.append((tag,r["iteration"],sid,start,finish,r["value"],follows,overlap))
        prior=start

with (h/"merge-windows.csv").open("w") as out:
    w=csv.writer(out)
    w.writerow(("workload","iteration","sandbox","approx_start_epoch_ms","approx_end_epoch_ms","pause_ms","first_after_completion","overlaps_estimated_interval"))
    w.writerows(requests)
with (h/"merge-windows.md").open("w") as out:
    print("同一目标沙箱中，将两次 pause 开始时刻之间出现成功合并完成日志的后一次 pause 标记为合并后的第一次。"
          "另以合并日志时间减 elapsed_ms 估算后台任务区间，统计与该区间相交的 pause。两种分组可重叠。"
          "pause 边界由客户端采样时刻和 API 耗时估算。仅纳入恢复校验通过的正式轮。\n",file=out)
    print("| 版本 | 合并任务 ms | 合并输出 MiB | 完成后的首次 pause ms | 其余 pause ms | 与估算区间相交的 pause ms | 区间外的 pause ms |"
          "\n|---|---|---|---|---|---|---|",file=out)
    def show(v):
        if not v:return "—"
        a=sorted(v);idx=(len(a)-1)*.9;i=int(idx)
        p90=a[i]+(a[min(i+1,len(a)-1)]-a[i])*(idx-i)
        return f"{median(a):.1f} / {p90:.1f} / {a[-1]:.1f} ({len(a)})"
    for tag in counts:
        print("| "+tag+" | "+" | ".join(show(summary[tag,k]) for k in ("merge_ms","output_mib","first","other","overlap","outside"))+" |",file=out)
    print("\n各格为 p50 / p90 / 最大值（n）。输出字节来自该进程的 cache 完成日志；后台任务计时可包含排队。原始匹配在 `H/merge-windows.csv`。",file=out)
