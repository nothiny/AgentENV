"""Break down fresh E1 and E3 startup times, retaining matched successful observations."""
from collections import defaultdict
from pathlib import Path
import csv
import json
import sys

b=Path(sys.argv[1])
data=defaultdict(list)


def rows(p):
    if p.is_file():
        for line in p.open(errors="replace"):
            try:yield json.loads(line)
            except ValueError:continue


def add(tag,profile,n,field,value):
    if isinstance(value,(int,float)) and value>=0:
        data[tag,profile,n,field].append(value)


def stats(numbers):
    values=sorted(numbers)
    def quant(q):
        pos=(len(values)-1)*q
        i=int(pos)
        return values[i]+(values[min(i+1,len(values)-1)]-values[i])*(pos-i)
    return (len(values),quant(.5),quant(.9),values[-1])


for tag in ("E1","E1-no-userns","E3"):
    for path in sorted((b/"E"/tag).glob("*/*/samples.jsonl")):
        rd=path.parent
        profile=rd.parent.name
        samples=list(rows(path))
        if tag!="E3":
            for idx,current in enumerate(samples):
                if current["metric"]!="create_ready_ms" or not current["ok"] or current["warmup"] or not idx:continue
                prior=samples[idx-1]
                if prior["metric"]!="create_ms" or not prior["ok"] or prior["warmup"]:continue
                add(tag,profile,1,"create_api",prior["value"])
                add(tag,profile,1,"first_exec_and_client",current["value"]-prior["value"])
                for k,v in prior.get("phases",{}).items():add(tag,profile,1,k,v)
            continue
        checks=[r for r in rows(rd/"checks.jsonl") if r["check"]=="launch verifies"]
        http=[r for r in samples if r["metric"]=="launch_http_ms"]
        if len(http)!=len(checks):continue
        verified={}
        for c,r in zip(checks,http):
            if c["ok"] and r["ok"]:
                verified[c["sandbox"]]=r["n"]
                add(tag,profile,r["n"],"launch_http_ms",r["value"])
        for e in rows(rd/"server.log"):
            f=e.get("fields",{})
            sid=f.get("container","").removeprefix("aenv-")
            if f.get("message")!="container ready" or sid not in verified:continue
            for k in ("queued_ms","storage_ms","network_ms","slot_ms","netns_ms","veth_ms",
                      "dump_ms","spawn_ms","restore_ms","envd_ms","init_ms"):
                add(tag,profile,verified[sid],k,f.get(k))

with (b/"H/launch-phases.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("workload","profile","batch_n","metric_ms","n","p50","p90","max"))
    for key,values in sorted(data.items()):w.writerow((*key,*stats(values)))
with (b/"H/launch-phases.md").open("w") as f:
    def p50(tag,profile,n,field):
        values=data[tag,profile,n,field]
        return f"{stats(values)[1]:.1f} ({len(values)})" if values else "—"
    print("E1 将创建请求的 HTTP 时间与首次成功执行 true 的剩余时间分列。剩余时间包含少量客户端开销。"
          "E3 使用同一轮的子实例 ID 匹配成功工作集校验与服务端 ready 日志。各格为 p50 ms（n），服务端子阶段可能互相包含。\n",file=f)
    print("| E1 配置 | create HTTP | 首次 exec 及客户端开销 | storage | network | spawn |"
          "\n|---|---:|---:|---:|---:|---:|",file=f)
    for t,p in (("E1-no-userns","CT-runc"),("E1","CT-runc-u"),("E1","CT-share-u"),("E1","FC")):
        print("| "+p+" | "+" | ".join(p50(t,p,1,k) for k in ("create_api","first_exec_and_client","storage_ms","network_ms","spawn_ms"))+" |",file=f)
    print("\n| E3 配置 | N | 单实例 launch HTTP | queued | storage | network | restore |"
          "\n|---|---:|---:|---:|---:|---:|---:|",file=f)
    for p in ("CT-share-u","CT-runc-u","FC"):
        for n in (1,8,32):
            print(f"| {p} | {n} | "+" | ".join(p50("E3",p,n,k) for k in ("launch_http_ms","queued_ms","storage_ms","network_ms","restore_ms"))+" |",file=f)
    print("\nFC 的启动代码路径没有 container ready 字段。逐项 p90 和最大值在 `H/launch-phases.csv`。",file=f)
