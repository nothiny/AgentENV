"""Time matched retained snapshots of the same deterministic 512 MiB workload."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

sys.path.insert(0,"/src/scripts/benchmark")
import bench
from aenvbench import probe
from aenvbench.experiments import source_with_workset

def allocation(path):
    result=subprocess.run(["du","-s","-B1","--",str(path)],capture_output=True,text=True,check=True)
    return int(result.stdout.split()[0])

def exercise(ctx):
    server=ctx.server
    _,start=source_with_workset(ctx,512)
    sid=server.launch(start)["body"]["sandboxID"]
    root=Path(os.environ["AENV_HOME_PATH"])/"snapshot-store"
    last=int(os.environ.get("BENCH_ARCHIVE_LAST","1000"))
    if last not in (0,1000):
        raise ValueError("unsupported terminal write ratio")
    for index,ratio in enumerate((0,10,100,last)):
        changed=ctx.ws.ctl(sid,"write",ratio,9150+index)
        parsed=re.fullmatch(r"wrote (\d+)",changed["answer"])
        if not ctx.rec.check("archive write acknowledged",changed["ok"] and bool(parsed),permille=ratio):break
        signature=ctx.ws.ctl(sid,"fingerprint")
        before_bytes=probe.du_bytes(root)
        before_alloc=allocation(root)
        offset=server.log_offset()
        take=server.snapshot(sid)
        after_bytes=probe.du_bytes(root)
        after_alloc=allocation(root)
        events,_=server.log_events(offset)
        packs=[e["fields"] for e in events if e.get("fields",{}).get("message") in
               ("container snapshot dump archived","container snapshot dump chain layered")
               and e["fields"].get("container")=="aenv-"+sid]
        pack=packs[0] if len(packs)==1 else {}
        start_ns=time.monotonic_ns()
        kid=server.launch(take["body"]["snapshotID"])["body"]["sandboxID"]
        checked=ctx.ws.verify(kid)[0]
        verified_ms=(time.monotonic_ns()-start_ns)/1e6
        after=ctx.ws.ctl(kid,"fingerprint")
        ok=ctx.rec.check("retained child page and external fingerprint match",
                         checked and signature["ok"] and after["ok"] and
                         signature["answer"]==after["answer"] and signature["answer"].startswith("fingerprint "),
                         permille=ratio)
        record=dict(permille=ratio,pages=int(parsed[1]),ok=ok,snapshot_ms=take["ms"],launch_verify_ms=verified_ms,
                    apparent_delta=(after_bytes-before_bytes if before_bytes is not None and after_bytes is not None else None),
                    allocated_delta=after_alloc-before_alloc,pack_log_count=len(packs),
                    **{k:pack.get(k) for k in ("pack_ms","archive_bytes","levels","levels_packed","packed_bytes","chain_bytes","compression")})
        if "BENCH_ARCHIVE_LAST" in os.environ:
            record.update(capture_ordinal=index+1,writer=sid)
        with (server.dir/"retained-archives.jsonl").open("a") as out:print(json.dumps(record),file=out)
        server.delete(kid)

bench.ALL["E6"]=exercise
raise SystemExit(bench.main())
