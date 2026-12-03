"""Summarize optional experiments independently of the original matrix."""
from collections import defaultdict
from datetime import datetime
from pathlib import Path
import csv
import json
import re
import statistics
import sys

base = Path(sys.argv[1])
out = base / "X"
dest = base / "H"
dest.mkdir(exist_ok=True)
groups = defaultdict(list)
gaps = defaultdict(list)
post_merge = defaultdict(list)
gap_cycles = []
fork_memory = defaultdict(list)
density = defaultdict(lambda:defaultdict(list))
e12_traces = {}
runs = []
stages = ("queued_ms", "storage_ms", "network_ms", "slot_ms", "netns_ms",
          "veth_ms", "dump_ms", "spawn_ms", "restore_ms", "envd_ms", "init_ms")


def read(path):
    if path.is_file():
        with path.open(errors="replace") as f:
            for line in f:
                try:
                    yield json.loads(line)
                except json.JSONDecodeError:
                    continue


def stats(numbers):
    if not numbers:
        return "—"
    vals = sorted(numbers)
    i = .9 * (len(vals) - 1)
    q90 = vals[int(i)] + (i - int(i)) * (vals[min(int(i)+1,len(vals)-1)] - vals[int(i)])
    return f"{statistics.median(vals):.1f} / {q90:.1f} / {max(vals):.1f} ({len(vals)})"


for env in sorted(out.glob("*/*/r*/env.json")):
    rd = env.parent
    tag = rd.parents[1].name
    meta = json.loads(env.read_text())
    result = (rd / "exit-status").read_text().strip() if (rd/"exit-status").exists() else "未退出"
    checks = list(read(rd/"checks.jsonl"))
    failed = [c["check"] for c in checks if not c["ok"]]
    load = re.search(r"load average[s]?:\s*([\d.]+)",meta["uptime"])
    runs.append((meta["started_ns"], tag, result, len(checks), len(failed), load[1] if load else "—", str(rd.relative_to(base))))
    samples = [s for s in read(rd/"samples.jsonl") if s["ok"] and not s["warmup"] and isinstance(s["value"], (int,float))]
    if tag.startswith("restore-"):
        limit = str(meta["overrides"]["restore_concurrency"])
        ids = {r["sandbox"] for r in checks if r["check"] == "launch verifies" and r["ok"]}
        for r in samples:
            if r["metric"] == "launch_all_ms":
                groups["restore",limit,"launch_all_ms"].append(r["value"])
        for e in read(rd/"server.log"):
            f = e.get("fields",{})
            if f.get("message") != "container ready" or f.get("container","").removeprefix("aenv-") not in ids:
                continue
            for field in stages:
                if isinstance(f.get(field),(int,float)) and f[field] >= 0:
                    groups["restore",limit,field].append(f[field])
    elif tag.startswith("gap-"):
        gap = tag.split("-ms")[-1]
        periods = defaultdict(list)
        for e in read(rd/"server.log"):
            f = e.get("fields",{})
            if f.get("message") == "dump chain merged; later dumps build on it" and "elapsed_ms" in f:
                end_ms = datetime.fromisoformat(e["timestamp"].replace("Z","+00:00")).timestamp()*1000
                periods[f["container"].removeprefix("aenv-")].append((end_ms-f["elapsed_ms"],end_ms))
        verified = {c["iteration"] for c in checks if c["check"] == "resumed verifies" and c["ok"]}
        boundaries = list(read(rd/"pause-boundary.jsonl"))
        for r in samples:
            if r["metric"] not in ("pause_ms","resume_ms") or r["iteration"] not in verified:
                continue
            groups["gap",gap,r["metric"]].append(r["value"])
            idx=r["iteration"]
            if idx >= len(boundaries) or r["metric"] != "pause_ms":
                continue
            b=boundaries[idx]
            lo=b["start_ns"]/1e6
            hits=sum(max(lo,a)<min(lo+b["api_ms"],z) for a,z in periods[b["sandbox"]])
            gaps[gap, bool(hits)].append(b["api_ms"])
            prior=boundaries[idx-1] if idx else None
            if prior and prior["sandbox"]==b["sandbox"]:
                after=any(prior["start_ns"]/1e6 < stop <= lo for _,stop in periods[b["sandbox"]])
                post_merge[gap,after].append(b["api_ms"])
                gap_cycles.append((tag,idx,b["sandbox"],gap,b["start_ns"],b["api_ms"],hits,after))
    elif tag.startswith("predump-"):
        threshold=str(meta["overrides"]["pre_dump_min_mb"])
        passed=any(c["check"]=="fork children verify" and c["ok"] for c in checks)
        if passed:
            for r in samples:
                if r["metric"] in ("fork_all_ms","fork_ms","fork_frozen_ms","fork_pre_dump_ms","fork_dump_ms") and r["value"]>=0:
                    groups["predump",threshold,r["metric"]].append(r["value"])
    elif tag.startswith("density-"):
        obs=density[meta["profile"],meta["args"]["write_permille"]]
        alive=next((r["value"] for r in samples if r["metric"]=="max_sandboxes"),None)
        page_rows=list(read(rd/"density-pages.jsonl"))
        touched={r["sandbox"] for r in page_rows if r["command"]=="touch" and r["ok"] and r["pages"]==131072}
        wrote={r["sandbox"]:r["pages"] for r in page_rows if r["command"]=="write" and r["ok"] and r["pages"] is not None}
        if alive is not None:obs["completed"].append(alive)
        if alive==16 and len(touched)==16 and (not meta["args"]["write_permille"] or touched==set(wrote)):
            obs["valid"].append(alive)
            obs["pages"].extend(wrote.values() if wrote else [0]*16)
            valid_ids={r["sandbox"] for r in samples if r["metric"]=="pss_mib" and r.get("state")=="dense" and r["value"]>0}
            for r in samples:
                if r.get("state")=="dense" and r["metric"] in ("pss_mib","private_mib","image_mapped_mib") and r.get("sandbox") in valid_ids:
                    obs[r["metric"]].append(r["value"])
    elif tag.startswith("fc-fork-memory-"):
        verified = {c["n"] for c in checks if c["check"]=="fork children verify" and c["ok"]}
        for row in read(rd/"fork-memory.jsonl"):
            if row["n"] in verified:
                fork_memory[row["n"]].append(row)
    elif tag in ("e12-first","e12-cold","e12-ready-cache","e12-b2-first","e12-b2-cold","e12-b2-ready-cache"):
        e12_traces[tag] = {r["event"]:r for r in read(rd/"first-cold.jsonl")}
        for r in samples:
            groups["e12",tag,r["metric"]].append(r["value"])
for logfile in sorted(out.glob("*lazy-b*-d*/suite.log")):
    rd=logfile.parent
    tag=rd.name
    depth="64-d4" if tag.startswith("small-lazy") else tag.split("-d")[-1]
    if tag.startswith("debug-lazy"):depth="64-debug-"+tag.split("-")[-2]
    text=logfile.read_text(errors="replace")
    raw=[line for line in text.splitlines() if line.strip().startswith("lazy: snapshot S1 ")]
    status=(rd/"exit-status").read_text().strip() if (rd/"exit-status").is_file() else "未退出"
    for k,node,snap in (("B:S3","b","S3"),("B:S2","b","S2"),("A:S4","a","S4")):
        valid=re.search(r"^PASS  lazy: node "+node+r" launches "+snap+r" \(HTTP 201, unpacked [0-9]+ MiB, fetched ([0-9]+) MiB by ready",text,re.M)
        t=re.search(re.escape(k)+r" ([0-9.]+)",raw[-1]) if raw else None
        if valid and t:
            groups["lazy",depth,k+"_ms"].append(float(t[1])*1000)
            groups["lazy",depth,k+"_mib"].append(int(valid[1]))
    log=rd/"multinode-chain-server.log"
    if log.exists():
        warn=set(l for l in log.read_text(errors="replace").splitlines() if "failed to merge the dump chain" in l)
        groups["lazy",depth,"failed_merges"].append(len(warn))
    stamp=re.search(r"^(\d{4}-[0-9T:+-]+)$",text,re.M)
    load=re.search(r"load average: ([.0-9]+)",text)
    good=sum(l.startswith("PASS ") for l in text.splitlines())
    bad=sum(l.startswith("FAIL ") for l in text.splitlines())
    row_time=int(datetime.fromisoformat(stamp[1]).timestamp()*1e9) if stamp else 0
    runs.append((row_time,tag,status,good+bad,bad,load[1] if load else "—",str(rd.relative_to(base))))
with (dest/"gap-cycles.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("trial","iteration","sandbox","gap_ms","pause_start_ns","pause_ms","overlaps","first_after_merge"))
    w.writerows(gap_cycles)
with (dest/"appendix-runs.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("start_ns","run","exit","checks","failed","load_1m","raw"))
    w.writerows(sorted(runs))
with (dest/"appendix.md").open("w") as f:
    print("## 附录　剩余时间内的性能对照实验\n",file=f)
    skipped=out/"skipped.tsv"
    omitted=skipped.read_text().splitlines() if skipped.is_file() else []
    ended=[r for r in runs if r[2].lstrip("-").isdigit()]
    if ended:
        print(f"已退出 {len(ended)} 轮，退出 0 共 {sum(r[2]=='0' for r in ended)} 轮，非零共 {sum(r[2]!='0' for r in ended)} 轮。"
              f"另有 {len(omitted)} 个配置因剩余时间、内存或依赖条件跳过。逐轮数据见 [附加实验记录](data/appendix-runs.csv)。\n",file=f)
        if omitted:
            print("跳过记录见原始路径 `X/skipped.tsv`。\n",file=f)
    coverage=dest/"appendix-coverage.md"
    if coverage.is_file() and (out/"parent-pages-control/exit-status").is_file():print(coverage.read_text()+"\n",file=f)
    if not runs:
        print("截至本次报告更新，未取得附加实验样本。",file=f)
    if any(k[0]=="restore" for k in groups):
        print("### 32 个快照实例同时启动\n",file=f)
        print("使用相同的 1 GiB 快照工作集、当前 release、CT-share-u 和新 CRIU。分别设置 4、8、16、32 个恢复许可，四个区组内轮换执行顺序，每次使用新的私有服务状态。表中为 p50 / p90 / 最大值（样本数），单位 ms。整批耗时每轮一笔，阶段计时每个成功校验的实例一笔。部分服务端阶段相互包含。\n",file=f)
        print("| 观测 | 4 | 8 | 16 | 32 |\n|---|---:|---:|---:|---:|",file=f)
        for name in ("launch_all_ms",*stages):
            print("| "+name+" | "+" | ".join(stats(groups["restore",n,name]) for n in ("4","8","16","32"))+" |",file=f)
    if (dest/"warm-waves.md").is_file() and (dest/"warm-waves.md").stat().st_size:
        print("\n"+(dest/"warm-waves.md").read_text().strip()+"\n",file=f)
    if (dest/"network-watermarks.md").is_file() and (dest/"network-watermarks.md").stat().st_size:
        print("\n"+(dest/"network-watermarks.md").read_text().strip()+"\n",file=f)
    if (dest/"pss-followup.md").is_file() and (dest/"pss-followup.md").stat().st_size:
        print("\n"+(dest/"pss-followup.md").read_text().strip()+"\n",file=f)
    if (dest/"parent-pages.md").is_file() and (dest/"parent-pages.md").stat().st_size:
        print("\n"+(dest/"parent-pages.md").read_text().strip()+"\n",file=f)
    if any(k[0]=="gap" for k in groups):
        print("\n### 写入后至 pause 的间隔\n",file=f)
        print("CT-share-u 使用 1 GiB，写入 1% 后在客户端等待 0 或 750 ms，再计时发出 pause。每个服务进程先预热 2 次，每轮随后执行 20 次。两种设置在相邻区组中交换先后。仅纳入恢复校验通过的轮。用同一 sandbox 的合并完成时间减去服务端 elapsed_ms 估算合并任务区间，该区间含调度和等待。\n",file=f)
        print("| 等待 ms | pause ms | resume ms | 请求与估算合并区间相交的 pause ms | 其余 pause ms |\n|---:|---:|---:|---:|---:|",file=f)
        for g in ("0","750"):
            print("| "+g+" | "+" | ".join([stats(groups["gap",g,"pause_ms"]),stats(groups["gap",g,"resume_ms"]),stats(gaps[g,True]),stats(gaps[g,False])])+" |",file=f)
        print("\n按同一 sandbox 的前一次和本次 pause 开始之间是否出现成功合并完成日志，另列完成后的首次 pause。两种分组可重叠。\n",file=f)
        print("| 等待 ms | 完成后首次 pause ms | 其余 pause ms |\n|---:|---|---|",file=f)
        for gap in ("0","750"):
            print("| "+gap+" | "+stats(post_merge[gap,True])+" | "+stats(post_merge[gap,False])+" |",file=f)
        print("\n逐周期请求起始时钟、相交次数和完成标记见 `H/gap-cycles.csv`。",file=f)
    if (dest/"long-depth.md").is_file() and (dest/"long-depth.md").stat().st_size:
        print("\n"+(dest/"long-depth.md").read_text().strip()+"\n",file=f)
    if any(k[0]=="predump" for k in groups):
        print("\n### pre-dump 阈值与 fork 冻结时间\n",file=f)
        print("固定 CT-runc-u、1 GiB、N=1，交替使用 256 与 4096 MiB 的阈值。仅计子实例逐页校验通过的轮，负值表示该阶段没有计时，不进入分位数。\n",file=f)
        print("| 指标，ms | 256 MiB | 4096 MiB |\n|---|---:|---:|",file=f)
        for m in ("fork_frozen_ms","fork_pre_dump_ms","fork_dump_ms","fork_ms","fork_all_ms"):
            print("| "+m+" | "+stats(groups["predump","256",m])+" | "+stats(groups["predump","4096",m])+" |",file=f)
    if any(k[0]=="lazy" for k in groups):
        print("\n### 跨节点 lazy 启动与合并阈值\n",file=f)
        print("固定 release 二进制、runc、userns、共享页和新 CRIU。每轮重新建立 A、B 两个独立节点的目录，每次范围读取注入 20 ms。每个区组运行 256 MiB 工作集的深度 0、4 两种配置，以及 64 MiB 深度 4，交替顺序。请求耗时和读取量只纳入返回 201 的对应请求；功能检查失败数和退出码单列在附录逐轮表。合并失败按完整日志行去重。\n",file=f)
        print("| 请求或观测 | 256 MiB 深度 0 | 256 MiB 深度 4 | 64 MiB 深度 4 |\n|---|---:|---:|---:|",file=f)
        for m in ("B:S3_ms","B:S2_ms","A:S4_ms","B:S3_mib","B:S2_mib","A:S4_mib","failed_merges"):
            print("| "+m+" | "+stats(groups["lazy","0",m])+" | "+stats(groups["lazy","4",m])+" | "+stats(groups["lazy","64-d4",m])+" |",file=f)
    if (dest/"lazy-budget.md").is_file() and (dest/"lazy-budget.md").stat().st_size:
        print("\n"+(dest/"lazy-budget.md").read_text().strip()+"\n",file=f)
    if (dest/"retained-archives.md").is_file() and (dest/"retained-archives.md").stat().st_size:
        print("\n"+(dest/"retained-archives.md").read_text().strip()+"\n",file=f)
    if (dest/"archive-rollover.md").is_file() and (dest/"archive-rollover.md").stat().st_size:
        print("\n"+(dest/"archive-rollover.md").read_text().strip()+"\n",file=f)
    if fork_memory:
        print("\n### FC fork 子实例的内存探针\n",file=f)
        print("沿用 E4 的 1 GiB 工作集。子实例通过校验后，先保存原探针的 PID 数与 PSS。随后用 server 工具盘日志中的子实例 ID 和目标父目录，同时核对该 server 的直接子进程名、cwd 与 --api-sock 的父目录；仅有唯一匹配且能读到 smaps_rollup 的 Pss 时计入实测。\n",file=f)
        print("| fork N | 已校验的子实例数 | 原探针找到 PID | 原探针零 PSS | 独立匹配且取得 PSS | 匹配进程 PSS MiB p50 / p90 / 最大值（n） |\n|---:|---:|---:|---:|---:|---:|",file=f)
        for n, records in sorted(fork_memory.items()):
            observed=[r["observed_pss_kib"]/1024 for r in records if r["observed_pss_kib"] is not None]
            print(f"| {n} | {len(records)} | {sum(r['original_pids']>0 for r in records)} | "
                  f"{sum(r['original_pss_kib']==0 for r in records)} | {len(observed)} | {stats(observed)} |",file=f)
        print("\n进程身份及采样时刻见 `X/fc-fork-memory-b*/FC/r1/fork-memory.jsonl`。",file=f)
    if e12_traces:
        print("\n### RL E12 首次建实例\n",file=f)
        print("CT-share-u、同一个 sample-calc 镜像和任务、branch=2、depth=2、max-live=6。第一种配置复制原框架的 image-cache 种子，第二种使用 BENCH_COLD_IMAGES=1 创建独立空镜像缓存。e12-ready-cache 在新目录中使用已完整转换且摘要核验一致的私有缓存。主机页缓存保持运行时状态。第一组按原种子、空缓存、已转换缓存执行；第二组以相反顺序重复。\n",file=f)
        print("| 测试目录 | 首次建实例 HTTP | 首次请求耗时 s | 扫描次数 | 观测到的 regctl image copy PID 数 | 各 PID 首末观测跨度 s |\n|---|---:|---:|---:|---:|---|",file=f)
        for tag in ("e12-first","e12-cold","e12-ready-cache","e12-b2-ready-cache","e12-b2-cold","e12-b2-first"):
            if tag not in e12_traces:continue
            tr=e12_traces[tag]
            response=tr.get("response",{})
            obs=tr.get("observations",{})
            durations="、".join(f"{p['pid']}={((p['last_ns']-p['first_ns'])/1e9):.3f} ({p['observations']} 次)" for p in obs.get("processes",[]))
            elapsed=f"{response['ms']/1000:.3f}" if response else "—"
            print(f"| {tag} | {response.get('http','—')} | {elapsed} | {obs.get('scans','—')} | "
                  f"{len(obs['processes']) if obs else '—'} | {durations or '—'} |",file=f)
        print("\n从请求前至返回，观察该 server 的直接子进程。扫描目标间隔 100 ms，短命进程可能落在两次扫描之间。证据见 `X/e12-*/CT-share-u/r1/first-cold.jsonl` 及同轮 server.log。",file=f)
    if (dest/"rl-image-extra.md").is_file() and (dest/"rl-image-extra.md").stat().st_size:
        print("\n"+(dest/"rl-image-extra.md").read_text().strip()+"\n",file=f)
    if (dest/"rl-scale.md").is_file() and (dest/"rl-scale.md").stat().st_size:
        print("\n"+(dest/"rl-scale.md").read_text().strip()+"\n",file=f)
    observations=[json.loads(q.read_text()) for q in sorted((out/"e13-accounting").glob("r*/observed.json"))]
    if observations:
        print("\n### E13 的失败 reset 计数\n",file=f)
        print("另以 developer 身份，在三个独立进程中运行原 bench.main 和 E13 统计方法。"
              "准备阶段、服务和资源采样使用本地替身，每个 reset 请求约 20 ms 后返回 503。没有向真实服务发送请求。"
              "下表的每小时数值是脚本对替身的输出。三次运行及证据见 `X/e13-accounting/`，对应 P3-013。\n",file=f)
        print("| 轮 | reset 失败 | 完成 episode | launch 报告 episodes/h | cold 报告 episodes/h | 独立检查数 | bench.main 退出 |\n|---:|---:|---:|---:|---:|---:|---:|",file=f)
        for r in observations:
            observed={v["mode"]:v["value"] for v in r["throughput"] if v["ok"]}
            print(f"| {r['trial']} | {r['failed_resets']} | {r['episodes_recorded']} | {observed['launch']:.1f} | {observed['cold']:.1f} | "
                  f"{r['checks']} | {r['benchmark_exit']} |",file=f)
        print("\n这三个计数夹具单列；上方附加实验覆盖表按真实服务配置计数。",file=f)
    if density:
        print("\n### 固定 16 个实例时的写入比例与内存占用\n",file=f)
        print("E7 每次从同一 512 MiB 工作集分四批启动 16 个实例，逐页读一次，再用相同 seed 写入设定比例的页。各组在新服务进程中运行，三个区组轮换后端和写入比例的顺序。仅当 16 个实例全部校验通过且有对应读写应答才计入内存分布。每页 4 KiB。内存各格为 p50 / p90 / 最大值（实例样本数），单位 MiB。\n",file=f)
        print("| 配置 | 设定写入 ‰ | 完整轮 / 有实例数记录的轮 | 每实例实际写页数 p50 | 每实例 PSS | 每实例 private | dump 镜像映射 RSS |"
              "\n|---|---:|---:|---:|---|---|---|",file=f)
        for (profile,w),obs in sorted(density.items()):
            pages=f"{statistics.median(obs['pages']):g}" if obs["pages"] else "—"
            print(f"| {profile} | {w} | {len(obs['valid'])} / {len(obs['completed'])} | {pages} | "
                  +" | ".join(stats(obs[k]) for k in ("pss_mib","private_mib","image_mapped_mib"))+" |",file=f)
        print("\n每组活跃上限为 16，cgroup 预算取组开始时 memory.current 加 24 GiB；启动前 MemAvailable 低于 32 GiB 的组在 skipped.tsv 中单列。FC 的 PSS 取 VMM 进程，容器的 PSS 按实例 cgroup 进程加总，共享映射读数仅在对应探针可用时显示。",file=f)
    if runs:
        print("\n逐轮退出码、通过数和起始负载见 `H/appendix-runs.csv`，原始样本见 `X/<工况>/<profile>/r1/`。",file=f)
