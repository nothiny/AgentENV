"""Prepare and reuse a private, closed cache containing the exact sample-calc image."""
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import time

BASE=Path("/state/bench/8h-2026-12-02-r1614")
CACHE=BASE/"work/rl-seed"
LAYOUT=BASE/"E/rl-input/python-oci"
DIGEST="sha256:44085b551578963fb7c40f6ed85800e374e9841ba873dfc7855ed2e7ba62fbff"
HOME=Path("/state/home")

def private_home():
    if os.environ.get("AENV_HOME_PATH")!=str(HOME):
        raise RuntimeError("unexpected test home")
    line=next((l for l in Path("/proc/self/mountinfo").read_text().splitlines() if l.split()[4]==str(HOME)),"")
    mountroot=line.split()[3] if line else ""
    if "/state/bench/8h-2026-12-02-r1614/work/.work." not in mountroot or not mountroot.endswith("/home"):
        raise RuntimeError("private bench home mount not found")

def verified_layout():
    index=json.loads((LAYOUT/"index.json").read_text())
    selected=[d for d in index["manifests"] if d["digest"]==DIGEST]
    if len(selected)!=1:raise ValueError("selected index digest does not match official E11")
    def blob(d):
        algorithm,hexhash=d["digest"].split(":")
        path=LAYOUT/"blobs"/algorithm/hexhash
        if algorithm!="sha256" or len(hexhash)!=64 or path.stat().st_size!=d["size"]:
            raise ValueError("invalid OCI descriptor")
        digest=sha256()
        with path.open("rb") as f:
            while chunk:=f.read(1<<20):digest.update(chunk)
        if digest.hexdigest()!=hexhash:raise ValueError("blob digest mismatch")
        return path
    manifest=json.loads(blob(selected[0]).read_text())
    config=json.loads(blob(manifest["config"]).read_text())
    if (config["os"],config["architecture"])!=("linux","amd64"):raise ValueError("unexpected platform")
    for descriptor in manifest["layers"]:blob(descriptor)
    return {"manifest":DIGEST,"config":manifest["config"]["digest"],"layers":len(manifest["layers"]),
            "compressed_layer_bytes":sum(d["size"] for d in manifest["layers"])}

def save(out):
    if (CACHE/"ready.json").exists():return
    private_home()
    matched=False
    with (out/"server.log").open() as log:
        for line in log:
            f=json.loads(line).get("fields",{})
            if f.get("message")=="image resolved to overlaybd config" and f.get("manifest_digest")==DIGEST:
                matched=True;break
    if not matched:return
    CACHE.mkdir(exist_ok=True)
    target=CACHE/"image-cache"
    if target.exists():raise RuntimeError("previous unpublished cache requires inspection")
    subprocess.run(["cp","-a","--reflink=auto","--",str(HOME/"image-cache"),str(target)],check=True)
    (CACHE/"ready.json").write_text(json.dumps({"source":str(out),"digest":DIGEST,"epoch_ns":time.time_ns()}))
    (BASE/"H/rl-seed-source.json").write_bytes((CACHE/"ready.json").read_bytes())

def use_seed(out):
    private_home()
    source=json.loads((CACHE/"ready.json").read_text())
    if source["digest"]!=DIGEST:raise ValueError("seed digest changed")
    dest=HOME/"image-cache"
    if dest.exists():raise RuntimeError("requested private empty cache already present")
    subprocess.run(["cp","-a","--reflink=auto","--",str(CACHE/"image-cache"),str(dest)],check=True)
    (out/"rl-seed-source.json").write_text(json.dumps(source))
