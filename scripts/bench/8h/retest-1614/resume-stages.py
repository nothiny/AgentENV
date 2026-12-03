"""Join each measured E5 resume with the service-ready log for the paused sandbox."""
from collections import Counter, defaultdict
import csv
from datetime import datetime
import json
from pathlib import Path
import sys

base=Path(sys.argv[1])
out=base/"H"
fields=("queued_ms","storage_ms","network_ms","dump_ms","spawn_ms","restore_ms","envd_ms","init_ms")
records=[]
for tag in ("E5-current","E5-before","E5-old-criu"):
    rd=base/"E"/tag/"CT-share-u/r1"
    if not (rd/"exit-status").is_file():
        continue
    def read(name):
        file=rd/name
        return [json.loads(l) for l in file.open()] if file.is_file() else []
    events=read("server.log")
    ids=Counter(e["fields"]["container"] for e in events if e.get("fields",{}).get("message")=="container paused")
    if not ids:
        continue
    sandbox=ids.most_common(1)[0][0]
    ready=[]
    resume_log=[]
    launched=[]
    for e in events:
        f=e.get("fields",{})
        timestamp=datetime.fromisoformat(e["timestamp"].replace("Z","+00:00")).timestamp()
        identified=any(span.get("sandbox_id")==sandbox.removeprefix("aenv-") and span.get("name")=="resume_sandbox"
                       for span in [e.get("span",{}),*e.get("spans",[])])
        if identified and f.get("message")=="resuming sandbox":
            resume_log.append(timestamp)
        if identified and f.get("message")=="sandbox launch completed":
            launched.append(timestamp)
        if f.get("message")=="container ready" and f.get("container")==sandbox and f.get("restored"):
            ready.append((timestamp,f))
    samples=defaultdict(dict)
    for r in read("samples.jsonl"):
        if r["ok"] and not r["warmup"] and "iteration" in r:
            samples[r["iteration"]][r["metric"]]=r
    checked={c["iteration"] for c in read("checks.jsonl") if c["check"]=="resumed verifies" and c["ok"]}
    for i,cycle in sorted(samples.items()):
        if i not in checked or "pause_ms" not in cycle or "resume_ms" not in cycle:
            continue
        lo=cycle["pause_ms"]["ts_ns"]/1e9
        hi=cycle["resume_ms"]["ts_ns"]/1e9
        matches=[(timestamp,f) for timestamp,f in ready if lo<=timestamp<=hi]
        start=[t for t in resume_log if lo<=t<=hi]
        end=[t for t in launched if lo<=t<=hi]
        stamp,source=matches[0] if len(matches)==1 else (None,{})
        leading=(stamp-start[0])*1000 if stamp and len(start)==1 else None
        trailing=(end[0]-stamp)*1000 if stamp and len(end)==1 else None
        outside=cycle["resume_ms"]["value"]-(end[0]-start[0])*1000 if len(start)==len(end)==1 else None
        records.append(dict(workload=tag,iteration=i,depth=cycle.get("chain_depth",{}).get("value"),
                            resume_ms=cycle["resume_ms"]["value"],matched_ready=len(matches),
                            source=sandbox,service_start_to_ready_ms=leading,ready_to_launch_completed_ms=trailing,api_outside_logged_interval_ms=outside,**{k:source.get(k) for k in fields}))
with (out/"e5-resume-stages.csv").open("w") as f:
    w=csv.DictWriter(f,fieldnames=["workload","iteration","depth","resume_ms","matched_ready","source","service_start_to_ready_ms","ready_to_launch_completed_ms","api_outside_logged_interval_ms",*fields])
    w.writeheader()
    w.writerows(records)
with (out/"e5-resume-stages.md").open("w") as f:
    print("每批取通过恢复校验的正式轮，把 pause 与随后 resume 的客户端记录时间作为窗口，在同一实例的服务日志中匹配 ready 事件。下表列出每个版本 API 耗时最长的两轮，完整样本和匹配数见 `H/e5-resume-stages.csv`。单位 ms。\n",file=f)
    print("| 版本 | iteration | 深度 | resume API | storage | dump | spawn | restore | envd | resume 日志至 ready | ready 至 launch completed | API 其余耗时 |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",file=f)
    for tag in ("E5-current","E5-before","E5-old-criu"):
        slow=sorted((r for r in records if r["workload"]==tag),key=lambda r:-r["resume_ms"])
        for r in slow[:2]:
            parts=[tag,str(r["iteration"]),str(r["depth"]),f"{r['resume_ms']:.1f}"]
            parts.extend("—" if r[k] is None else str(r[k]) for k in ("storage_ms","dump_ms","spawn_ms","restore_ms","envd_ms"))
            for k in ("service_start_to_ready_ms","ready_to_launch_completed_ms","api_outside_logged_interval_ms"):
                parts.append("—" if r[k] is None else f"{r[k]:.1f}")
            print("| "+" | ".join(parts)+" |",file=f)
    print("\n末三列使用同一 resume_sandbox span 的起始日志、同实例的 container ready、子 span 的 sandbox launch completed。"
          "其余耗时是 API 时长减去首尾两条服务端日志的间隔，涵盖二者之外的工作，没有更细的埋点。",file=f)
