"""Signal the identified test processes inside this run if its time limit is reached."""
import os
from pathlib import Path
import signal
import time

root = Path("/state/bench/8h-2026-12-02-r1614")
end = int((root / "deadline.epoch").read_text())
out = root / "H" / "budget-guard.log"


def record(message):
    with out.open("a") as log:
        print(time.strftime("%Y-%m-%dT%H:%M:%S%z"), message, file=log, flush=True)


def workloads():
    for entry in Path("/proc").glob("[0-9]*"):
        pid = int(entry.name)
        if pid in (1, os.getpid()):
            continue
        try:
            fd = os.pidfd_open(pid)
        except (ProcessLookupError, PermissionError):
            continue
        try:
            argv = (entry / "cmdline").read_bytes().split(b"\0")[:-1]
            mark = b"AENV_8H_RUN=r1614" in (entry / "environ").read_bytes().split(b"\0")
            if not mark or not argv:
                continue
            name = Path(os.fsdecode(argv[0])).name
            paths = [os.fsdecode(a) for a in argv[1:] if a.startswith(b"/")]
            if name in ("python3", "python") and any(p.endswith("/retest-1614/deadline_entry.py")
                                                     for p in paths):
                yield pid, fd, "bench"
            elif name == "bash" and any(p.startswith(str(root) + "/B/") and "/suite/" in p and
                                        p.endswith(".sh") for p in paths):
                yield pid, fd, "suite"
            elif name in ("server", "server.pre-nonblock"):
                yield pid, fd, "server"
        except (OSError, ValueError):
            pass
        finally:
            os.close(fd)


for remaining, kinds, sig in [(310, {"bench", "suite"}, signal.SIGTERM),
                              (120, {"server"}, signal.SIGTERM),
                              (30, {"bench", "suite", "server"}, signal.SIGKILL)]:
    while time.time() < end - remaining:
        if (root / "H" / "finished").exists():
            raise SystemExit(0)
        time.sleep(min(15, max(.1, end - remaining - time.time())))
    for pid, fd, kind in workloads():
        record(f"pid={pid} type={kind} signal={sig.name}")
        try:
            signal.pidfd_send_signal(fd, sig)
        except ProcessLookupError:
            pass
