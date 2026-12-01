"""The guest programs (guest/*.c), built once and uploaded into sandboxes."""

import subprocess
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent / "guest"
REMOTE_DIR = "/root/bench"
WS_DIR = "/root/bench/ws"


def build(out_dir):
    """Static binaries of the guest programs in out_dir; returns their paths."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    built = {}
    for name in ("workset", "micro"):
        binary = out_dir / name
        source = HERE / f"{name}.c"
        if not binary.exists() or binary.stat().st_mtime < source.stat().st_mtime:
            subprocess.run(["gcc", "-O2", "-Wall", "-Wextra", "-Werror", "-static", "-o",
                            str(binary), str(source)], check=True)
        built[name] = binary
    return built


class Workset:
    """The workset program in one sandbox; its state follows forks and restores."""

    def __init__(self, server, binaries):
        self.server, self.bin = server, binaries

    def install(self, sandbox_id):
        self.server.exec(sandbox_id, f"mkdir -p {WS_DIR}", user="root")
        self.server.upload(sandbox_id, self.bin["workset"], f"{REMOTE_DIR}/workset")
        self.server.upload(sandbox_id, self.bin["micro"], f"{REMOTE_DIR}/micro")
        self.server.exec(sandbox_id, f"chmod 755 {REMOTE_DIR}/workset {REMOTE_DIR}/micro",
                         user="root")

    def start(self, sandbox_id, mib):
        self.install(sandbox_id)
        r = self.server.exec(
            sandbox_id,
            f"rm -f {WS_DIR}/pid; nohup {REMOTE_DIR}/workset serve {WS_DIR} {mib} "
            f"</dev/null >/dev/null 2>&1 & "
            f"for i in $(seq 1 600); do [ -s {WS_DIR}/pid ] && exit 0; sleep 0.1; done; exit 1",
            user="root", timeout=180)
        if r["code"] != 0:
            raise RuntimeError(f"workset did not start in {sandbox_id}: {r['stderr'][:200]}")
        # Filling MIB MiB happens before the pid is written.
        return self.ctl(sandbox_id, "pages")

    def ctl(self, sandbox_id, *command, timeout=600):
        r = self.server.exec(sandbox_id, f"{REMOTE_DIR}/workset ctl {WS_DIR} " + " ".join(
            str(c) for c in command), user="root", timeout=timeout)
        answer = r["stdout"].strip()
        return {"answer": answer, "ok": r["code"] == 0, "ms": r["ms"], "stderr": r["stderr"][-300:]}

    def verify(self, sandbox_id):
        r = self.ctl(sandbox_id, "verify")
        return r["ok"] and r["answer"].startswith("ok "), r

    def micro(self, sandbox_id, *args, timeout=600):
        import json
        r = self.server.exec(sandbox_id, f"{REMOTE_DIR}/micro " + " ".join(str(a) for a in args),
                             user="root", timeout=timeout)
        try:
            return json.loads(r["stdout"].strip().splitlines()[-1])
        except (ValueError, IndexError):
            return {"error": (r["stdout"] + r["stderr"])[-300:]}


def wait_until(predicate, timeout=60, step=0.2):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(step)
    return False
