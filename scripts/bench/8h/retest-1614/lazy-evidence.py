"""Correlate the merge's actual source cache path with the debugger and the file inventory."""
import csv
from datetime import datetime
from pathlib import Path, PurePosixPath
import re
import sys

base=Path(sys.argv[1])
out=base/"H"
summary=[]
detail=[]
ansi=re.compile(r"\x1b\[[0-9;]*m")
for label,rd in [("B userns",base/"B/userns/multinode-chain-runc/r1")]+[(x,base/"F"/x) for x in ("lazy","lazy-small","lazy-old")]:
    log=rd/"multinode-chain-server.log"
    if not log.is_file():continue
    warn={}
    for line in log.open(errors="replace"):
        line=ansi.sub("",line)
        m=re.search(r"^(\S+) .*failed to merge the dump chain.*?error=merge the dump chain (\S+?):",line)
        if m:
            warn.setdefault((m[1],m[2]),line.strip())
    traces=[]
    for path in sorted(rd.glob("lazy-values-*.log")):
        for line in path.open(errors="replace"):
            m=re.search(r"lazy_value epoch_ns=(\d+) pid=(\d+) thread=\d+ path=(\S+) caller=(.+?) returned=([01])$",line)
            if m:traces.append((int(m[1]),int(m[2]),m[3],m[4],int(m[5])))
    sections=[]
    inventory=rd/"lazy-file-inventory.txt"
    if inventory.is_file():
        for line in inventory.open(errors="replace"):
            line=line.rstrip()
            m=re.match(r"=== (\S+) node=(\w+) pid=(\d+) cache=(\S+)",line)
            if m:sections.append((datetime.fromisoformat(m[1]).timestamp(),m[2],int(m[3]),m[4],[]))
            elif sections:sections[-1][-1].append(line)
    for (stamp,key),message in warn.items():
        when=datetime.fromisoformat(stamp.replace("Z","+00:00")).timestamp()
        samples=[s for s in sections if key.startswith(s[3]+"/") and s[0]>=when-1]
        nearest=min(samples,key=lambda s:abs(s[0]-when)) if samples else None
        matches=[q for q in traces if q[2]==key and "start_flatten" in q[3] and q[0]/1e9<=when
                 and (not nearest or q[1]==nearest[2])]
        last=max(matches,default=None)
        prefix=key+"/"
        missing=set()
        regular=set()
        if nearest:
            for line in nearest[-1]:
                if line.startswith("unresolved "+prefix):
                    link,sep,target=line.removeprefix("unresolved ").partition(" -> ")
                    if sep and re.fullmatch(r"pages-\d+\.img",PurePosixPath(link).name):missing.add((link,target))
                elif line.startswith("f "):
                    _,name,_=line.rsplit(" ",2)
                    regular.add(name)
        actual=0
        for link,target in sorted(missing):
            parts=PurePosixPath(target).parts
            candidate=""
            if "lazy" in parts:
                suffix=parts[parts.index("lazy"):]
                candidate=str(PurePosixPath(key).parent.joinpath(*suffix))
            actual+=int(candidate in regular)
            detail.append((label,stamp,key,link,target,candidate,candidate in regular))
        summary.append((label,stamp,key,len(traces),len(matches),last[-1] if last else None,
                        (when-last[0]/1e9)*1000 if last else None,nearest[2] if nearest else None,
                        len(missing) if nearest else None,actual if nearest else None))
with (out/"lazy-gate.csv").open("w") as f:
    w=csv.writer(f);w.writerow(("group","warn_utc","source_cache","all_observed_gates","matching_prior_start_flatten_calls","last_gate_return","gate_to_warn_ms","inventory_server_pid","unresolved_pages_links","targets_existing_under_actual_cache"));w.writerows(summary)
with (out/"lazy-paths.csv").open("w") as f:
    w=csv.writer(f);w.writerow(("group","warn_utc","source_cache","unresolved_link","link_target","corresponding_actual_cache_path","regular_file_observed"));w.writerows(detail)
with (out/"lazy-gate.md").open("w") as f:
    print("逐条合并失败告警按 UTC 时间与源 cache 路径去重。文件快照取该节点随后最近的一次停止前采样。调试时只将同一服务 PID、同一 lease 路径、直接调用方为 start_flatten 且早于告警的函数返回与该告警配对。\n",file=f)
    print("| 工况 | 失败源 cache ID | 可配对的门控调用数 | 最后返回 | 返回至告警 ms | 无法解析的页链接 | 实际缓存中存在对应普通文件 |\n|---|---|---:|---|---:|---:|---:|",file=f)
    for label,_,key,_,n,res,ms,_,bad,found in summary:
        print("| "+" | ".join([label,PurePosixPath(key).name,str(n),{0:"false",1:"true",None:"—"}[res],
                            "—" if ms is None else f"{ms:.2f}",str(bad) if bad is not None else "—",
                            str(found) if found is not None else "—"])+" |",file=f)
    print("\n逐链接的原文、目标、节点缓存目录中对应文件的存在记录在 `H/lazy-paths.csv`，"
          "含时间戳及 PID 的关联在 `H/lazy-gate.csv`。空值表示没有配对观测。",file=f)
