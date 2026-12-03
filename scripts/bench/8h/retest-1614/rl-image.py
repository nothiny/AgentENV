"""Summarize first image and launch log intervals, without reading credentials."""
from datetime import datetime
import csv
import json
from pathlib import Path
import sys

root=Path(sys.argv[1]);out=root/"H"
data=[]
alerts=[]
collections=(("此前",root.parent/"rl-2026-12-02/main"),("本轮",root/"E"),("附录",root/"X"))
for label,folder in collections:
    for test in (("e12-first","e12-cold","e12-ready-cache","e12-b2-ready-cache","e12-b2-cold","e12-b2-first") if label=="附录" else ("E11","E13","E11-cached","E13-cached")):
        for log in sorted((folder/test).glob("*/r1/server.log")):
            first=copy=resolved=ready=None
            with log.open(errors="replace") as f:
                for line in f:
                    try:event=json.loads(line)
                    except ValueError:continue
                    message=event.get("fields",{}).get("message","")
                    stamp=datetime.fromisoformat(event["timestamp"].replace("Z","+00:00")).timestamp()
                    fields=event.get("fields",{})
                    if message in ("regctl image copy made no progress; killing it","regctl image copy failed before needed layer was ready; retrying"):
                        alerts.append((label,test,log.parents[1].name,event["timestamp"],message,
                                       fields.get("stalled_secs"),fields.get("attempt"),str(log.relative_to(root.parent))))
                    if first is None:first=stamp
                    if copy is None and "starting background image copy" in message:copy=stamp
                    if resolved is None and message=="image resolved to overlaybd config":resolved=stamp
                    if message=="sandbox launch completed":
                        ready=stamp
                        break
            def diff(a,b):
                return b-a if a is not None and b is not None and b>=a else None
            data.append(dict(period=label,test=test,profile=log.parents[1].name,
                             first_log_to_copy_s=diff(first,copy),copy_notice_to_resolved_s=diff(copy,resolved),
                             resolved_to_first_completed_s=diff(resolved,ready),first_log_to_first_completed_s=diff(first,ready),
                             raw=str(log.relative_to(root.parent))))
with (out/"rl-image-stages.csv").open("w") as f:
    w=csv.DictWriter(f,fieldnames=("period","test","profile","first_log_to_copy_s","copy_notice_to_resolved_s",
                                   "resolved_to_first_completed_s","first_log_to_first_completed_s","raw"))
    w.writeheader();w.writerows(data)
for file,is_x in (("rl-image-stages.md",False),("rl-image-extra.md",True)):
    with (out/file).open("w") as f:
        rows=[r for r in data if (r["period"]=="附录")==is_x]
        if not rows:continue
        print("首次启动时的镜像日志按时间戳对齐。单位为秒，缺少对应消息时留空。后台复制通知至解析完成的间隔包含等待以及该区间内的其他操作，不能直接当作 regctl 的 CPU 时间。\n",file=f)
        print("| 数据 | 工况 | profile | 首条日志至后台复制通知 | 复制通知至镜像解析完成 | 解析完成至首次启动完成 | 首条日志至首次启动完成 |\n|---|---|---|---:|---:|---:|---:|",file=f)
        for r in rows:
            measures=[r[k] for k in ("first_log_to_copy_s","copy_notice_to_resolved_s","resolved_to_first_completed_s",
                                     "first_log_to_first_completed_s")]
            print("| "+" | ".join([r["period"],r["test"],r["profile"],*["—" if x is None else f"{x:.2f}" for x in measures]])+" |",file=f)
        print("\n对应文件见 `H/rl-image-stages.csv`，起点是服务首条日志，区别于 API 客户端的开始计时。",file=f)
with (out/"rl-copy-alerts.csv").open("w") as f:
    w=csv.writer(f);w.writerow(("period","test","profile","utc","message","stalled_secs","attempt","raw"));w.writerows(alerts)
for file,scope in (("rl-image-stages.md","本轮"),("rl-image-extra.md","附录")):
    warnings=[r for r in alerts if r[0]==scope]
    if warnings:
        with (out/file).open("a") as f:
            print("\n| 首次启动完成或退出前的复制告警 | profile | UTC 时间 | stalled_secs | 服务端记录的尝试序号 |\n|---|---|---|---:|---:|",file=f)
            for _,test,profile,stamp,message,stalled,attempt,_ in warnings:
                label="无进度，终止复制进程" if stalled is not None else "所需层未就绪，重试复制"
                print(f"| {test} {label} | {profile} | {stamp} | {stalled if stalled is not None else '—'} | {attempt if attempt is not None else '—'} |",file=f)
            print("\n告警的原始英文消息及对应文件见 `H/rl-copy-alerts.csv`。",file=f)
observations={}
live=out/"rl-copy-live.jsonl"
if live.is_file():
    for line in live.open():
        try:row=json.loads(line)
        except ValueError:continue
        for proc in row["copies"]:
            key=(row["raw"],proc["pid"],proc["start_ticks"])
            observations.setdefault(key,[]).append((row["epoch_ns"],row["ticks_per_s"],proc))
    with (out/"rl-image-stages.md").open("a") as f:
        if observations:
            print("\n附加进程采样从 E11 的 FC 第一轮进行中开始，约每 8 s 查看该轮已记录 server 的直接 regctl image copy 子进程。PID 与启动 tick 共同确定进程，各列为首次至末次观测的跨度或差值；跨度是实际进程寿命的下界。\n",file=f)
            print("| 工况 | regctl PID | 观测数 | 观测跨度 s | CPU s | rchar 增量 MiB | wchar 增量 MiB | 块设备写入增量 MiB |\n|---|---:|---:|---:|---:|---:|---:|---:|",file=f)
            for (folder,pid,_),items in sorted(observations.items()):
                t,ticks,a=items[0]
                z,_,b=items[-1]
                vals=[f"{(z-t)/1e9:.1f}",f"{(b['cpu_ticks']-a['cpu_ticks'])/ticks:.2f}"]
                for field in ("rchar","wchar","write_bytes"):
                    vals.append(f"{(b[field]-a[field])/2**20:.2f}" if field in a and field in b else "—")
                print("| "+" | ".join([folder,str(pid),str(len(items)),*vals])+" |",file=f)
            print("\n进程原始观测位于 `H/rl-copy-live.jsonl`。CPU 与 I/O 在采样间隔之外的活动没有计入。",file=f)
