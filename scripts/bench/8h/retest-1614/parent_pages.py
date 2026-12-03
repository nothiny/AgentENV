"""Observe the shared footprint of 32 verified restores after a parent changes a known set of pages."""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import sys

sys.path.insert(0, "/src/scripts/benchmark")
import bench
from aenvbench import experiments, probe
from pss_entry import mapped_pages

def exercise(ctx):
    server = ctx.server
    ratio = int(os.environ["BENCH_PARENT_WRITE"])
    if ratio not in (0,10,100,250):
        raise ValueError("unexpected dirty-page ratio")
    source, s1 = experiments.source_with_workset(ctx,1024)
    writer = server.launch(s1)["body"]["sandboxID"]
    reply = ctx.ws.ctl(writer,"write",ratio,12123)
    count = re.fullmatch(r"wrote (\d+)",reply["answer"])
    if not ctx.rec.check("source acknowledged write",bool(count) and reply["ok"],permille=ratio):
        return
    signature = ctx.ws.ctl(writer,"fingerprint")
    valid = ctx.ws.verify(writer)[0] and signature["ok"] and signature["answer"].startswith("fingerprint ")
    if not ctx.rec.check("source verifies before capture",valid):
        return
    offset = server.log_offset()
    take = server.snapshot(writer)
    events,_ = server.log_events(offset)
    relevant = [e["fields"] for e in events if e.get("fields",{}).get("container")=="aenv-"+writer and
                e["fields"].get("message") in ("container captured for a snapshot","container snapshot dump chain layered")]
    # Keep the source and the writer alive for all 32 restored siblings in this series.
    kids = experiments.launch_batch(ctx,take["body"]["snapshotID"],32)
    def matches(sid):
        reply = ctx.ws.ctl(sid,"fingerprint")
        return reply["ok"] and reply["answer"]==signature["answer"]
    with ThreadPoolExecutor(max_workers=8) as pool:
        matched = list(pool.map(matches,kids))
    ctx.rec.check("all restored fingerprints match the offline signature",len(kids)==32 and all(matched),n=len(kids))
    with (server.dir/"parent-pages.jsonl").open("w") as out:
        for sid,match in zip(kids,matched):
            total,mapped,files = Counter(),Counter(),set()
            pids = probe.container_pids(sid)
            missed = []
            for pid in pids:
                try:
                    all_vma,image_vma,inodes = mapped_pages(pid)
                except OSError as err:
                    missed.append((pid,err.errno))
                    continue
                total.update(all_vma)
                mapped.update(image_vma)
                files.update(inodes)
            counters=Counter()
            log=Path(os.environ["AENV_HOME_PATH"])/"container/sandboxes"/sid/"criu/restore.log"
            if log.is_file():
                for line in log.open(errors="replace"):
                    for field,value in re.findall(r"\bnr_(mapped|overlaid|share_read):\s*(\d+)\b",line):
                        counters[field]+=int(value)
            print(json.dumps(dict(sandbox=sid,pids=pids,criu_page_counts=dict(counters),unreadable=missed,matched=match,
                                  total_kib=dict(total),image_kib=dict(mapped),files=sorted(files))),file=out)
    (server.dir/"parent-source.json").write_text(json.dumps(dict(source=source,writer=writer,permille=ratio,
        changed_pages=int(count[1]),signature=signature["answer"],snapshot_ms=take["ms"],events=relevant))+"\n")
    experiments.delete_all(server,kids)

bench.ALL["E3"] = exercise
raise SystemExit(bench.main())
