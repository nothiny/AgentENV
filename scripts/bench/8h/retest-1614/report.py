"""Assemble the original report and append the optional experiment tables last."""
import csv
from datetime import datetime, timedelta, timezone
from io import StringIO
from pathlib import Path
import json
import re
import sys

b=Path(sys.argv[1])
h=b/"H"
here=Path(__file__).resolve().parent
tz=timezone(timedelta(hours=8))
parts=[]


def lines(p):
    return p.read_text(errors="replace").splitlines() if p.is_file() else []


def push(x):
    parts.append(x.strip())


def section(title,name):
    if (h/name).is_file():
        push(title+"\n\n"+(h/name).read_text(errors="replace"))


def phase_row(phase, start, end, exit_path):
    def entry(p, first):
        text=lines(p)
        stamps=[l for l in text if re.match(r"^\d{4}-\d\d-\d\dT",l)]
        loads=[l.split("load average:")[-1].strip().replace(","," /") for l in text if "load average:" in l]
        pick=0 if first else -1
        return (stamps[pick].split("T")[-1][:8] if stamps else "—",loads[pick] if loads else "—")
    start_time,start_load=entry(start,True)
    end_time,end_load=entry(end,False)
    rc=next(iter(lines(exit_path)),"—")
    if rc=="—":
        end_time=end_load="—"
    return f"| {phase} | {start_time} | {end_time} | {start_load} | {end_load} | {rc} |"


def csv_table(file,head,select,fmt):
    if not file.is_file():
        return ""
    data=[row for row in csv.DictReader(file.open()) if select(row)]
    if not data:
        return ""
    return "\n".join(["| "+" | ".join(head)+" |","|"+"---|"*len(head)]+["| "+" | ".join(fmt(r))+" |" for r in data])


def decimal(value):
    try: return f"{float(value):.2f}"
    except (ValueError,TypeError): return "—"


initial=(here/"initial-results.md").read_text().split("## B　")[0]
initial=initial.replace("本文随实测更新。","阶段的起止时间及负载列于下表。")
push(initial)
push("## 阶段与运行条件")
table=["| 阶段 | 开始 UTC+8 | 结束 UTC+8 | 开始 1/5/15 分钟负载 | 结束 1/5/15 分钟负载 | 退出码 |","|---|---|---|---|---|---:|"]
specs=[("A",b/"A/driver.log",b/"A/go-root.end",b/"A/exit-status"),("B",b/"B/driver.log",b/"B/driver.log",b/"B/exit-status")]
specs += [(p,b/p/"host-start.txt",b/p/"host-end.txt",b/p/"exit-status") for p in "CDEF"]
if (b/"F/retention-repeat/start.txt").is_file():
    specs += [("F 容量补测",b/"F/retention-repeat/start.txt",b/"F/retention-repeat/end.txt",b/"F/retention-repeat/exit-status")]
if (b/"E/rl-retry/start.txt").is_file():
    specs += [("E RL 补测",b/"E/rl-retry/start.txt",b/"E/rl-retry/end.txt",b/"E/rl-retry/exit-status")]
specs += [(p,b/p/"start.txt",b/p/"end.txt",b/p/"exit-status") for p in ("G","H","X")]
if (b/"X/watermark-control/start.txt").is_file():
    ctrl=b/"X/watermark-control"
    specs.append(("X E12 反序复测及网络水位对照",ctrl/"start.txt",ctrl/"end.txt",ctrl/"exit-status"))
if (b/"X/parent-pages-control/start.txt").is_file():
    ctrl=b/"X/parent-pages-control"
    specs.append(("X 写入、归档、RL、lazy 及合并深度对照",ctrl/"start.txt",ctrl/"end.txt",ctrl/"exit-status"))
for p,a,z,rc in specs: table.append(phase_row(p,a,z,rc))
push("\n".join(table))
push("同一主机可用 128 个逻辑 CPU，内存 515625 MiB。release server 的 Build ID 为 b217da5fea7b906bb0a446d77e81d6923c7f5794，改动前可执行文件为 e8e7a13b6bfd2471705397d8fc3f78628a92aae1。二进制 UTC mtime、SHA-256、内存限制见 `H/binary-identity.txt` 和 `host-start.txt`。本轮复跑截止为 12 月 3 日 00:13:08，含原报告与附录。")
suites=json.loads((h/"suites.json").read_text())
if suites:
    first=[r for r in suites if r['trial']==1]
    msg=[]
    for mode in ("userns","default"):
        trial=[r for r in suites if r['mode']==mode]
        init=[r for r in first if r['mode']==mode]
        msg.append(f"{mode} 已记录 {len(init)} 个套件、{len(trial)} 次执行，首轮退出 0 的为 {sum(r['rc']==0 for r in init)}/{len(init)}。")
    push("## B　功能回归\n\n"+"".join(msg)+"每个首次失败的套件追加 3 次，保留初次与全部重复的退出码。详见 `B/status.tsv`、`H/suites.json` 和按单次失败列出的 `H/failure-causes.tsv`。")
    section("### 套件逐项记录","functional.md")
    push("crun 的恢复工况在此非特权环境中出现 `criu/timens.c:101` 的时钟偏移设置权限错误，后续依赖子实例的 404 和命令失败保留在各套件计数中。直接调用 CRIU 的脚本自行启动 PID namespace，未把 server 的 userns 环境项应用到这些恢复进程。其逐用例 restore 错误也写入了 suite.log。isolation 套件还会在自己的配置中切换 user_namespace，两种驱动配置均保留原套件行为。suite.log 与可读取的 server/CRIU 日志的摘录在 `H/<配置>-<套件>-rN.txt`。")
    if any(r["suite"]=="consistency" and r["mode"]=="userns" for r in suites):
        push("consistency 的 userns 首轮中，容器源序列连续，15 个容器子实例均未检出缺口。FC 阳性对照的 15 个子实例均检出缺口，源序列连续，符合该套件的阳性对照断言。见 `B/userns/consistency/r1/suite.log`。")
if (b/"C/host-start.txt").exists():
    section("## C　故障注入和崩溃恢复","c-fault.md")
if (b/"D/host-start.txt").exists():
    section("## D　混合负载长稳","d-soak.md")
if (b/"E/host-start.txt").exists():
    section("## E　论文数字复测","claims.md")
    section("### 当前版本按工况的分布\n\n表中为 p50 / p90 / 最大值（样本数）。单位沿用指标名，含 ms 和 MiB。逐轮检查数、失败数和主机负载见 `H/rounds.csv`，全部度量及分组见 `H/percentiles.csv`。负的阶段时间、PSS 为零的进程内存记录、失败 capture 的伴随值等额外排除项按原因列在 `H/excluded-observations.csv`。原框架 analyze.py 的口径保留在 `E/summary/`。","performance.md")
    push("### E5 按 chain 深度分组")
    table=csv_table(h/"chain-depth.csv",["版本","深度","指标","n","p50","p90","最大"],lambda _:True,lambda r:[r["workload"],r["depth"],r["metric"],r["n"],*[decimal(r[k]) for k in ("p50","p90","max")]])
    if table: push(table)
    if (h/"merge-messages.json").exists():
        counts=json.loads((h/"merge-messages.json").read_text())
        tab=["| 版本 | 合并成功 | 采纳 | MAX_DEPTH 全量 dump |","|---|---:|---:|---:|"]
        for tag,count in counts.items():
            if (b/"E"/tag/"CT-share-u/r1/server.log").exists():
                tab.append("| "+tag+" | "+" | ".join(str(count.get(k,0)) for k in ("dump chain merged; later dumps build on it","later dumps build on the merged chain","dump chain is long; dumping everything"))+" |")
        if len(tab)>2: push("\n".join(tab))
    if (b/"E/E5-current/CT-share-u/r1/server.log").is_file(): section("### 合并完成前后的 pause 计时","merge-windows.md")
    if (b/"E/E5-current/CT-share-u/r1/exit-status").is_file(): section("### E5 较长的 resume 及其阶段计时", "e5-resume-stages.md")
    if (b/"E/C10-store/CT-share-u/r1/samples.jsonl").exists(): section("### 连续保留的全改写快照","store-series.md")
    if (b/"E/E3").is_dir(): section("### 冷启动和快照启动的阶段计时","launch-phases.md")
    if (b/"E/E3").is_dir(): section("### C3 每实例 PSS 的轮间变化","pss-matrix.md")
    if (b/"E/E6").is_dir(): section("### E6 按写入比例的捕获耗时与存储", "capture-by-write.md")
    if (b/"E/E9").is_dir(): section("### E9 微基准","micro.md")
    if (h/"ready32.md").exists(): section("### N=32 恢复阶段耗时","ready32.md")
    table=csv_table(h/"rl-comparison.csv",["工况及数据来源","profile","指标","参数","此前 n / p50","本轮 n / p50","变化 %"],lambda r:r["metric"] in ("t_first_action_ms","group_wall_s","reset_ms"),lambda r:[r.get("fresh_workload",r["experiment"]),r["profile"],r["metric"],r["parameters"],r["previous_n"]+" / "+decimal(r["previous_p50"]),r["fresh_n"]+" / "+decimal(r["fresh_p50"]),decimal(r["change_pct"])])
    if table: push("### RL 短跑与原数据\n\n"+table+"\n\n原数据为 `/state/bench/rl-2026-12-02/main/`。本轮通过 runuser 在临时实例中以 developer 执行样例的 Git 操作，命令额外经过一次 runuser。详见 `H/rl-comparison.csv`。")
    if (h/"rl-retry.md").is_file(): section("### RL 首次失败与复测条件","rl-retry.md")
    if (b/"E/E11").is_dir(): section("", "rl-stages.md")
    if (b/"E/E11").is_dir(): section("", "rl-image-stages.md")
    figures=[("并发启动至所有实例校验完成","launch-concurrency.png"),("三个版本的逐轮 resume 耗时","e5-resume.png"),("校验后的每实例 PSS","pss-concurrency.png")]
    for label,file in figures:
        if (h/file).is_file(): push(f"![{label}](figures/{file})")
if (b/"F/host-start.txt").exists():
    section("## F　非阻塞合并与配置边界","f-merge.md")
    if (b/"F/lazy/suite.log").is_file(): section("### lazy 合并的源路径与门控返回值","lazy-gate.md")
if (b/"G/start.txt").exists():
    text=(here/"g-read-notes.md").read_text().split("\n",1)[1]
    push("## G　源码检查\n"+text)
if (h/"supplement.md").is_file():
    push((h/"supplement.md").read_text())
if (h/"final-checks.md").is_file():
    section("## 各组数据完整性","coverage-audit.md")
    push((h/"final-checks.md").read_text())
    push("与报告一起保存的数据包括[逐轮退出码和负载](data/rounds.csv)、[分位数](data/percentiles.csv)、[相同工况下的 p50 比值](data/matched-ratios.csv)、[逐次功能失败原因](data/failure-causes.tsv)和[附加实验记录](data/appendix-runs.csv)。")
if (b/"X/start.txt").exists():
    section("", "appendix.md")
target=h/"RESULTS.md"
target.with_suffix(".tmp").write_text("\n\n".join(parts)+"\n")
target.with_suffix(".tmp").replace(target)
