"""Show the current run, completed checks, resource sample, and unhandled error count."""
from pathlib import Path
from datetime import datetime
import json

b=Path('/var/tmp/i_yinzida/aenv-ct/state/bench/8h-2026-12-02-r1614')
print(datetime.now().isoformat(timespec="seconds"))
for ph in "BCDEFGHX":
    d=b/ph
    rc=d/"exit-status"
    if rc.is_file(): print(ph,rc.read_text().strip(),end="  ")
print()
for phase in "CDEFX":
    for p in sorted((b/phase).glob("*/*/r*/env.json")):
        parent=p.parent
        if (parent/"exit-status").is_file():continue
        def rows(file):
            if file.is_file():
                for l in file.open(errors="replace"):
                    try:yield json.loads(l)
                    except ValueError:continue
        samples=parent/"samples.jsonl"
        cnt=0; failures=0; live=None; high=0
        for x in rows(samples):
            cnt+=1
            if x["metric"]=="soak_op_ok":
                live=x.get("live",0)
                high=max(high,live)
                failures+=int(not x["value"])
        ch=list(rows(parent/"checks.jsonl"))
        obs=list(rows(parent/"resources.jsonl"))
        print(parent.relative_to(b),"samples",cnt,"checks-failed",sum(not c["ok"] for c in ch),"/",len(ch),"resources",len(obs))
        if live is not None:
            available=obs[-1].get("state_free_bytes") if obs else None
            print("live",live,"peak",high,"op-failed",failures,"free GiB",round(available/2**30) if available else None)
