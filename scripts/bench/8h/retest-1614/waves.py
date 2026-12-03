"""Compare the first and second verified E3 wave within the same fresh service round."""
from collections import defaultdict
import csv
import json
from pathlib import Path
from statistics import median
import sys

root=Path(sys.argv[1])
out=root/"H"
fields=("warm_slots","queued_ms","slot_ms","network_ms","spawn_ms","restore_ms")
result=[]
def read(p):
    if p.is_file():
        for line in p.open(errors="replace"):
            try:yield json.loads(line)
            except ValueError:continue
for rd in sorted((root/"X").glob("wave-b*-limit*/*/r1")):
    tag=rd.parents[1].name
    _,block,limit=tag.split("-")
    good={r["sandbox"] for r in read(rd/"checks.jsonl") if r["check"]=="launch verifies" and r["ok"]}
    totals=[r for r in read(rd/"samples.jsonl") if r["metric"]=="launch_all_ms"]
    events={e["fields"]["container"].removeprefix("aenv-"):e["fields"] for e in read(rd/"server.log")
            if e.get("fields",{}).get("message")=="container ready" and e["fields"].get("container")}
    for w in read(rd/"waves.jsonl"):
        members=set(w["ids"])
        if len(members)!=32 or not members.issubset(good) or not members.issubset(events):continue
        batch=[r["value"] for r in totals if r["ok"] and w["start_ns"]<=r["ts_ns"]<=w["end_ns"]]
        if len(batch)!=1:continue
        values={k:[events[sid][k] for sid in members if isinstance(events[sid].get(k),(float,int)) and events[sid][k]>=0] for k in fields}
        result.append(dict(block=block,limit=int(limit.removeprefix("limit")),wave=w["wave"],n=len(members),
                           batch_ms=batch[0],**{k:median(v) if v else None for k,v in values.items()},
                           warm_min=min(values["warm_slots"],default=None),warm_max=max(values["warm_slots"],default=None),
                           raw=str(rd.relative_to(root))))

with (out/"warm-waves.csv").open("w") as f:
    w=csv.DictWriter(f,fieldnames=("block","limit","wave","n","batch_ms",*fields,"warm_min","warm_max","raw"))
    w.writeheader();w.writerows(result)
with (out/"warm-waves.md").open("w") as f:
    if result:
        print("### 同一服务和快照连续两批启动 32 个实例\n",file=f)
        print("固定 1 GiB、CT-share-u，使用同一个服务和同一源快照，连续执行两批 N=32。第一批通过逐页校验、采完内存并删除后才开始第二批。每格是各独立批次中位数的中位数，时间单位 ms。warm_slots 是每个实例进入 attach_network 时记录的池内槽数。\n",file=f)
        print("| 恢复上限 | 批次 | 完整批数 | 整批至验证 | warm_slots | queued | slot | network | spawn | restore |\n|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",file=f)
        for limit in (8,32):
            for wave in (1,2):
                selected=[r for r in result if r["limit"]==limit and r["wave"]==wave]
                if not selected:continue
                medians=[]
                for key in ("batch_ms",*fields):
                    a=[r[key] for r in selected if r[key] is not None]
                    medians.append(f"{median(a):.1f}" if a else "—")
                print("| "+" | ".join([str(limit),str(wave),str(len(selected)),*medians])+" |",file=f)
        print("\n每个区组重新启动服务，并交换上限 8 和 32 的执行顺序。第二批也继承第一批留下的镜像页缓存、设备池等状态。完整配对和每轮的 warm_slots 范围见 `H/warm-waves.csv`。",file=f)
