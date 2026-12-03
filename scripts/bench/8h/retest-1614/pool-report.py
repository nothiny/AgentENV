"""Summarize the network pool setting separately for startup and burst costs."""
import csv
import json
from pathlib import Path
from statistics import median
import sys

base = Path(sys.argv[1])
h = base / "H"
stages = ("warm_slots", "queued_ms", "slot_ms", "network_ms", "spawn_ms", "restore_ms")
records = []

def read(rd, name):
    with (rd/name).open() as f:
        for line in f:
            try:
                yield json.loads(line)
            except ValueError:
                continue

for path in sorted((base/"X").glob("pool-b*-w*-l*/*/r1/network-watermark.json")):
    rd = path.parent
    if not (rd/"exit-status").exists() or (rd/"exit-status").read_text().strip() != "0":
        continue
    meta = json.loads((rd/"env.json").read_text())
    obs = json.loads(path.read_text())
    ids = set(obs["ids"])
    checked = {r["sandbox"] for r in read(rd,"checks.jsonl") if r["check"]=="launch verifies" and r["ok"]}
    batches = [r["value"] for r in read(rd,"samples.jsonl") if r["metric"]=="launch_all_ms" and r["ok"]]
    events = {r["fields"]["container"].removeprefix("aenv-"):r["fields"] for r in read(rd,"server.log")
              if r.get("fields",{}).get("message")=="container ready" and r["fields"].get("container")}
    if len(ids) != 32 or ids != checked or len(batches) != 1 or not ids.issubset(events):
        continue
    row = dict(run=rd.parents[1].name, low=obs["low_watermark"], limit=meta["overrides"]["restore_concurrency"],
               n=len(ids), ready_ms=(obs["ready_ns"]-obs["start_ns"])/1e6,
               prep_ms=(obs["batch_start_ns"]-obs["ready_ns"])/1e6, burst_ms=batches[0],
               from_start_ms=(obs["batch_start_ns"]-obs["start_ns"])/1e6+batches[0])
    for key in stages:
        values = [events[sid].get(key) for sid in ids]
        row[key] = median(values) if all(isinstance(v,(int,float)) and v>=0 for v in values) else None
    row["zero_warm"] = sum(events[s].get("warm_slots")==0 for s in ids)
    row["raw"] = str(rd.relative_to(base))
    records.append(row)

fields=("run","low","limit","n","ready_ms","prep_ms","burst_ms","from_start_ms",*stages,"zero_warm","raw")
with (h/"network-watermarks.csv").open("w") as f:
    writer = csv.DictWriter(f,fieldnames=fields)
    writer.writeheader()
    writer.writerows(records)
with (h/"network-watermarks.md").open("w") as f:
    if records:
        print("### 网络槽预留量与恢复并发上限\n", file=f)
        print("固定当前 release、CT-share-u、1 GiB 工作集、N=32，两个恢复上限分别搭配 2、16、32 的 pool.low_watermark。"
              "六个区组轮换六种组合的执行位置。上限水位固定为 64，服务只启用容器后端，每组的 block pool、Firecracker 进程池都关闭。"
              "每组在新的服务中计时，启动至可用以原框架 health 轮询和凭据就绪为界，之后计入准备源工作集、快照以及整批启动至逐页校验。\n",file=f)
        print("| 低水位 | 恢复上限 | 有效批数 | 服务启动 ms | 准备工作集和快照 ms | 整批至校验 ms | 服务启动至整批校验 ms | 每实例 warm_slots | 空池观测 / 实例 | slot ms | spawn ms | restore ms |\n"
              "|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|", file=f)
        for low,limit in sorted({(r["low"],r["limit"]) for r in records}):
            group = [r for r in records if (r["low"],r["limit"])==(low,limit)]
            def fmt(key):
                vals = [r[key] for r in group if r[key] is not None]
                return f"{median(vals):.1f}" if vals else "—"
            cells=[str(low),str(limit),str(len(group)),*[fmt(k) for k in ("ready_ms","prep_ms","burst_ms","from_start_ms","warm_slots")],
                   f"{sum(r['zero_warm'] for r in group)}/{len(group)*32}",*[fmt(k) for k in ("slot_ms","spawn_ms","restore_ms")]]
            print("| "+" | ".join(cells)+" |",file=f)
        print("\n各时间取独立批次的中位数；服务端阶段先在批次内取实例中位数。warm_slots 是进入 attach_network 时的采样，"
              "空池观测按该字段等于零计数。服务启动时间含原框架最长约 250 ms 的健康轮询间隔。每轮私有 server.toml、"
              "原始单调时钟、排队及网络阶段见 `X/pool-*/CT-share-u/r1/` 和 `H/network-watermarks.csv`。",file=f)
