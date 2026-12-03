"""Count merge work and measure verified E5 cycles at each flatten threshold."""
import csv
import json
from pathlib import Path
from statistics import median
import sys
from collections import defaultdict

b=Path(sys.argv[1])
h=b/"H"
records=[]
groups=defaultdict(list)

def read(path):
    with path.open() as f:
        for line in f:
            try:yield json.loads(line)
            except ValueError:continue

def distribution(vals):
    if not vals:return "—"
    a=sorted(vals)
    x=(len(a)-1)*.9
    q=a[int(x)]+(x-int(x))*(a[min(int(x)+1,len(a)-1)]-a[int(x)])
    return f"{median(a):.1f} / {q:.1f} / {a[-1]:.1f} ({len(a)})"

for env in sorted((b/"X").glob("long-depth-b*-d*/*/r1/env.json")):
    rd=env.parent
    if not (rd/"exit-status").is_file() or (rd/"exit-status").read_text().strip()!="0":continue
    depth=json.loads(env.read_text())["overrides"]["dump_flatten_depth"]
    checked={r["iteration"] for r in read(rd/"checks.jsonl") if r["check"]=="resumed verifies" and r["ok"]}
    data=defaultdict(list)
    for r in read(rd/"samples.jsonl"):
        if r.get("iteration") in checked and not r["warmup"] and r["ok"] and isinstance(r["value"],(float,int)):
            data[r["metric"]].append(r["value"])
    if len(data["pause_ms"])!=50 or len(data["resume_ms"])!=50 or len(checked)!=52:continue
    events=[r["fields"] for r in read(rd/"server.log") if "fields" in r]
    merged=[e["bytes"] for e in events if e.get("message")=="dump chain merged into the cache" and isinstance(e.get("bytes"),int)]
    row=dict(raw=str(rd.relative_to(b)),setting=depth,verified=len(checked),merges=len(merged),merged_output_mib=sum(merged)/2**20,
             full_dumps=sum(e.get("message")=="dump chain is long; dumping everything" for e in events),
             adopted=sum(e.get("message")=="later dumps build on the merged chain" for e in events),
             max_depth=max(data["chain_depth"],default=None),max_logical_store_mib=max(data["store_mib"],default=None))
    for key in ("pause_ms","pause_capture_ms","resume_ms","resume_ready_ms","share_overlaid_pages","share_read_pages","share_mapped_pages"):
        row["median_"+key]=median(data[key]) if data[key] else None
        groups[depth,key].extend(data[key])
    records.append(row)
cols=("raw","setting","verified","merges","merged_output_mib","full_dumps","adopted","max_depth","max_logical_store_mib",
      "median_pause_ms","median_pause_capture_ms","median_resume_ms","median_resume_ready_ms","median_share_overlaid_pages","median_share_read_pages","median_share_mapped_pages")
with (h/"long-depth.csv").open("w") as f:
    w=csv.DictWriter(f,fieldnames=cols);w.writeheader();w.writerows(records)
with (h/"long-depth.md").open("w") as f:
    if records:
        print("### 合并阈值与连续 50 次 pause、resume\n",file=f)
        print("固定 CT-share-u、当前 release 与新 CRIU、1 GiB，每次写入 10‰ 后立即 pause，再恢复并逐页校验。"
              "每组先做两次预热，再计 50 个正式周期，四个区组轮换 0、2、4、8 四种阈值。延迟为逐周期 p50 / p90 / 最大值（样本数）。"
              "合并、采纳、整份 dump 及写出量取整轮服务日志，含两次预热。\n",file=f)
        print("| 合并阈值 | 完整批数 | 实测最大链深 | pause ms | resume ms | 合并 / 采纳 / 整份 dump 总数 | 每批合并输出 GiB 中位数 | 每批存储峰值 MiB 中位数 |\n"
              "|---:|---:|---:|---|---|---|---:|---:|",file=f)
        for depth in sorted({r["setting"] for r in records}):
            selected=[r for r in records if r["setting"]==depth]
            count=" / ".join(str(sum(r[k] for r in selected)) for k in ("merges","adopted","full_dumps"))
            peak=[r["max_logical_store_mib"] for r in selected if r["max_logical_store_mib"] is not None]
            cells=[str(depth),str(len(selected)),str(max((r["max_depth"] for r in selected if r["max_depth"] is not None),default="—")),
                   distribution(groups[depth,"pause_ms"]),distribution(groups[depth,"resume_ms"]),count,
                   f"{median(r['merged_output_mib'] for r in selected)/1024:.2f}",f"{median(peak):.1f}" if peak else "—"]
            print("| "+" | ".join(cells)+" |",file=f)
        print("\n合并输出字节取 dump cache 成功记录，存储峰值取 pause 后工件与 cache 的表观字节。"
              "各阈值的 capture、ready、映射与覆盖页数及每轮计数见 `H/long-depth.csv`。",file=f)
