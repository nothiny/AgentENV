"""Read the exact denominator of the lazy S3 transfer assertion and separate trace instrumentation."""
import csv
from pathlib import Path
import re
from statistics import median
import sys

base=Path(sys.argv[1])
out=base/"H"
files=[base/"F"/case/"suite.log" for case in ("lazy","lazy-small","lazy-old")]
files.extend(sorted((base/"X").glob("*lazy-b*-d*/suite.log")))
records=[]
for logfile in files:
    rd=logfile.parent
    if not (rd/"exit-status").is_file() or not logfile.is_file():continue
    data=logfile.read_text(errors="replace")
    size=re.search(r"\(MIB=(\d+), runc; lazy with (\d+) ms",data)
    repo=re.search(r"^PASS  lazy: snapshot S1 on node a \(HTTP 201, repository \+(\d+) MiB\)",data,re.M)
    fetched=re.search(r"^PASS  lazy: node b launches S3 \(HTTP 201, unpacked \d+ MiB, fetched (\d+) MiB by ready\)",data,re.M)
    assertion=re.search(r"^(PASS|FAIL)  lazy: node b had S3 ready after fetching under a quarter",data,re.M)
    timing=re.search(r"^  lazy: snapshot S1 [^\n]+; launch B:S3 ([0-9.]+)",data,re.M)
    if not all((size,repo,fetched,assertion,timing)):continue
    debug=rd.parent.name=='F' or rd.name.startswith("debug-lazy")
    instrumented=any("lazy_value epoch_ns=" in p.read_text(errors="replace") for p in rd.glob("lazy-values-*.log"))
    records.append(dict(raw=str(rd.relative_to(base)),size=int(size[1]),delay=int(size[2]),build="debug" if debug else "release",
                        trace=instrumented,criu="old" if rd.name=="lazy-old" else "new",depth=0 if rd.name.endswith("-d0") else 4,
                        s1_repo_mib=int(repo[1]),fetched_mib=int(fetched[1]),before_ready_s=float(timing[1]),
                        pct=100*int(fetched[1])/int(repo[1]),budget_ok=assertion[1]=="PASS",rc=(rd/"exit-status").read_text().strip()))
with (out/"lazy-budget.csv").open("w") as f:
    w=csv.DictWriter(f,fieldnames=("raw","size","delay","build","trace","criu","depth","s1_repo_mib","fetched_mib","before_ready_s","pct","budget_ok","rc"))
    w.writeheader()
    w.writerows(records)
with (out/"lazy-budget.md").open("w") as f:
    if any(r["raw"].startswith("X/") for r in records):
        print("### lazy 数据量断言的分母与调试观测\n",file=f)
        print("取节点 B 首次启动 S3 的成功请求。套件将该请求进入 ready 前累计读取的 MiB 乘以 4，与发布 S1 时 snapshot-store 增量的整数 MiB 做严格小于比较。"
              "下表保留 64 MiB、合并阈值 4、新 CRIU、每次范围读取 20 ms 的组。分别列出 F 主测和 X 独立对照，单个区组交替调试器的先后。\n",file=f)
        print("| 组别 | server | GDB 已采样 | 断言通过 / 总数 | S1 增量 MiB 范围 | ready 前读取 MiB 范围 | 占 S1 比例范围 | S3 请求时间中位数 s |\n|---|---|---|---:|---|---|---|---:|",file=f)
        subset=[r for r in records if r["size"]==64 and r["depth"]==4 and r["criu"]=="new"]
        for group,build,trace in sorted({(r["raw"].split("/")[0],r["build"],r["trace"]) for r in subset}):
            rows=[r for r in subset if (r["raw"].split("/")[0],r["build"],r["trace"])==(group,build,trace)]
            def span(k,fmt):
                vals=[r[k] for r in rows]
                return f"{min(vals):{fmt}}–{max(vals):{fmt}}"
            print(f"| {group} | {build} | {'是' if trace else '否'} | {sum(r['budget_ok'] for r in rows)} / {len(rows)} | "
                  f"{span('s1_repo_mib','d')} | {span('fetched_mib','d')} | {span('pct','.1f')}% | {median(r['before_ready_s'] for r in rows):.3f} |",file=f)
        print("\n所有尺寸、每轮分母、请求时间、断言结果与原始路径见 `H/lazy-budget.csv`。",file=f)
