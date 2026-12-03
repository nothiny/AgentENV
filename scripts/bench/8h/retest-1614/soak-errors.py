"""Associate every failed E14 operation with nearby server diagnostics and resource samples."""
from datetime import datetime
from pathlib import Path
import json
import sys

b=Path(sys.argv[1])
def rows(p):
    if p.is_file():
        for line in p.open(errors="replace"):
            try:yield json.loads(line)
            except ValueError:continue

with (b/"H/soak-errors.jsonl").open("w") as out:
    for rd in sorted((b/"D").glob("E14*/*/r1")):
        failed=[r for r in rows(rd/"samples.jsonl") if r["metric"]=="soak_op_ok" and not r["value"]]
        if not failed:continue
        evidence=[dict(raw=str(rd.relative_to(b)), sample=r["sample"],ts_ns=r["ts_ns"],
                       op=r["op"],live=r["live"],checks=[],command_errors=[],server=[]) for r in failed]
        for filename,key in (("checks.jsonl","checks"),("failure-detail.jsonl","command_errors")):
            for r in rows(rd/filename):
                if key=="checks" and r.get("ok"):continue
                if not r.get("ts_ns"):continue
                nearest=min(evidence,key=lambda f:abs(f["ts_ns"]-r["ts_ns"]))
                if abs(nearest["ts_ns"]-r["ts_ns"]) <= 2e9:
                    nearest[key].append({k:r[k] for k in ("check","operation","error","sandbox","http","code","answer","stderr") if k in r})
        for e in rows(rd/"server.log"):
            if e.get("level") not in ("WARN","ERROR"):continue
            try:t=datetime.fromisoformat(e["timestamp"].replace("Z","+00:00")).timestamp()*1e9
            except (ValueError,KeyError):continue
            nearest=min(evidence,key=lambda f:abs(f["ts_ns"]-t))
            if abs(nearest["ts_ns"]-t)>1e9:continue
            fields=dict(e.get("fields",{}))
            for span in e.get("spans") or []:
                for k,v in span.items():fields.setdefault(k,v)
            selected={k:fields.get(k) for k in ("message","error","container","sandbox_id","source_sandbox_id") if k in fields}
            nearest["server"].append({"timestamp":e["timestamp"],"delta_ms":round((t-nearest["ts_ns"])/1e6,3),**selected})
        for event in evidence:
            print(json.dumps(event,ensure_ascii=False),file=out)
