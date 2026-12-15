"""Real Jupyter workload: jupyter-server + live ipykernel (ZMQ) + worker subprocesses."""
import shlex
from . import WorkloadSpec

JUPYTER_WORKER_PY = r'''
import hashlib
import mmap
import os
import sys

size = 64 << 20
buf = mmap.mmap(-1, size, flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS)
blk = os.urandom(1 << 20)
for off in range(0, size, 1 << 20):
    buf[off:off + (1 << 20)] = blk
nonce = os.urandom(8).hex()
sys.stdout.write("READY\n")
sys.stdout.flush()
for line in sys.stdin:
    cmd = line.strip()
    if not cmd:
        continue
    if cmd == "MUTATE":
        for off in range(0, size, 409600):
            buf[off] ^= 1
    sys.stdout.write(nonce + ":" + hashlib.sha256(memoryview(buf)).hexdigest() + "\n")
    sys.stdout.flush()
'''

JUPYTER_INIT_PY = r'''
"""Start a live ipykernel via jupyter-server REST API and initialize 512 MiB in-memory state."""
import json
import time
import urllib.request
import uuid
import websocket

TOKEN = "aenvbenchtoken"
BASE = "http://127.0.0.1:8888"

for _ in range(300):
    try:
        with urllib.request.urlopen(f"{BASE}/api/status?token={TOKEN}", timeout=2) as r:
            if r.status == 200:
                break
    except Exception:
        time.sleep(0.2)
else:
    raise SystemExit("jupyter-server failed to start")

req = urllib.request.Request(
    f"{BASE}/api/kernels?token={TOKEN}",
    data=json.dumps({"name": "python3"}).encode(),
    headers={"Content-Type": "application/json"},
    method="POST",
)
with urllib.request.urlopen(req, timeout=30) as r:
    kernel_id = json.loads(r.read())["id"]

INIT_CELL = """
import hashlib, json, os, subprocess, sys, threading
import numpy as np
from pathlib import Path

NONCE = os.urandom(16).hex()
GEN = 0
ARR = np.frombuffer(os.urandom(256 << 20), dtype=np.uint8).copy()

WORKERS = []
for _ in range(4):
    p = subprocess.Popen([sys.executable, "/root/probe/worker.py"],
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    assert p.stdout.readline().strip() == "READY"
    WORKERS.append(p)

BG_EV = threading.Event()
for _ in range(4):
    threading.Thread(target=BG_EV.wait, daemon=True).start()

def _publish():
    for path in (Path("/root/probe/marker"), Path("/data/marker")):
        with path.open("w") as f:
            f.write(str(GEN))
            f.flush()
            os.fsync(f.fileno())

_publish()

def bench_probe(mutate=False):
    global GEN
    if mutate:
        ARR[::409600] ^= 1
        GEN += 1
        _publish()
        cmd = "MUTATE\\n"
    else:
        cmd = "CHECK\\n"
    for path in (Path("/root/probe/marker"), Path("/data/marker")):
        if path.read_text().strip() != str(GEN):
            raise RuntimeError("inconsistent markers")
    h = hashlib.sha256()
    h.update(ARR.tobytes())
    for p in WORKERS:
        p.stdin.write(cmd)
        p.stdin.flush()
        h.update(p.stdout.readline().strip().encode())
    print(json.dumps({"nonce": NONCE, "generation": GEN, "digest": h.hexdigest(), "workers": len(WORKERS)}))

print("INIT_OK")
"""

ws = websocket.create_connection(f"ws://127.0.0.1:8888/api/kernels/{kernel_id}/channels?token={TOKEN}", timeout=120)
msg_id = uuid.uuid4().hex
ws.send(json.dumps({
    "header": {"msg_id": msg_id, "username": "bench", "session": uuid.uuid4().hex, "msg_type": "execute_request", "version": "5.3"},
    "parent_header": {},
    "metadata": {},
    "content": {"code": INIT_CELL, "silent": False, "store_history": False},
    "channel": "shell",
}))
saw_ok = False
while True:
    m = json.loads(ws.recv())
    if m.get("parent_header", {}).get("msg_id") != msg_id:
        continue
    mtype = m.get("msg_type")
    if mtype == "stream" and "INIT_OK" in m.get("content", {}).get("text", ""):
        saw_ok = True
    elif mtype == "error":
        raise SystemExit(f"kernel init error: {m['content']}")
    elif mtype == "status" and m.get("content", {}).get("execution_state") == "idle" and saw_ok:
        break
ws.close()
open("/root/probe/kernel_id", "w").write(kernel_id)
'''

JUPYTER_PROBE_PY = r'''
import json, sys, uuid, websocket

TOKEN = "aenvbenchtoken"
mutate = sys.argv[1] == "1"
kernel_id = open("/root/probe/kernel_id").read().strip()

ws = websocket.create_connection(
    f"ws://127.0.0.1:8888/api/kernels/{kernel_id}/channels?token={TOKEN}", timeout=120
)
msg_id = uuid.uuid4().hex
ws.send(json.dumps({
    "header": {"msg_id": msg_id, "username": "bench", "session": uuid.uuid4().hex, "msg_type": "execute_request", "version": "5.3"},
    "parent_header": {},
    "metadata": {},
    "content": {"code": f"bench_probe(mutate={mutate!r})", "silent": False, "store_history": False},
    "channel": "shell",
}))
out_chunks = []
done = False
while not done:
    m = json.loads(ws.recv())
    if m.get("parent_header", {}).get("msg_id") != msg_id:
        continue
    mtype = m.get("msg_type")
    if mtype == "stream":
        out_chunks.append(m.get("content", {}).get("text", ""))
    elif mtype == "error":
        ws.close()
        raise SystemExit(f"kernel probe error: {m['content']}")
    elif mtype == "execute_reply":
        if m.get("content", {}).get("status") != "ok":
            ws.close()
            raise SystemExit(f"execute_reply not ok: {m['content']}")
        done = True
ws.close()
print("".join(out_chunks).strip())
'''


def jupyter_workload() -> WorkloadSpec:
    def start_cmd() -> str:
        return f"""mkdir -p /root/probe /root/nb
cat > /root/probe/worker.py <<'PYEOF'
{JUPYTER_WORKER_PY}
PYEOF
cat > /root/probe/init_jupyter.py <<'PYEOF'
{JUPYTER_INIT_PY}
PYEOF
nohup bash -c 'exec -a agent-shell sleep infinity' </dev/null >/dev/null 2>&1 &
nohup jupyter server --ServerApp.token=aenvbenchtoken --ServerApp.ip=127.0.0.1 --ServerApp.port=8888 --ServerApp.root_dir=/root/nb --no-browser --allow-root </dev/null >/root/probe/jupyter.log 2>&1 &
python3 /root/probe/init_jupyter.py"""

    def probe_cmd(write: bool) -> str:
        flag = "1" if write else "0"
        return f"python3 -c {shlex.quote(JUPYTER_PROBE_PY)} {flag}"

    return WorkloadSpec(
        name="W2-jupyter",
        category="real",
        description="jupyter-server + live ipykernel (ZMQ + 256 MiB NumPy) + 4 helper workers (512 MiB total)",
        image_key="jupyter",
        cpu_count=4,
        memory_mb=4096,
        volume_mb=512,
        start_cmd=start_cmd,
        probe_cmd=probe_cmd,
    )
