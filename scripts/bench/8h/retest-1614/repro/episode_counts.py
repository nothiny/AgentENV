"""Drive the original E13 accounting with a transient service-unavailable result at every reset."""
import json
from pathlib import Path
import sys
import tempfile
import time
from unittest.mock import Mock, patch

sys.path.insert(0,"/src/scripts/benchmark")
import bench
from aenvbench import rl

class Unavailable:
    def __init__(self,*args,**kwargs):
        self.calls=[]

    def __enter__(self):
        return self

    def __exit__(self,*args):
        pass

    def unavailable(self, kind):
        self.calls.append(kind)
        time.sleep(.02)
        return {"status":503}

    def create(self,*args,**kwargs):
        return self.unavailable("create")

    def launch(self,*args,**kwargs):
        return self.unavailable("launch")

root=Path("/state/bench/8h-2026-12-02-r1614/X/e13-accounting")
trial=int(sys.argv[1])
if trial not in (1,2,3):raise SystemExit(2)
out=root/f"r{trial}"
try:
    out.mkdir(exist_ok=False)
except FileExistsError:
    out=Path(tempfile.mkdtemp(prefix=f"replay-r{trial}-",dir=root))
server=Unavailable()
task={"task_id":"fixture","image":"already-prepared","trajectories":[[]]}
with patch.object(bench,"Server",return_value=server),patch.object(bench,"Sampler",return_value=Mock()), \
     patch.object(bench.guest,"build",return_value={}),patch.object(bench.probe,"node_sample",return_value={}), \
     patch.object(bench.Recorder,"write_env",return_value=None),patch.object(rl,"prepare",return_value=("snapshot","sandbox",0)), \
     patch.object(rl,"load_tasks",return_value=[task]):
    rc=bench.main(["--exp","E13","--out",str(out),"--profile","CT-share-u","--round",str(trial),"--samples","3","--tasks","fixture"])
samples=[json.loads(line) for line in (out/"samples.jsonl").open()]
result=dict(trial=trial,benchmark_exit=rc,simulated_status=503,reset_calls=server.calls,
            failed_resets=sum(r["metric"]=="reset_ms" and not r["ok"] for r in samples),
            episodes_recorded=sum(r["metric"]=="episode_s" for r in samples),
            checks=sum(1 for _ in (out/"checks.jsonl").open()),
            throughput=[{k:r[k] for k in ("mode","value","ok")} for r in samples if r["metric"]=="episodes_per_h"])
(out/"observed.json").write_text(json.dumps(result)+"\n")
print(json.dumps(result))
