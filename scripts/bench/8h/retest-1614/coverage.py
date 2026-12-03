"""Count per-round PSS observations and show the independent retained snapshot series."""
from pathlib import Path
from collections import defaultdict
import csv
import json
import statistics
import sys

b=Path(sys.argv[1])
h=b/"H"
def read(p):
    if p.is_file():
        with p.open(errors="replace") as f:
            for l in f:
                try:yield json.loads(l)
                except ValueError:continue

out=[]
for test,levels in [("E3",(1,8,32)),("E4",(1,4,16))]:
    for rd in sorted((b/"E"/test).glob("*/r*")):
        if not rd.is_dir() or not (rd/"env.json").is_file():continue
        samples=list(read(rd/"samples.jsonl"))
        checks=list(read(rd/"checks.jsonl"))
        for n in levels:
            pss=[r for r in samples if r["metric"]=="pss_mib" and r.get("n")==n and r["ok"]]
            seen=any(r.get("n")==n and r["metric"] in ("launch_all_ms","launch_http_ms","fork_ms") for r in samples)
            batch=None
            if test=="E4":
                batch=next((r["ok"] for r in checks if r["check"]=="fork children verify" and r.get("n")==n),None)
            else:
                batch=next((r["ok"] for r in samples if r["metric"]=="launch_all_ms" and r.get("n")==n),None)
            out.append((test,rd.parent.name,rd.name,n,int(seen),batch,len(pss),sum(r["value"]==0 for r in pss)))
with (h/"memory-coverage.csv").open("w") as f:
    w=csv.writer(f);w.writerow(("test","profile","round","expected_per_batch","batch_attempted","all_verified","pss_rows","zero_pss_rows"));w.writerows(out)
with (h/"store-series.md").open("w") as f:
    print("独立的保留快照试验固定 1 GiB、CT-share-u，连续写 1000‰，每次保留新快照并启动校验。表中累计 MiB 相对第一个基准快照，增量为相邻累计值之差。前三列的空间增长以 du -sb 统计表观字节，已分配空间使用 du -s -B1。\n",file=f)
    print("| 追加快照 | 累计 MiB | 本次增量 MiB | 已分配空间累计增长 MiB | 恢复后的工作集 |\n|---:|---:|---:|---:|---|",file=f)
    rd=b/"E/C10-store/CT-share-u/r1"
    checks=list(read(rd/"checks.jsonl"))
    prior=0.0
    for row in read(rd/"samples.jsonl"):
        if row["metric"]!="retained_store_growth_mib" or not row["ok"]:continue
        i=row["iteration"]
        state=next((c["ok"] for c in checks if c["check"]=="retained snapshot verifies" and c.get("iteration")==i),None)
        before,after=(row.get(k) for k in ("baseline_allocated","current_allocated"))
        used=f"{(after-before)/2**20:.1f}" if before is not None and after is not None else "—"
        print(f"| {i+1} | {row['value']:.1f} | {row['value']-prior:.1f} | {used} | "+{True:"通过",False:"失败",None:"未记录"}[state]+" |",file=f)
        prior=row["value"]
    print("\n原始 E6 的两次写后快照与这一连续保留试验的仓库起点不同。就原始历史记录相同写比例读数，逐轮的 rep、样本量、负载和统计见 `H/historical.csv`。",file=f)
    previous=defaultdict(list)
    with (h/"historical.csv").open() as stream:
        for row in csv.DictReader(stream):
            if row["profile"]!="CT-share-u" or row["experiment"]!="E6":continue
            params=json.loads(row["filter"])
            if params.get("kind")=="snapshot" and params.get("permille")==1000:
                group=row["run"].split("/E6/")[0]
                previous[group,params["rep"]].append(float(row["p50"]))
    print("\n| 历史记录 | 写入 1000‰ 后 rep=0，MiB | rep=1，MiB |\n|---|---:|---:|",file=f)
    def historic(label,rep):
        vals=previous[label,rep]
        return f"{statistics.median(vals):.1f}（{len(vals)} 轮）" if vals else "—"
    for label in sorted({label for label,_ in previous}):
        print(f"| {label} | {historic(label,0)} | {historic(label,1)} |",file=f)
    print("\n各数为历史逐轮中位数的中位数。上述历史 env.json 记录 CRIU 二进制哈希，commit 字段为空；此表按原数据目录命名。",file=f)
