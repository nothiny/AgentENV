"""Compare per-instance stages of the two N=32 runs against verified request IDs."""
from pathlib import Path
import json
import statistics
import sys
b=Path(sys.argv[1])
stages=("queued_ms","storage_ms","network_ms","slot_ms","netns_ms","veth_ms","dump_ms","spawn_ms","restore_ms","envd_ms","init_ms")
def lines(p):
    if p.is_file():
        with p.open(errors="replace") as f:
            for line in f:
                try: yield json.loads(line)
                except json.JSONDecodeError: continue

def desc(x):
    if not x: return "—"
    x=sorted(x)
    idx=(len(x)-1)*.9
    q=x[int(idx)]+(x[min(int(idx)+1,len(x)-1)]-x[int(idx)])*(idx-int(idx))
    return f"{statistics.median(x):.1f} / {q:.1f} / {max(x):.1f} ({len(x)})"

obs=[]
batches=[]
for limit in (8,32):
    d=b/f"E/E3-concurrency{limit}/CT-share-u/r1"
    ids={r["sandbox"] for r in lines(d/"checks.jsonl") if r["check"]=="launch verifies" and r["ok"]}
    starts=[e["fields"] for e in lines(d/"server.log") if e.get("fields",{}).get("message")=="container ready" and e["fields"].get("container","").removeprefix("aenv-") in ids]
    obs.append({k:[r[k] for r in starts if isinstance(r.get(k),(int,float)) and r[k]>=0] for k in stages})
    batches.append([r["value"] for r in lines(d/"samples.jsonl") if r["metric"]=="launch_all_ms" and r["n"]==32 and r["ok"]])
with (b/"H/ready32.md").open("w") as f:
    print("固定 CT-share-u、1 GiB、每批 32 个实例，各设置一批。分阶段数据只纳入该批成功校验且有同一实例 ready 记录的实例；列为 p50 / p90 / 最大值（n），单位 ms。最后一列是两个设置的 p50 之差。queue、网络子阶段及其他阶段存在包含关系。\n",file=f)
    print("| 指标 | 限制 8 | 限制 32 | 32 减 8 |\n|---|---:|---:|---:|",file=f)
    for name,x,y in [("整批启动并校验",*batches)]+[(s,obs[0][s],obs[1][s]) for s in stages]:
        delta=f"{statistics.median(y)-statistics.median(x):+.1f}" if x and y else "—"
        print(f"| {name} | {desc(x)} | {desc(y)} | {delta} |",file=f)
    print("\nserver 字段定义见 `src/sandbox/container/mod.rs:2564–2583`。容器内未找到 perf 可执行文件。原始数据见 `E/E3-concurrency{8,32}/CT-share-u/r1/` 和 `E/perf-availability.txt`。",file=f)
