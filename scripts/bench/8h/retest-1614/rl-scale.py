"""Aggregate complete E11 batches with identical task oracles across rotated group orders."""
import csv
import json
from pathlib import Path
from statistics import median
import sys

base=Path(sys.argv[1])
h=base/"H"
records=[]
names=("t_first_action_ms","t_all_started_ms","group_wall_s","steps_per_s","rollout_wall_s","step_ms","pss_mib")
for env in sorted((base/"X").glob("rl-scale-b*-*/*/r1/env.json")):
    rd=env.parent
    if not (rd/"exit-status").is_file() or (rd/"exit-status").read_text().strip()!="0":
        continue
    checks=[json.loads(l) for l in (rd/"checks.jsonl").open()]
    samples=[json.loads(l) for l in (rd/"samples.jsonl").open()]
    meta=json.loads(env.read_text())
    order=[int(x) for x in meta["args"]["levels"].split(",")]
    verified=sum(c["ok"] and "oracle" in c["check"] for c in checks)
    if any(not c["ok"] for c in checks) or verified!=sum(order):
        continue
    for i,g in enumerate(order,1):
        group=[r for r in samples if r.get("G")==g and r["ok"] and not r["warmup"]]
        if len([r for r in group if r["metric"]=="rollout_wall_s"])!=g:continue
        row=dict(raw=str(rd.relative_to(base)),profile=rd.parent.name,group=g,position=i,round_oracle_ok=verified)
        for name in names:
            values=[r["value"] for r in group if r["metric"]==name and isinstance(r["value"],(float,int)) and r["value"]>0]
            row[name]=median(values) if values else None
        records.append(row)
cols=("raw","profile","group","position","round_oracle_ok",*names)
with (h/"rl-scale.csv").open("w") as f:
    w=csv.DictWriter(f,fieldnames=cols)
    w.writeheader()
    w.writerows(records)
with (h/"rl-scale.md").open("w") as f:
    if records:
        print("### 相同镜像缓存下，RL rollout 从 8 路到 32 路\n",file=f)
        print("使用同一 sample-calc 任务和历史轨迹。每个独立服务目录先装入已核验且转换完成的私有 OCI 镜像缓存；准备一个任务快照，随后依次执行三个 G 值。"
              "六个区组轮换后端和 G 值的次序，覆盖 G 值全部六种排列。只计整轮 oracle 与各次 rollout 都有成功记录的服务。\n",file=f)
        print("| 后端 | G | 完整批数 | 首次动作 ms | 末次首次动作 ms | 整批 s | 步/s | 单实例回放 s | 单步 ms | 组末每实例 PSS MiB |\n"
              "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",file=f)
        for profile,g in sorted({(r["profile"],r["group"]) for r in records}):
            group=[r for r in records if (r["profile"],r["group"])==(profile,g)]
            cells=[profile,str(g),str(len(group))]
            for name in names:
                vals=[r[name] for r in group if r[name] is not None]
                cells.append(f"{median(vals):.2f}" if vals else "—")
            print("| "+" | ".join(cells)+" |",file=f)
        print("\n逐实例指标先在每个 G 批次内取中位数，表中各列再取各批中位数。镜像准备时间单列在各轮 samples.jsonl；组计时从同时提交各条轨迹开始。"
              "步/s 为实际执行的轨迹步骤数除以整批时间。每轮原始路径和次序见 `H/rl-scale.csv`。",file=f)
