"""Aggregate the 2-by-2 retained-snapshot layout and compression experiment."""
from collections import defaultdict
import csv
import json
from pathlib import Path
from statistics import median
import sys

base=Path(sys.argv[1])
out=base/"H"
records=[]
for rd in sorted((base/"X").glob("archive-b*-*/*/r1")):
    file=rd/"retained-archives.jsonl"
    if not file.exists():continue
    args=json.loads((rd/"env.json").read_text())["overrides"]
    for line in file.open():
        try:r=json.loads(line)
        except ValueError:continue
        records.append(dict(raw=str(rd.relative_to(base)),layout=args["snapshot_dump_layout"],compression_setting=args["dump_compression"],**r))
cols=("raw","layout","compression_setting","permille","pages","ok","snapshot_ms","launch_verify_ms","apparent_delta","allocated_delta","pack_log_count",
      "pack_ms","archive_bytes","levels","levels_packed","packed_bytes","chain_bytes","compression")
with (out/"retained-archives.csv").open("w") as f:
    w=csv.DictWriter(f,cols);w.writeheader();w.writerows(records)
with (out/"retained-archives.md").open("w") as f:
    if records:
        print("### 快照布局、压缩与连续保留的快照\n",file=f)
        print("使用当前 release、CT-share-u，以及同一算法生成的 512 MiB 工作集。从 S0 启动一个实例，依次写入 0、10、100、1000‰，每次保留新快照，直至本轮结束。每个快照在同一节点启动后逐页校验，并与捕获前由客户端保存的指纹比对。比较 self-contained / chain 与 none / zstd 的四种组合，四个区组轮换组合顺序。每格是验证通过轮的中位数。\n",file=f)
        print("| 布局 | 压缩 | 写入 ‰ | n | 实际写页 | 发布 ms | 打包 ms | 仓库表观增长 MiB | 已分配增长 MiB | 启动至校验 ms |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|",file=f)
        groups=defaultdict(list)
        for r in records:
            if r["ok"]:groups[r["layout"],r["compression_setting"],r["permille"]].append(r)
        for (layout,comp,ratio),rows in sorted(groups.items()):
            cells=[layout,comp,str(ratio),str(len(rows))]
            for key,div in (("pages",1),("snapshot_ms",1),("pack_ms",1),("apparent_delta",2**20),("allocated_delta",2**20),("launch_verify_ms",1)):
                vals=[r[key]/div for r in rows if isinstance(r.get(key),(float,int))]
                cells.append(f"{median(vals):.1f}" if vals else "—")
            print("| "+" | ".join(cells)+" |",file=f)
        print("\n存储量为该次发布前后 snapshot-store 的差。同一个区组内工作集和写页种子固定。"
              "原始样本、归档长度、chain 层数、实际打包层数及字节数见 `H/retained-archives.csv`。",file=f)
