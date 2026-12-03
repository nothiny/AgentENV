"""Generate separate evidence tables for faults, soak sampling, and merge correctness."""
from collections import Counter, defaultdict
from datetime import datetime, timedelta, timezone
from pathlib import Path
import json
import re
from bisect import bisect_right
import sys

b=Path(sys.argv[1])
h=b/"H"
tz=timezone(timedelta(hours=8))


def file_rows(path):
    if path.is_file():
        with path.open(errors="replace") as f:
            for line in f:
                try:
                    yield json.loads(line)
                except json.JSONDecodeError:
                    continue


def checks(path):
    return list(file_rows(path/"checks.jsonl"))


def val(d,key):
    v=d.get(key)
    return "—" if v is None else v


def short(d,key):
    v=d.get(key)
    return "—" if v is None else f"{v:.1f}"


def latest(path):
    f=path/"exit-status"
    return f.read_text().strip() if f.is_file() else "—"


def ntrue(items, field=None):
    items=list(items)
    return f"{sum(bool(r['ok'] if field is None else r[field]) for r in items)}/{len(items)}"


def number(ns):
    return datetime.fromtimestamp(ns/1e9,tz).strftime("%H:%M:%S")


with (h/"c-fault.md").open("w") as f:
    print("| 注入点 | HTTP | API 耗时 ms | 源实例状态 | 日志或响应确认触发 | 后续新建、快照并启动后校验 | 检查通过/总数 | 退出 |",file=f)
    print("|---|---:|---:|---|---:|---:|---:|---:|",file=f)
    for case in ("container-mount-drive","container-pause-seal","container-restore",
                 "persist-paused-record","publish-rootfs-delay","restack-rewrite-config"):
        p=b/"C"/case/"CT-share-u/r1"
        rows=list(file_rows(p/"samples.jsonl"))
        ch=checks(p)
        api=next((r for r in rows if r["metric"]=="fault_api_ms"),{})
        print(f"| {case} | {val(api,'http')} | {short(api,'value')} | {val(api,'source_state')} | "
              f"{ntrue(c for c in ch if c['check']=='failpoint observed in server log or response')} | "
              f"{ntrue(c for c in ch if c['check']=='launch after injection verifies')} | "
              f"{ntrue(ch)} | {latest(p)} |",file=f)
    print("\n注入前后及回收后的挂载、ublk、cache 与 artifact 条目，见各轮 samples.jsonl 的 before、after、inventory；HTTP 错误体已去除访问令牌。\n",file=f)
    print("| 注入点 | 沙箱挂载 | runc | ublk | artifacts | dump-cache 顶层 | 临时项 |",file=f)
    print("|---|---:|---:|---:|---:|---:|---:|",file=f)
    for file in sorted((b/"C").glob("*/*/r1/samples.jsonl")):
        records = list(file_rows(file))
        api = next((r for r in records if r["metric"]=="fault_api_ms"),None)
        end = next((r for r in records if r["metric"]=="fault_end_inventory"),None)
        if not api or not end:continue
        snapshots = (api["before"],api["after"],end["inventory"])
        def counts(field):
            return " / ".join(str(len(s["runtime"]["runc"]["names"] if field=="runc" else s[field])) for s in snapshots)
        print("| "+api["failpoint"]+" | "+" | ".join(counts(k) for k in ("mounts","runc","ublk","artifacts","cache","temporaries"))+" |",file=f)
    print("\n三列数值依次是注入前、API 返回后，以及后续正常创建/快照/启动/删除都执行后（server 仍在线）。活跃缓存与私有轮次退出后的系统基线分别采样。\n",file=f)
    p=b/"C/crash-retry/CT-share-u/r1" if (b/"C/crash-retry").is_dir() else b/"C/crash/CT-share-u/r1"
    events=defaultdict(dict)
    for r in file_rows(p/"samples.jsonl"):
        if "trial" in r:
            events[r["trial"]][r["metric"]]=r
    ch=checks(p)
    print("| 轮 | 操作 | SIGKILL 与请求（HTTP） | 重启 ms | 暂停锚点可列出 | resume HTTP | 逐页校验 | 重启后临时文件数 | 新建/快照/fork |",file=f)
    print("|---:|---|---:|---:|---:|---:|---:|---:|---:|",file=f)
    for trial,by in sorted(events.items()):
        def count(name):
            return ntrue(c for c in ch if c.get("trial")==trial and c["check"]==name)
        match=next((c for c in ch if c.get("trial")==trial and c["check"]=="restart leaves no temporary dump paths"),{})
        occupied=match.get("inventory",{}).get("temporaries")
        op=by.get("sigkill_delay_ms",{}).get("operation","—")
        print(f"| {trial} | {op} | {val(by.get('operation_http_overlap',{}),'status')} | "
              f"{short(by.get('restart_ms',{}),'value')} | {count('paused anchor included in list')} | "
              f"{val(by.get('recovery_resume_ms',{}),'http')} | {count('recovered anchor verifies')} | "
              f"{len(occupied) if occupied is not None else '—'} | {count('create, snapshot and fork work after restart')} |",file=f)
    observations=[r["merge_seen_before_sigkill"] for r in events.values() if "merge_seen_before_sigkill" in r]
    print(f"\n合并工况 {len(observations)} 轮中，观测到 server 的 merge-images 子进程 "
          f"{sum(bool(r['value']) for r in observations)} 轮。发信号瞬间仍观测到子进程 "
          f"{sum(bool(r['during']) for r in observations)} 轮。HTTP 0 表示客户端未收到完整响应。"
          "每轮的确切 PID、请求返回与时序保存在当前轮的 samples.jsonl。第一版驱动在首次 SIGKILL 后报错，见 P3-005 和 C/initial-dispatch。独立重跑使用 C/crash-retry。",file=f)

    merge_times=[]
    for e in file_rows(p/"server.log"):
        fields=e.get("fields",{})
        if fields.get("message")=="dump chain merged; later dumps build on it":
            ts=datetime.fromisoformat(e["timestamp"].replace("Z","+00:00")).timestamp()
            merge_times.append((ts,fields.get("elapsed_ms"),fields.get("container")))
    if merge_times:
        for trial,by in sorted(events.items()):
            stamp=by.get("kill_timestamp_ns",{})
            if stamp.get("operation")=="merge":
                t=stamp["value"]/1e9
                ts,elapsed,sid=min(merge_times,key=lambda e:abs(e[0]-t))
                print(f"\n第 {trial} 轮发信号时距日志中时间最近的合并完成 {(t-ts)*1000:.0f} ms，"
                      f"该条合并耗时 {elapsed} ms，container 为 `{sid}`。",file=f)
    targeted=b/"F/crash-merge-window/CT-share-u/r1"
    if (targeted/"samples.jsonl").is_file():
        print("\n定点补测记录在 `F/crash-merge-window/CT-share-u/r1/`。during 使用同一服务的直接 merge-images 子进程，发信号前读取 pidfd 就绪状态。after-log 额外等待对应沙箱的合并完成日志。\n",file=f)
        print("| 时窗 | 记录的 server / merge PID | 观测至发信号 ms | 日志至发信号 ms | 重启 ms | 暂停锚点列出 / 恢复 / 页校验 / 指纹 | 临时项 | 恢复后创建/快照/fork |",file=f)
        print("|---|---|---:|---:|---:|---|---:|---:|",file=f)
        targeted_samples=list(file_rows(targeted/"samples.jsonl"))
        for timing in ("during","after-log"):
            by={r["metric"]:r for r in targeted_samples if r.get("timing")==timing}
            result={c["check"]:c for c in checks(targeted) if c.get("timing")==timing}
            def verdict(key):
                return {True:"通过",False:"失败",None:"—"}[result.get(key,{}).get("ok")]
            match=by.get("matched_merge_kill",{})
            lag=log_lag="—"
            if match:
                lag=f"{(match['signaled_ns']-match['observed_ns'])/1e6:.2f}"
                if match.get("completion_log"):
                    ts=datetime.fromisoformat(match["completion_log"].replace("Z","+00:00")).timestamp()
                    log_lag=f"{(match['signaled_ns']/1e9-ts)*1000:.2f}"
            temp=result.get("restart leaves no temporary dump paths",{}).get("inventory",{}).get("temporaries")
            print(f"| {timing} | {val(match,'server_pid')} / {val(match,'merge_pid')} | {lag} | {log_lag} | "
                  f"{short(by.get('restart_ms',{}),'value')} | "+" / ".join(verdict(k) for k in ("paused anchor listed","paused anchor resumes","anchor pages verify","external anchor fingerprint"))
                  +f" | {len(temp) if temp is not None else '—'} | {verdict('post-crash create snapshot and fork')} |",file=f)

with (h/"d-soak.md").open("w") as f:
    print("原 E14 在单循环依次执行操作。参数 concurrency=16 调整 launch 权重，fork 和 snapshot 也会增加实例。原始 CT-share-u 首段因活跃数超出目标，由驱动结束并留档。后续在自写入口只调整调度选择：集合为空时执行 launch，剩一个位置时暂不选 fork，已满时暂不选 launch、fork、snapshot。每种容器正式配置均按 40 分钟运行，源实例另计。检查与采样沿用原 E14，仅把已记录的操作计入错误率分母。\n",file=f)
    for p in sorted((b/"D").glob("E14*/*/r1")):
        profile=p.parent.name
        op=[r for r in file_rows(p/"samples.jsonl") if r["metric"]=="soak_op_ok"]
        total=Counter(r["op"] for r in op)
        bad=Counter(r["op"] for r in op if not r["value"])
        errors=sum(bad.values())
        obs=list(file_rows(p/"resources.jsonl"))
        duration=(op[-1]["ts_ns"]-op[0]["ts_ns"])/1e9 if len(op)>1 else 0
        kind="有活跃数上限" if (p/"e14-selection.json").is_file() else "原 E14 调度"
        print(f"### {profile}（{kind}）\n",file=f)
        if op:
            print(f"首末操作记录间隔 {duration:.1f} s，活跃计数范围 {min(r['live'] for r in op)}–"
                  f"{max(r['live'] for r in op)}。失败 {errors}/{len(op)}（{errors/len(op):.3%}）。"
                  f"各操作失败/总数为 "+ "、".join(f"{k} {bad[k]}/{n}" for k,n in sorted(total.items()))+"。\n",file=f)
        print("| 时间 UTC+8 | 最近操作后的活跃数 / server 跟踪数 | server RSS MiB / fd | ublk RSS MiB / fd | mounts / runc / netns / ublk | cache 条目 / linked | cache 表观 / 已分配 MiB | 可见合并目录 | 可用 GiB |",file=f)
        print("|---|---|---|---|---|---|---|---:|---:|",file=f)
        timestamps=[s["ts_ns"] for s in op]
        for r in obs:
            if "ts_ns" not in r: continue
            index=bisect_right(timestamps,r["ts_ns"])-1
            live=op[index]["live"] if index>=0 and not r.get("final") else "—"
            def field(k,scale):
                v=r.get(k)
                return f"{v/scale:.1f}" if isinstance(v,(float,int)) else "—"
            def proc(k):
                return "、".join(f"{(v.get('rss_kb') or 0)/1024:.1f} / {v.get('fds','—')}" for v in r.get(k,[])) or "—"
            numbers=[val(r,k) for k in ("sandbox_mounts","runc_containers","netns")]
            numbers.append(len(r["ublk_devices"]) if "ublk_devices" in r else "—")
            print(f"| {number(r['ts_ns'])} | {live} / {val(r,'server_tracked')} | {proc('server')} | {proc('ublk')} | "
                  +" / ".join(map(str,numbers))+f" | {val(r,'dump_cache_entries')} / {val(r,'dump_cache_linked')} | "
                  +f"{field('dump_cache_bytes',2**20)} / {field('dump_cache_allocated_bytes',2**20)} | "
                  +f"{val(r,'finished_merges_with_live_dirs')} | {field('state_free_bytes',2**30)} |",file=f)
        details=list(file_rows(p/"failure-detail.jsonl"))
        print(f"\n补充 API/工作集错误详情 {len(details)} 条，按检查记录 "
              f"{ntrue(checks(p))}。缓存表观大小用 du -sb，已分配大小用 du -s -B1。"
              f"可见合并目录还可能被其他有效 lease 持有。原始样本在 `{p.relative_to(b)}/`，退出码 {latest(p)}。\n",file=f)
        if profile=="FC" and errors:
            print("FC 的两笔 pause HTTP 500 对应同一次 fork 的两个子实例。两笔错误均为读取同一 managed 快照的 mem_image.json 时收到 ENOENT。第一笔出现在父实例删除前。见 P2-002、原轮 checks.jsonl 及 `H/fc-pause-timeline.jsonl`。\n",file=f)
        if profile=="CT-share-u" and p.parents[1].name=="E14-bound" and errors:
            print("第 1,612 项 fork 请求两个子实例，HTTP 201 的响应中一个成功、一个 restore 失败。测试工具在该返回路径抛出异常，已登记的成功子实例没有进入调度器 live 集合。5 分钟时最近 live / server 跟踪数为 14 / 15，第 10 分钟为 12 / 14，另有常驻源实例。逐条失败记录见 `H/soak-errors.jsonl`，配置和 CRIU 报错见 P2-003。\n",file=f)

    print("### 长稳期间缓存采样的峰值\n",file=f)
    print("容器轮沿用 dump_cache_mb 默认值 16,384 MiB，配置来源为 src/cfg.rs:164–168。下表对每种正式轮仅统计实际取得的 5 分钟及边界样本。磁盘大小来自整个目录；节点保留表设有 8 条上限，运行时采样数的是已完成且目录仍存在的合并结果。\n",file=f)
    print("| 正式轮 | 有缓存字节的样本数 | 条目峰值 | linked 峰值 | 表观峰值 MiB | 已分配峰值 MiB | 可见合并目录峰值 |\n|---|---:|---:|---:|---:|---:|---:|",file=f)
    for tag,mode in (("E14-bound","CT-share-u"),("E14","CT-runc-u"),("E14","FC")):
        observations=list(file_rows(b/"D"/tag/mode/"r1/resources.jsonl"))
        parts=[]
        for key in ("dump_cache_entries","dump_cache_linked","dump_cache_bytes","dump_cache_allocated_bytes","finished_merges_with_live_dirs"):
            vals=[r[key] for r in observations if isinstance(r.get(key),(float,int))]
            if not vals:parts.append("—")
            elif key.endswith("bytes"):parts.append(f"{max(vals)/2**20:.1f}")
            else:parts.append(str(max(vals)))
        n=sum(r.get("dump_cache_bytes") is not None for r in observations)
        print("| "+" | ".join([mode,str(n),*parts])+" |",file=f)

with (h/"f-merge.md").open("w") as f:
    print("| 配置/工况 | 检查通过/总数 | 逐页与指纹检查通过/总数（含预热） | 最大链深 | 合并 / 采纳 / MAX_DEPTH 全量日志 | 退出 |",file=f)
    print("|---|---:|---:|---:|---:|---:|",file=f)
    for p in sorted((b/"F").glob("*/*/r1")):
        ch=checks(p)
        sample=list(file_rows(p/"samples.jsonl"))
        depth=[r["value"] for r in sample if r["metric"]=="chain_depth" and r["ok"]]
        counts=Counter(r.get("fields",{}).get("message") for r in file_rows(p/"server.log"))
        key=("dump chain merged; later dumps build on it","later dumps build on the merged chain","dump chain is long; dumping everything")
        label=p.parents[1].name
        print(f"| {label} | {ntrue(ch)} | {ntrue(c for c in ch if 'verif' in c['check'] or 'fingerprint' in c['check'] or 'page check' in c['check'])} | "
              f"{max(depth) if depth else '—'} | "+" / ".join(str(counts[m]) for m in key)+f" | {latest(p)} |",file=f)
    p=b/"F/overlap/CT-share-u/r1"
    print("\n| 合并时的请求 | 发起前发现 merge-images / 尝试次数 | 请求开始后仍存活，且同沙箱完成 | 发起后仍确认合并存活 ms | 同一沙箱后续采纳的 now 值 | 请求后页校验 |",file=f)
    print("|---|---:|---:|---:|---|---:|",file=f)
    for target in ("snapshot","fork","pause"):
        obs=[r for r in file_rows(p/"samples.jsonl") if r.get("target")==target and r["metric"]=="merge_overlap_attempt"]
        ch=[c for c in checks(p) if c.get("target")==target and c["check"]=="descendant page check after overlapping capture"]
        hit=[r for r in obs if r.get("confirmed")]
        times="、".join(f"{(r['last_confirmed_alive_ns']-r['request_start_ns'])/1e6:.1f}" for r in hit)
        adopted=[str(e.get("now")) for r in hit for e in r.get("merge_events",[]) if
                 e.get("message")=="later dumps build on the merged chain" and e.get("container")=="aenv-"+r["sandbox"]]
        print(f"| {target} | {sum(bool(r['value']) for r in obs)}/{len(obs)} | {len(hit)}/{len(obs)} | "
              f"{times or '—'} | {', '.join(adopted) or '—'} | {ntrue(ch)} |",file=f)
    p=b/"F/kept-merges/CT-share-u/r1"
    print("\n| 独立链序号 | 仍可见的合并目录数 | cache 表观 MiB | cache 已分配 MiB |",file=f)
    print("|---:|---:|---:|---:|",file=f)
    for r in file_rows(p/"samples.jsonl"):
        if r["metric"]=="retained_merge_dirs":
            size=r.get("cache_bytes")
            allocated=r.get("cache_allocated")
            actual=f"{allocated/2**20:.1f}" if allocated is not None else "—"
            print(f"| {r['iteration']+1} | {r['value']} | {size/2**20:.1f} | {actual} |" if size is not None else f"| {r['iteration']+1} | {r['value']} | — |",file=f)
    for tag in ("kept-merges","kept-merges-small-ninth"):
        p=b/"F"/tag/"CT-share-u/r1"
        r=[x for x in file_rows(p/"samples.jsonl") if x["metric"]=="retained_merge_dirs"]
        if len(r)!=9:continue
        p8,p9=r[-2:]
        small=64 if tag=="kept-merges" else 16
        passed=any(c["check"]=="ninth merge evicts oldest directory" and c["ok"] for c in checks(p))
        actual=(p9["cache_allocated"]-p8["cache_allocated"])/2**20
        print(f"\n{tag} 的前八个工作集各为 128 MiB，第九个为 {small} MiB。"
              f"第九个完成且本轮实例均删除后，可见合并目录 {p8['value']} → {p9['value']}，"
              f"最旧目录消失的断言{'通过' if passed else '未通过'}，整个 cache 已分配字节 "
              f"{p8['cache_allocated']/2**20:.1f} → {p9['cache_allocated']/2**20:.1f} MiB"
              f"（{actual:+.1f} MiB）。cache 同时包含其他有效条目。",file=f)
        if p9.get("oldest_allocated_before") is not None:
            print(f"补测中第九次前，按最旧合并结果目录单独执行 du -s -B1，"
                  f"记录 {p9['oldest_allocated_before']/2**20:.1f} MiB。",file=f)
    print("\n| 工况 | 两个分支均逐页检查 | snapshot 后代 | fork 后代 | 对已保存指纹的检查 | 采纳时 now=0 / 1 / 其他 |\n|---|---:|---:|---:|---:|---|",file=f)
    for name in ("merge-correctness","small-cache","overlap"):
        p=b/"F"/name/"CT-share-u/r1"
        ch=checks(p)
        adoptions=Counter(r["fields"].get("now") for r in file_rows(p/"server.log")
                          if r.get("fields",{}).get("message")=="later dumps build on the merged chain")
        print("| "+name+" | "+" | ".join(ntrue(c for c in ch if c["check"]==k)
              for k in ("shared-ancestor sandbox verifies","snapshot descendant verifies","fork descendant verifies"))
              +" | "+ntrue(c for c in ch if "fingerprint" in c["check"])+" | "
              +f"{adoptions[0]} / {adoptions[1]} / {sum(adoptions.values())-adoptions[0]-adoptions[1]} |",file=f)
    for name in ("merge-correctness","small-cache"):
        raw = list(file_rows(b/"F"/name/"CT-share-u/r1/samples.jsonl"))
        cycles = [r for r in raw if r["metric"]=="merge_cycle"]
        apparent = [r["cache_apparent"]/2**20 for r in cycles if r.get("cache_apparent") is not None]
        used = [r["cache_allocated"]/2**20 for r in cycles if r.get("cache_allocated") is not None]
        if apparent and used:
            print(f"\n{name} 两个分支存活期间，每轮分支校验后的 cache 表观字节范围 "
                  f"{min(apparent):.1f}–{max(apparent):.1f} MiB，已分配 {min(used):.1f}–{max(used):.1f} MiB"
                  f"（{len(apparent)} / {len(used)} 次）。cache 目录含仍由活跃映射持有的镜像。",file=f)
    if (b/"F/lazy/suite.log").exists():
        print("\n| lazy 工况 | 实际工作集 MiB | 套件 PASS / FAIL | 去重合并失败日志 | raw image fd 日志 | 退出 |\n|---|---:|---:|---:|---:|---:|",file=f)
        for name,size in (("lazy",256),("lazy-small",64),("lazy-old",256)):
            p=b/"F"/name
            suite=(p/"suite.log").read_text(errors="replace").splitlines() if (p/"suite.log").exists() else []
            raw=(p/"multinode-chain-server.log").read_text(errors="replace").splitlines() if (p/"multinode-chain-server.log").exists() else []
            errors=set(l for l in raw if "failed to merge the dump chain" in l)
            print(f"| {name} | {size} | {sum(l.startswith('PASS ') for l in suite)} / {sum(l.startswith('FAIL ') for l in suite)} | {len(errors)} | {sum('Failed getting raw image fd' in l for l in errors)} | {latest(p)} |",file=f)
        print("\n调试器在新 CRIU 的 debug server 节点 B 记录 has_lazy_levels 返回点，按直接调用方计数。各 layout 的 CLI、节点日志和逐文件快照在对应的 F/lazy* 目录。\n",file=f)
        print("| 工况 | 直接调用方 | 返回 false | 返回 true |",file=f)
        print("|---|---|---:|---:|",file=f)
        for name in ("lazy","lazy-small"):
            observed=defaultdict(Counter)
            for log in (b/"F"/name).glob("lazy-values-*.log"):
                for line in log.read_text(errors="replace").splitlines():
                    match=re.search(r"caller=(.+?) returned=([01])$",line)
                    if match:observed[match[1]][match[2]]+=1
            if not observed:
                print(f"| {name} | 无函数返回观测 | — | — |",file=f)
            for caller,count in sorted(observed.items()):
                print(f"| {name} | `{caller}` | {count['0']} | {count['1']} |",file=f)
