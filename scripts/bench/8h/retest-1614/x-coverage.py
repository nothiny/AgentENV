"""Reconcile planned appendix configurations with actual exit files and explicit skips."""
import csv
from pathlib import Path
import sys

base=Path(sys.argv[1])
x=base/"X"
h=base/"H"
profiles=("FC","CT-runc-u","CT-share-u")
plan={}

def add(group,tag,mode="CT-share-u"):
    if tag in plan:raise ValueError(tag)
    plan[tag]=(group, x/tag/mode/"r1/exit-status" if mode else x/tag/"exit-status")

for b in range(1,5):
    for limit in (4,8,16,32):add("恢复上限",f"restore-b{b}-limit{limit}")
    for limit in (8,32):add("重复启动",f"wave-b{b}-limit{limit}")
    for gap in (0,750):add("pause 等待",f"gap-b{b}-ms{gap}")
    for mb in (256,4096):add("pre-dump",f"predump-b{b}-mb{mb}","CT-runc-u")
    for depth in (0,4):add("跨节点 lazy",f"lazy-b{b}-d{depth}",None)
    add("跨节点 lazy",f"small-lazy-b{b}-d4",None)
    for layout in ("self-contained","chain"):
        for comp in ("none","zstd"):add("快照布局与压缩",f"archive-b{b}-{layout}-{comp}")
    for ratio in (0,10,100,250):
        for build in ("new","old"):add("父实例写入",f"parent-b{b}-w{ratio}-{build}")
    for depth in (0,4):
        for ratio in (0,1000):add("第四次归档",f"rollover-b{b}-d{depth}-w{ratio}")
    for mode in ("plain","gdb"):add("lazy 调试观测",f"debug-lazy-b{b}-{mode}-d4",None)
    for depth in (0,2,4,8):add("50 周期合并阈值",f"long-depth-b{b}-d{depth}")
for b in range(1,7):
    for build in ("current","previous","oldcriu","sequence"):add("PSS 版本与顺序",f"pss-b{b}-{build}")
    for mark in (2,16,32):
        for limit in (8,32):add("网络槽水位",f"pool-b{b}-w{mark}-l{limit}")
    for mode in profiles:add("RL rollout 并发",f"rl-scale-b{b}-{mode}",mode)
for b in range(1,4):
    add("FC fork PSS",f"fc-fork-memory-b{b}","FC")
    for w in (0,10,100,1000):
        for mode in profiles:add("写入与密度",f"density-b{b}-w{w}-{mode}",mode)
for tag in ("first","cold","ready-cache","b2-first","b2-cold","b2-ready-cache"):add("E12 镜像缓存",f"e12-{tag}")
skipped={}
if (x/"skipped.tsv").exists():
    for line in (x/"skipped.tsv").read_text().splitlines():
        _,tag,reason=line.split("\t",2)
        skipped[tag]=reason
results=[]
for tag,(group,status) in plan.items():
    code=status.read_text().strip() if status.is_file() else None
    state="已退出" if code is not None else "已跳过" if tag in skipped else "无退出记录"
    results.append((group,tag,state,code,skipped.get(tag,""),str(status.relative_to(base))))
with (h/"appendix-coverage.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("group","run","status","exit","skip_reason","raw_status"))
    w.writerows(results)
with (h/"appendix-coverage.md").open("w") as f:
    print("| 附加实验 | 排定 | 有退出码 | 退出 0 | 非零 | 跳过 | 缺退出记录 |\n|---|---:|---:|---:|---:|---:|---:|",file=f)
    for group in dict.fromkeys(r[0] for r in results):
        part=[r for r in results if r[0]==group]
        closed=[r for r in part if r[2]=="已退出"]
        good=sum(r[3]=="0" for r in closed)
        print(f"| {group} | {len(part)} | {len(closed)} | {good} | {len(closed)-good} | {sum(r[2]=='已跳过' for r in part)} | {sum(r[2]=='无退出记录' for r in part)} |",file=f)
    print("\n逐配置核对见 [附加实验覆盖表](data/appendix-coverage.csv)。",file=f)
if "--final" in sys.argv:
    missing=[r[1] for r in results if r[2]=="无退出记录"]
    if missing:raise SystemExit("missing round or skip: "+", ".join(missing))
    print("planned",len(results),"completed",sum(r[2]=="已退出" for r in results),"skipped",sum(r[2]=="已跳过" for r in results))
