"""Produce per-experiment statistics and claim evidence from the fresh run only."""
from collections import Counter, defaultdict
import csv
import json
import math
from pathlib import Path
import re
import sys

base = Path(sys.argv[1])
dest = base / "H"
offset = 8 * 3600
profiles = ["FC", "CT-runc-u", "CT-share-u"]
matrix = ["E1", "E3", "E4", "E6", "E9"]
rows = defaultdict(list)
loads = {}
checks = {}
status = {}
excluded = Counter()
sample_counts = defaultdict(Counter)


def read(path):
    if path.is_file():
        with path.open(errors="replace") as f:
            for line in f:
                try:
                    yield json.loads(line)
                except json.JSONDecodeError:
                    continue


def quant(a, q):
    if not a:
        return None
    a = sorted(a)
    pos = (len(a)-1)*q
    i = int(pos)
    return a[i] + (a[min(i+1, len(a)-1)]-a[i])*(pos-i)


def pct(a):
    if not a:
        return {"n": 0, "p50": None, "p90": None, "max": None}
    return {"n": len(a), "p50": quant(a,.5), "p90": quant(a,.9), "max": max(a)}


def md(a):
    return f"{quant(a,.5):.2f} / {quant(a,.9):.2f} / {max(a):.2f} ({len(a)})" if a else "无有效样本"


def values(tag, profile, metric, **filters):
    return [r["value"] for r in rows[tag, profile, metric] if
            all(r.get(k) == v for k, v in filters.items())]


for path in sorted((base / "E").glob("*/*/r*/samples.jsonl")):
    rd = path.parent
    tag, profile, rnd = rd.relative_to(base / "E").parts
    key = (tag, profile, rnd)
    loads[key] = json.loads((rd / "env.json").read_text())["uptime"]
    checks[key] = list(read(rd / "checks.jsonl"))
    status[key] = (rd / "exit-status").read_text().strip() if (rd / "exit-status").is_file() else "运行中"
    samples = list(read(path))
    no_pss = {(r.get("sandbox"),r.get("n"),r.get("state"))
              for r in samples if r["metric"]=="pss_mib" and r["value"]==0}
    failed_ids = {c.get("sandbox") for c in checks[key] if c["check"]=="launch verifies" and not c["ok"]}
    failed_captures = {(r.get("kind"),r.get("permille"),r.get("rep")) for r in samples
                       if r["metric"] in ("snapshot_api_ms","pause_api_ms","fork_api_ms") and not r["ok"]}
    for r in samples:
        sample_counts[key]["samples"]+=1
        sample_counts[key]["warmup"]+=int(bool(r.get("warmup")))
        sample_counts[key]["bad"]+=int(not bool(r.get("ok")))
        if not r.get("ok"):
            excluded[tag,profile,rnd,r["metric"],"raw ok=false"]+=1
        if r.get("warmup") or not r.get("ok") or not isinstance(r.get("value"), (float,int)):
            continue
        reason = None
        if r["metric"].endswith("_ms") and r["value"]<0:
            reason = "negative-duration"
        if profile=="FC" and r["metric"] in ("dump_top_mib","pause_dump_mib"):
            reason = "CRIU page images apply only to container profiles"
        if r["metric"] in ("pss_mib","rss_mib","private_mib","anon_mib","image_mapped_mib"):
            if (r.get("sandbox"),r.get("n"),r.get("state")) in no_pss:
                reason = "zero-PSS"
            elif r.get("sandbox") in failed_ids:
                reason = "sandbox verification failed"
        if (r.get("kind"),r.get("permille"),r.get("rep")) in failed_captures:
            reason = "capture API failed"
        if r["metric"] == "fork_all_ms" and any(
            c["check"] == "fork children verify" and c.get("n") == r.get("n") and not c["ok"]
            for c in checks[key]):
            reason = "fork child verification failed"
        if reason:
            excluded[tag,profile,rnd,r["metric"],reason]+=1
            continue
        rows[tag,profile,r["metric"]].append(r)


def groups():
    priority = ("n", "kind", "where", "state", "mode", "permille", "G", "shared_parent")
    for (tag,prof,metric), data in sorted(rows.items()):
        by=defaultdict(list)
        for r in data:
            params=tuple((k,r[k]) for k in priority if r.get(k) is not None)
            by[params].append(r["value"])
        for params, vals in by.items():
            yield (tag,prof,metric,dict(params),vals)


with (dest / "excluded-observations.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("workload","profile","round","metric","reason","rows"))
    w.writerows((*key,n) for key,n in sorted(excluded.items()))
with (dest / "percentiles.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("workload","profile","metric","parameters","n","p50","p90","max"))
    for tag,profile,metric,params,vals in groups():
        w.writerow((tag,profile,metric,json.dumps(params),*pct(vals).values()))

matched = defaultdict(lambda:defaultdict(list))
for tag,profile,metric,params,vals in groups():
    if tag in matrix:
        params.pop("shared_parent", None)
        matched[tag,metric,json.dumps(params, sort_keys=True)][profile].extend(vals)
with (dest/"matched-ratios.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("workload","metric","parameters","profile","baseline","n","baseline_n",
                "p50","baseline_p50","ratio_p50"))
    for (tag,metric,params),profiles_values in sorted(matched.items()):
        baseline=profiles_values.get("CT-runc-u",[])
        if not baseline:continue
        reference=quant(baseline,.5)
        for profile in ("FC","CT-share-u"):
            observed=profiles_values.get(profile,[])
            if not observed:continue
            median=quant(observed,.5)
            w.writerow((tag,metric,params,profile,"CT-runc-u",len(observed),len(baseline),
                        median,reference,median/reference if reference else None))
with (dest / "rounds.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("workload","profile","round","exit","checks","failures","uptime",
                "raw_samples","raw_warmup","raw_samples_ok_false"))
    for k in loads:
        w.writerow((*k,status[k],len(checks[k]),sum(not c["ok"] for c in checks[k]),loads[k],
                    *(sample_counts[k][field] for field in ("samples","warmup","bad"))))

three = [("E1","create_ready_ms",{}), ("E9","exec_ms",{}),
         ("E6","dump_top_mib", {"kind":"pause","permille":10}),
         ("E6","capture_ms", {"kind":"pause","permille":10}),
         ("E6","store_growth_mib",{"kind":"snapshot","permille":1000})]
for n in (1,8,32):
    three.extend([("E3","launch_all_ms",{"n":n}),("E3","pss_mib",{"n":n})])
for n in (1,4,16):
    three.extend([("E4","fork_ms",{"n":n}),("E4","fork_all_ms",{"n":n}),
                  ("E4","fork_frozen_ms",{"n":n})])
three.extend((None,metric,{}) for metric in ("pause_ms","resume_ms","pause_dump_mib","store_mib"))
with (dest / "performance.md").open("w") as f:
    print("| 工况 | 指标 | FC | CT-runc-u | CT-share-u |","|---|---|---:|---:|---:|",sep="\n",file=f)
    for tag,metric,filters in three:
        cells=[]
        for profile in profiles:
            t = tag or {"FC":"E5-fc","CT-runc-u":"E5-runc","CT-share-u":"E5-current"}[profile]
            cells.append(md(values(t,profile,metric,**filters)))
        args=" ".join(f"{k}={v}" for k,v in filters.items())
        print("|"," | ".join([str(tag or "E5")+" "+args,metric,*cells]),"|",file=f)

with (dest/"capture-by-write.md").open("w") as f:
    print("1 GiB 工作集，每个写入比例依次测快照、暂停和 fork；每个配置每轮重复 5 次，共 3 轮。下表单位为 ms 或 MiB，每格为 p50 / p90 / 最大值（有效样本数）。各次实际写入的页数未被原 E6 记录；其 verify 成功数在逐轮数据中。\n",file=f)
    print("| 配置写入 ‰ | 操作 | 指标 | FC | CT-runc-u | CT-share-u |\n|---:|---|---|---:|---:|---:|",file=f)
    for ratio in (0,10,100,1000):
        for kind,metric in (("pause","pause_api_ms"),("pause","dump_top_mib"),("pause","capture_ms"),
                            ("snapshot","snapshot_api_ms"),("snapshot","store_growth_mib"),("fork","fork_api_ms")):
            cells=(md(values("E6",p,metric,kind=kind,permille=ratio)) for p in profiles)
            print("| "+" | ".join((str(ratio),kind,metric,*cells))+" |",file=f)
    print("\nstore_growth_mib 取本次 snapshot 前后 snapshot-store 的 du -sb 差值，再删除本次快照。"
          "E6 的 pause_api_ms 为 pause 请求耗时，其 ok 字段还要求随后的 resume 成功。",file=f)

    print("\n| profile | pause 日志数 | 启用 pre-dump | 有共享父层 | pre_dump_ms |\n|---|---:|---:|---:|---|",file=f)
    for profile in ("CT-runc-u","CT-share-u"):
        paused=[]
        for path in sorted((base/"E/E6"/profile).glob("r*/server.log")):
            paused.extend(e["fields"] for e in read(path) if e.get("fields",{}).get("message")=="container paused")
        pre=[r["pre_dump_ms"] for r in paused if r.get("pre_dump") and r.get("pre_dump_ms",-1)>=0]
        print(f"| {profile} | {len(paused)} | {sum(r.get('pre_dump') is True for r in paused)} | "
              f"{sum(r.get('shared_parent') is True for r in paused)} | {md(pre)} |",file=f)
    print("\nE6 的 pause 顶层大小仅统计 criu/pages-*.img，预复制目录或父层不在其中。"
          "日志来源为对应轮次的 server.log，配置分支见 src/sandbox/container/mod.rs:1296。",file=f)

with (dest/"micro.md").open("w") as f:
    print("| 指标 | 位置 | FC | CT-runc-u | CT-share-u |\n|---|---|---:|---:|---:|",file=f)
    for metric in ("cpu_iters_per_s","syscall_ns","mmap_ns","fileio_seq_write_mib_s",
                   "fileio_seq_read_mib_s","fileio_rand_write_fsync_ops_s",
                   "madvise_shared_ns","madvise_private_ns"):
        where=("rootfs","tmp") if metric.startswith("fileio_") else (("host","sandbox") if metric in ("cpu_iters_per_s","syscall_ns","mmap_ns") else ("",))
        for location in where:
            filters={"where":location} if location else {}
            print("| "+metric+" | "+(location or "sandbox")+" | "+" | ".join(md(values("E9",p,metric,**filters)) for p in profiles)+" |",file=f)
    print("\nE9 的 host 项运行在开发容器内；这些 host 样本分别取自相应配置的轮次。每格为 p50 / p90 / 最大值（n）。",file=f)


def merge_counts(tag):
    path=base/"E"/tag/"CT-share-u/r1/server.log"
    counts=Counter()
    for event in read(path):
        msg=event.get("fields",{}).get("message","")
        if msg: counts[msg]+=1
    return counts

with (dest/"chain-depth.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("workload","depth","metric","n","p50","p90","max"))
    for tag in ("E5-current","E5-before","E5-old-criu"):
        depth = {r["iteration"]:r["value"] for r in rows[tag,"CT-share-u","chain_depth"]}
        for metric in ("pause_ms","resume_ms"):
            by=defaultdict(list)
            for r in rows[tag,"CT-share-u",metric]: by[depth.get(r["iteration"],"unknown")].append(r["value"])
            for d,a in sorted(by.items(),key=lambda kv:str(kv[0])):
                w.writerow((tag,d,metric,*pct(a).values()))

with (dest/"merge-messages.json").open("w") as f:
    json.dump({tag:{k:v for k,v in merge_counts(tag).items() if
                    "merge" in k or "dump chain is long" in k}
               for tag in ("E5-current","E5-before","E5-old-criu")}, f, indent=2)
