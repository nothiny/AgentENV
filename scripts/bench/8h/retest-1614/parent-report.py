"""Measure memory after restore from a parent with known page changes."""
import csv
import json
from pathlib import Path
from statistics import median
import sys

base=Path(sys.argv[1])
h=base/"H"
records=[]
def rows(path):
    with path.open() as stream:
        return [json.loads(line) for line in stream if line.strip()]

for snapshot in sorted((base/"X").glob("parent-b*-w*-*/*/r1/parent-source.json")):
    rd=snapshot.parent
    if not (rd/"exit-status").exists() or (rd/"exit-status").read_text().strip()!="0":
        continue
    meta=json.loads(snapshot.read_text())
    children=rows(rd/"parent-pages.jsonl")
    checked={r["sandbox"] for r in rows(rd/"checks.jsonl") if r["check"]=="launch verifies" and r["ok"]}
    if len(checked)!=32 or checked!={r["sandbox"] for r in children if r["matched"]}:
        continue
    valid=[r for r in children if r["pids"] and not r["unreadable"] and r["total_kib"].get("Pss",0)>0]
    events={e["message"]:e for e in meta["events"]}
    pack=events.get("container snapshot dump chain layered",{})
    capt=events.get("container captured for a snapshot",{})
    batch=[r["value"] for r in rows(rd/"samples.jsonl") if r["metric"]=="launch_all_ms" and r["ok"]]
    tag=rd.parents[1].name
    row=dict(run=tag,build=tag.split("-")[-1],ratio=meta["permille"],pages=meta["changed_pages"],
             verified=len(checked),measured=len(valid),snapshot_ms=meta["snapshot_ms"],shared_parent=capt.get("shared_parent"),
             pack_ms=pack.get("pack_ms"),levels=pack.get("levels"),packed_bytes=pack.get("packed_bytes"),
             batch_ms=batch[0] if len(batch)==1 else None)
    for field,category,key in (("pss_mib","total_kib","Pss"),("anon_mib","total_kib","Anonymous"),("image_rss_mib","image_kib","Rss"),
                               ("image_pss_mib","image_kib","Pss"),("image_anon_mib","image_kib","Anonymous"),("image_private_dirty_mib","image_kib","Private_Dirty")):
        row[field]=median(r[category].get(key,0)/1024 for r in valid) if valid else None
    for key in ("mapped","overlaid","share_read"):
        vals=[r["criu_page_counts"][key] for r in valid if key in r.get("criu_page_counts",{})]
        row["nr_"+key]=median(vals) if vals else None
        row["n_"+key]=len(vals)
    row["image_files"]=len({tuple(i) for r in valid for i in r["files"]})
    row["raw"]=str(rd.relative_to(base))
    records.append(row)
cols=("run","build","ratio","pages","verified","measured","snapshot_ms","shared_parent","pack_ms","levels","packed_bytes","batch_ms","pss_mib","anon_mib","image_rss_mib","image_pss_mib","image_anon_mib","image_private_dirty_mib","image_files","nr_mapped","n_mapped","nr_overlaid","n_overlaid","nr_share_read","n_share_read","raw")
with (h/"parent-pages.csv").open("w") as f:
    w=csv.DictWriter(f,fieldnames=cols)
    w.writeheader()
    w.writerows(records)
with (h/"parent-pages.md").open("w") as f:
    if records:
        print("### 捕获前写入的页与 32 个恢复实例的 PSS\n",file=f)
        print("每轮创建一个 1 GiB 工作集并生成 S1。从 S1 启动单独的父实例，固定同一 seed，改写 0、10、100 或 250‰ 的页，记录逐页校验与指纹后再捕获 S2。"
              "32 个子实例从 S2 同时启动，逐页校验后再与客户端保存的父实例指纹逐一核对。此时源实例、父实例和 32 个子实例同时存活。固定当前 server、chain 发布布局和恢复上限 8，仅切换 CRIU。"
              "每个独立服务只制作一份 S2，每个组合跑四个区组。\n",file=f)
        print("| CRIU | 写入 ‰ | 有效批数 | 写入 MiB | S2 发布 ms | 整批至校验 ms | 子实例 PSS MiB | 子实例 anon MiB | 镜像内 anon MiB | 镜像 RSS MiB | 恢复覆盖页数 | 已通过指纹 / 取得内存 |\n"
              "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|",file=f)
        for build,ratio in sorted({(r["build"],r["ratio"]) for r in records}):
            group=[r for r in records if r["build"]==build and r["ratio"]==ratio]
            def fmt(k,scale=1):
                values=[r[k]/scale for r in group if r[k] is not None]
                return f"{median(values):.2f}" if values else "—"
            cells=[build,str(ratio),str(len(group)),fmt("pages",256),*[fmt(k) for k in ("snapshot_ms","batch_ms","pss_mib","anon_mib","image_anon_mib","image_rss_mib","nr_overlaid")],
                   f"{sum(r['verified'] for r in group)} / {sum(r['measured'] for r in group)}"]
            print("| "+" | ".join(cells)+" |",file=f)
        print("\n写入量按工作集应答的页数乘 4 KiB。每格为独立批次中位数，内存先对该批有效子实例取中位数。"
              "new 使用补丁 0001–0005，old 使用 pre0003。该实验在恢复前改变父实例页内容，原 E3 的主矩阵未执行这次指定写入。逐轮采样见 `H/parent-pages.csv`。",file=f)
