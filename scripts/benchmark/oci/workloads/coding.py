"""Real coding-agent process tree: bash shell + pylsp language server + 8 test workers."""
import shlex
from . import WorkloadSpec

CODING_DAEMON_PY = r'''
"""Controller running a live pylsp server and 8 persistent pytest/Python workers."""
import hashlib
import json
import mmap
import os
from pathlib import Path
import socket
import subprocess
import sys
import threading

WORKSPACE = Path("/workspace")
MOD0 = WORKSPACE / "app_pkg" / "mod_00.py"
PAGE_SIZE = os.sysconf("SC_PAGE_SIZE")


class LspClient:
    def __init__(self):
        self.proc = subprocess.Popen(
            [sys.executable, "-m", "pylsp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=open("/root/probe/pylsp.err", "wb"),
        )
        self.next_id = 1
        self.version = 1

    def _send(self, msg: dict):
        body = json.dumps(msg).encode("utf-8")
        header = f"Content-Length: {len(body)}\r\n\r\n".encode("ascii")
        self.proc.stdin.write(header + body)
        self.proc.stdin.flush()

    def _recv_message(self) -> dict:
        headers = {}
        while True:
            line = self.proc.stdout.readline()
            if not line:
                raise RuntimeError("pylsp EOF")
            if line in (b"\r\n", b"\n"):
                break
            k, v = line.decode("ascii").split(":", 1)
            headers[k.strip().lower()] = v.strip()
        length = int(headers["content-length"])
        body = b""
        while len(body) < length:
            chunk = self.proc.stdout.read(length - len(body))
            if not chunk:
                raise RuntimeError("pylsp truncated body")
            body += chunk
        return json.loads(body.decode("utf-8"))

    def request(self, method: str, params: dict) -> dict:
        rid = self.next_id
        self.next_id += 1
        self._send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        while True:
            msg = self._recv_message()
            if msg.get("id") == rid:
                if "error" in msg:
                    raise RuntimeError(f"LSP error for {method}: {msg['error']}")
                return msg.get("result") or {}

    def notify(self, method: str, params: dict):
        self._send({"jsonrpc": "2.0", "method": method, "params": params})

    def initialize(self):
        self.request("initialize", {
            "processId": os.getpid(),
            "rootUri": WORKSPACE.as_uri(),
            "capabilities": {},
        })
        self.notify("initialized", {})
        for i in range(10):
            p = WORKSPACE / "app_pkg" / f"mod_{i:02d}.py"
            self.notify("textDocument/didOpen", {
                "textDocument": {
                    "uri": p.as_uri(),
                    "languageId": "python",
                    "version": self.version,
                    "text": p.read_text(),
                }
            })

    def update_mod0(self, new_text: str):
        self.version += 1
        self.notify("textDocument/didChange", {
            "textDocument": {"uri": MOD0.as_uri(), "version": self.version},
            "contentChanges": [{"text": new_text}],
        })

    def hover_compute00(self) -> str:
        lines = MOD0.read_text().splitlines()
        target_line = next(i for i, l in enumerate(lines) if l.startswith("def compute_00"))
        res = self.request("textDocument/hover", {
            "textDocument": {"uri": MOD0.as_uri()},
            "position": {"line": target_line, "character": 6},
        })
        return json.dumps(res)


def run_test_worker(idx: int, req_fd: int, rep_fd: int, mib: int):
    # Import pytest and workspace modules so each worker mirrors a warm test runner.
    sys.path.insert(0, str(WORKSPACE))
    import importlib
    import pytest  # noqa: F401
    mods = [importlib.import_module(f"app_pkg.mod_{j:02d}") for j in range(idx * 5, (idx + 1) * 5)]
    open_files = [(WORKSPACE / "app_pkg" / f"mod_{j:02d}.py").open("rb") for j in range(idx * 5, (idx + 1) * 5)]

    size = mib << 20
    buf = mmap.mmap(-1, size, flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS)
    block = os.urandom(1 << 20)
    for off in range(0, size, 1 << 20):
        buf[off:off + (1 << 20)] = block
        buf[off] = (buf[off] + idx) & 0xFF

    # Keep 3 resident helper threads per worker.
    gate = threading.Barrier(4)
    done = threading.Barrier(4)
    for _ in range(3):
        def _helper():
            while True:
                gate.wait()
                done.wait()
        threading.Thread(target=_helper, daemon=True).start()

    nonce = os.urandom(8).hex()
    req_f = os.fdopen(req_fd, "r", buffering=1)
    rep_f = os.fdopen(rep_fd, "w", buffering=1)
    rep_f.write(json.dumps({"ready": True, "pid": os.getpid()}) + "\n")
    rep_f.flush()

    for line in req_f:
        cmd = line.strip()
        if not cmd:
            continue
        if cmd == "MUTATE":
            for off in range(0, size, 100 * PAGE_SIZE):
                buf[off] ^= 1
        gate.wait()
        done.wait()
        # Verify open workspace handles and imported compute functions.
        check_sum = sum(getattr(m, f"compute_{idx * 5 + k:02d}")(3) for k, m in enumerate(mods))
        fd_bytes = sum(len(f.seek(0) or f.read()) for f in open_files)
        h = hashlib.sha256(memoryview(buf)).hexdigest()
        rep_f.write(json.dumps({
            "idx": idx,
            "nonce": nonce,
            "check_sum": check_sum,
            "fd_bytes": fd_bytes,
            "digest": h,
        }) + "\n")
        rep_f.flush()


def main():
    root = Path("/root/probe")
    volume = Path("/data")
    # Launch a persistent interactive-style shell + background subshell.
    subprocess.Popen(["bash", "-c", "exec -a agent-shell sleep infinity"],
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.Popen(["bash", "-c", "while true; do sleep 60; done"],
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    # Fork 8 persistent test workers (32 MiB each = 256 MiB working set).
    workers = []
    for idx in range(8):
        c2w_r, c2w_w = os.pipe()
        w2c_r, w2c_w = os.pipe()
        pid = os.fork()
        if pid == 0:
            os.close(c2w_w)
            os.close(w2c_r)
            for pw, pr in workers:
                pw.close()
                pr.close()
            try:
                run_test_worker(idx, c2w_r, w2c_w, 32)
            finally:
                os._exit(0)
        os.close(c2w_r)
        os.close(w2c_w)
        workers.append((os.fdopen(c2w_w, "w", buffering=1), os.fdopen(w2c_r, "r", buffering=1)))

    for _, rep_f in workers:
        info = json.loads(rep_f.readline())
        if not info.get("ready"):
            raise RuntimeError(f"worker failed: {info}")

    lsp = LspClient()
    lsp.initialize()
    # Warm up jedi/pylsp index before snapshotting.
    warm = lsp.hover_compute00()
    if "compute_00" not in warm:
        raise RuntimeError(f"pylsp warm hover failed: {warm}")

    nonce = os.urandom(16).hex()
    generation = 0
    markers = (root / "marker", volume / "marker")

    def write_mod0(gen: int):
        text = MOD0.read_text()
        lines = []
        for line in text.splitlines():
            if line.startswith("GENERATION = "):
                lines.append(f"GENERATION = {gen}")
            elif '"""Compute transformed value for module 00' in line:
                lines.append(f'    """Compute transformed value for module 00 gen={gen}."""')
            else:
                lines.append(line)
        new_text = "\n".join(lines) + "\n"
        with MOD0.open("w") as f:
            f.write(new_text)
            f.flush()
            os.fsync(f.fileno())
        return new_text

    # Normalize initial docstring with gen=0 and notify pylsp.
    lsp.update_mod0(write_mod0(0))

    def publish():
        for p in markers:
            with p.open("w") as f:
                f.write(str(generation))
                f.flush()
                os.fsync(f.fileno())

    publish()

    sock_path = root / "ctl.sock"
    sock_path.unlink(missing_ok=True)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(str(sock_path))
    srv.listen(16)
    (root / "ready").write_text(str(os.getpid()))

    while True:
        conn, _ = srv.accept()
        with conn:
            cmd = conn.recv(64).decode().strip()
            if cmd == "MUTATE":
                generation += 1
                new_text = write_mod0(generation)
                lsp.update_mod0(new_text)
                publish()
                for req_f, _ in workers:
                    req_f.write("MUTATE\n")
                    req_f.flush()
            else:
                for req_f, _ in workers:
                    req_f.write("CHECK\n")
                    req_f.flush()

            if any(p.read_text().strip() != str(generation) for p in markers):
                resp = {"error": "inconsistent filesystem markers"}
            else:
                hover = lsp.hover_compute00()
                expected_doc = f"gen={generation}"
                if expected_doc not in hover:
                    resp = {"error": f"pylsp hover missing {expected_doc!r}: {hover}"}
                else:
                    h = hashlib.sha256()
                    h.update(f"lsp:{expected_doc}\n".encode())
                    for _, rep_f in workers:
                        row = json.loads(rep_f.readline())
                        h.update(f"{row['idx']}:{row['nonce']}:{row['check_sum']}:{row['fd_bytes']}:{row['digest']}\n".encode())
                    resp = {
                        "nonce": nonce,
                        "generation": generation,
                        "digest": h.hexdigest(),
                        "lsp_ok": True,
                        "workers": len(workers),
                    }
            conn.sendall((json.dumps(resp) + "\n").encode())


if __name__ == "__main__":
    main()
'''

PROBE_CODING_PY = r'''
import json, socket, sys
cmd = "MUTATE\n" if sys.argv[1] == "1" else "CHECK\n"
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(120)
s.connect("/root/probe/ctl.sock")
s.sendall(cmd.encode())
buf = b""
while not buf.endswith(b"\n"):
    chunk = s.recv(4096)
    if not chunk:
        break
    buf += chunk
data = json.loads(buf.decode())
if "error" in data:
    raise SystemExit(data["error"])
print(json.dumps(data))
'''


def coding_workload() -> WorkloadSpec:
    def start_cmd() -> str:
        return f"""mkdir -p /root/probe
cat > /root/probe/coding_daemon.py <<'PYEOF'
{CODING_DAEMON_PY}
PYEOF
nohup python3 /root/probe/coding_daemon.py </dev/null >/root/probe/log 2>&1 &
for i in $(seq 1 1800); do
  test -s /root/probe/ready && test -S /root/probe/ctl.sock && exit 0
  sleep 0.1
done
tail -n 60 /root/probe/log /root/probe/pylsp.err >&2 || true
exit 1"""

    def probe_cmd(write: bool) -> str:
        flag = "1" if write else "0"
        return f"python3 -c {shlex.quote(PROBE_CODING_PY)} {flag}"

    return WorkloadSpec(
        name="W1-coding",
        category="real",
        description="bash + pylsp language server + 8 persistent Python/pytest workers",
        image_key="coding",
        cpu_count=4,
        memory_mb=4096,
        volume_mb=512,
        start_cmd=start_cmd,
        probe_cmd=probe_cmd,
    )
