"""Compare the fourth retained archive with the same content history across merge settings."""
from pathlib import Path
import csv
import json
from statistics import median
import sys

b=Path(sys.argv[1])
h=b/"H"
records=[]
for source in sorted((b/"X").glob("rollover-b*-d*-w*/*/r1/retained-archives.jsonl")):
    rd=source.parent
    if not (rd/"exit-status").exists() or (rd/"exit-status").read_text().strip()!="0":
        continue
    raw=[json.loads(l) for l in source.open()]
    if len(raw)!=4 or any(not r["ok"] for r in raw):
        continue
    last=raw[-1]
    opts=json.loads((rd/"env.json").read_text())["overrides"]
    writer=last["writer"]
    events=[]
    for line in (rd/"server.log").open():
        try:r=json.loads(line);event=r["fields"]
        except (KeyError,ValueError):continue
        if event.get("container")=="aenv-"+writer:
            events.append((r["timestamp"],event))
    packed=[t for t,e in events if e.get("message")=="container snapshot dump chain layered"]
    adopted=None
    if len(packed)==4:
        adopted=sum(packed[2]<stamp<=packed[3] and e.get("message")=="later dumps build on the merged chain" for stamp,e in events)
    records.append(dict(raw=str(rd.relative_to(b)),depth=opts["dump_flatten_depth"],permille=last["permille"],pages=last["pages"],
                        validated=len(raw),adoptions=adopted,levels=last["levels"],levels_packed=last["levels_packed"],
                        packed_bytes=last["packed_bytes"],allocated_mib=last["allocated_delta"]/2**20,snapshot_ms=last["snapshot_ms"],
                        pack_ms=last["pack_ms"],launch_verify_ms=last["launch_verify_ms"]))
cols=("raw","depth","permille","pages","validated","adoptions","levels","levels_packed","packed_bytes","allocated_mib","snapshot_ms","pack_ms","launch_verify_ms")
with (h/"archive-rollover.csv").open("w") as f:
    w=csv.DictWriter(f,fieldnames=cols)
    w.writeheader()
    w.writerows(records)
with (h/"archive-rollover.md").open("w") as f:
    if records:
        print("### 固定前三次写入后，第四份快照的发布成本\n",file=f)
        print("独立服务使用 512 MiB、CT-share-u、chain 发布和无压缩，连续保留四份快照。前三次一律写入 0、10、100‰，"
              "第四次固定在同一位置写 0 或 1000‰，后台合并深度分别设为 0 或 4。每份快照均从同一节点启动，逐页核对并比对捕获前指纹。"
              "每个区组交替执行四个组合，下表仅统计每轮的第四次发布。\n",file=f)
        print("| 合并深度 | 第四次写入 ‰ | 完整轮 | 第三、四次发布之间记录采纳的轮数 | 层数 / 实际打包层数 | 新增已分配 MiB | 打包 ms | 发布 ms | 启动至校验 ms |\n"
              "|---:|---:|---:|---:|---|---:|---:|---:|---:|",file=f)
        for depth,ratio in sorted({(r["depth"],r["permille"]) for r in records}):
            group=[r for r in records if (r["depth"],r["permille"])==(depth,ratio)]
            def fmt(k):
                vals=[r[k] for r in group if r[k] is not None]
                return f"{median(vals):.1f}" if vals else "—"
            seen=[r["adoptions"] for r in group if r["adoptions"] is not None]
            cells=[str(depth),str(ratio),str(len(group)),f"{sum(q>0 for q in seen)} / {len(seen)}",fmt("levels")+" / "+fmt("levels_packed"),
                   *[fmt(k) for k in ("allocated_mib","pack_ms","snapshot_ms","launch_verify_ms")]]
            print("| "+" | ".join(cells)+" |",file=f)
        print("\n各组时间和空间均为独立轮次中位数，是否采纳按同一写入实例的服务端日志时间判断。原始层字节和采纳数在 `H/archive-rollover.csv`。",file=f)
