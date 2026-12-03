"""Make an offline-converted seed for an independent RL retry."""
import json
import os
from pathlib import Path
import sys
sys.path.insert(0,"/src/scripts/benchmark")
import bench
import rl_cache as cache

out=Path(sys.argv[sys.argv.index("--out")+1])
cache.private_home()
identity=cache.verified_layout()
(out/"verified-image.json").write_text(json.dumps(identity))
real=Path("/state/home/deps")
version="v0.11.5"
if not (real/"regctl"/version/"regctl").is_file():raise RuntimeError("base regctl is missing")
deps=cache.BASE/"work/seed-deps"
deps.mkdir(exist_ok=True)
for directory in real.iterdir():
    if directory.name!="regctl":
        link=deps/directory.name
        if not link.is_symlink():link.symlink_to(directory)
shim=deps/"regctl"/version/"regctl"
shim.parent.mkdir(parents=True,exist_ok=True)
if not shim.is_symlink():shim.symlink_to(Path(__file__).with_name("image-cache-regctl.sh"))
os.environ["AENV_DEPS_PATH"]=str(deps)
os.environ["BENCH_OCI_SETUP_LOG"]=str(out/"source-substitution.txt")
def prepare(ctx):
    response=ctx.server.create("docker.io/library/python:3.12",memory_mb=4096)
    sid=response["body"]["sandboxID"]
    py=ctx.server.exec(sid,"python3 -V")
    ctx.rec.check("pinned Python image starts",py["code"]==0 and "Python 3.12" in py["stdout"],
                  python=py["stdout"].strip(),manifest=cache.DIGEST)
    ctx.server.delete(sid)
bench.ALL["E1"]=prepare
status=bench.main()
if status==0:cache.save(out)
raise SystemExit(status)
