"""Observe only image-copy children of the verified run's recorded RL server PID."""
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import time

base=Path("/state/bench/8h-2026-12-02-r1614")
deadline=int((base/"deadline.epoch").read_text())
outfile=base/"H/rl-copy-live.jsonl"
def io_counts(pid):
    try:
        result={}
        for line in Path(f"/proc/{pid}/io").read_text().splitlines():
            key, value=line.split(":")
            if key in ("read_bytes","write_bytes","rchar","wchar"):result[key]=int(value)
        return result
    except (OSError,ValueError):return {}
def sample(rd):
    samples=rd/"resources.jsonl"
    if not samples.is_file():return
    try:
        with samples.open("rb") as f:
            f.seek(max(0,samples.stat().st_size-24000))
            items=f.readlines()
        latest=json.loads(items[-1])
    except (ValueError,IndexError):return
    for server in latest.get("server",[]):
        pid=server["pid"]
        proc=Path("/proc")/str(pid)
        try:env=(proc/"environ").read_bytes().split(b"\0")
        except OSError:continue
        if b"AENV_8H_RUN=r1614" not in env or os.fsencode("AENV_CONFIG_PATH="+str(rd/"server.toml")) not in env:continue
        children=set()
        for p in (proc/"task").glob("*/children"):
            try:children.update(map(int,p.read_text().split()))
            except OSError:continue
        copies=[]
        for child in sorted(children):
            try:
                cp=Path(f"/proc/{child}")
                args=(cp/"cmdline").read_bytes().split(b"\0")
                if Path(os.fsdecode(args[0])).name!="regctl" or not any(args[i:i+2]==[b"image",b"copy"] for i in range(1,len(args)-1)):
                    continue
                stat=(cp/"stat").read_text().rsplit(")",1)[1].split()
                copies.append(dict(pid=child,start_ticks=int(stat[19]),cpu_ticks=int(stat[11])+int(stat[12]),
                                   state=stat[0],**io_counts(child)))
            except (OSError,ValueError,IndexError):
                continue
        with outfile.open("a") as f:
            print(json.dumps(dict(epoch_ns=time.time_ns(),utc=datetime.now(timezone.utc).isoformat(),
                                  raw=str(rd.relative_to(base)),server=pid,ticks_per_s=os.sysconf("SC_CLK_TCK"),
                                  copies=copies)),file=f)
while not (base/"E/exit-status").exists() and time.time()<deadline-360:
    for rd in sorted((base/"E").glob("E1[13]/*/r1")):
        if not (rd/"exit-status").exists():sample(rd)
    time.sleep(8)
