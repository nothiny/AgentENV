"""Resume the interrupted private fault round using its recorded mount namespace."""
import json
import os
from pathlib import Path
import sys
import time

b=Path("/state/bench/8h-2026-12-02-r1614")
crash=b/"C/crash"
work=b/"work/.work.OMcs60"
out=crash/"recovery"
out.mkdir(exist_ok=True)
owners=json.loads((crash/"namespace-owners.json").read_text())
selected=next(row for row in owners if row["comm"]=="uvm-ublk-daemon" and row["mark"])
proc=Path("/proc")/str(selected["pid"])
mnt=os.open(proc/"ns/mnt",os.O_RDONLY)
assert f"mnt:[{os.fstat(mnt).st_ino}]"==selected["namespace"]!=selected["base_ns"]
assert (proc/"stat").read_text().rsplit(")",1)[1].split()[19]==selected["start"]
os.setns(mnt,os.CLONE_NEWNS)
os.close(mnt)
assert os.path.samefile("/state/home",work/"home")
assert os.path.samefile("/run/yzd-aenv-ct",work/"run")
assert os.path.samefile("/tmp",work/"tmp")
os.environ.update(AENV_HOME_PATH="/state/home",AENV_RUNTIME_PATH="/run/yzd-aenv-ct",
                  XDG_CONFIG_HOME=str(work/"config"),TMPDIR="/tmp",
                  BENCH_SERVER="/target/debug/server",BENCH_CLI="/target/debug/aenv",
                  BENCH_UBLK="/target/debug/uvm-ublk-daemon",BENCH_WORK_ROOT=str(b/"work"))
sys.path.insert(0,"/src/scripts/benchmark")
from aenvbench.server import Server
from aenvbench.profiles import get
from aenvbench.guest import Workset

with (out/"events.jsonl").open("a") as log:
    def record(op,**fields):
        print(json.dumps({"time":time.time(),"op":op,**fields}),file=log,flush=True)
    server=Server(get("CT-share-u"),out)
    with server:
        record("healthy",pid=server.pid)
        ws=Workset(server,{})
        reply=server.request("GET","/v2/sandboxes?state=paused",timeout=10)
        rows=reply["body"] if isinstance(reply["body"],list) else []
        ids=[r["sandboxID"] for r in rows if isinstance(r,dict) and "sandboxID" in r]
        record("paused",http=reply["status"],ids=ids)
        for sid in ids:
            r=server.resume(sid,check=False)
            record("resume",id=sid,http=r["status"])
            if r["status"]//100==2:
                ok,v=ws.verify(sid)
                record("verify",id=sid,ok=ok,answer=v["answer"])
            r=server.delete(sid)
            record("delete",id=sid,http=r["status"])
    record("stopped")
