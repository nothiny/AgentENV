"""Stop this benchmark from starting more work near its hard wall-clock limit."""
import os
from pathlib import Path
import runpy
import signal
import threading
import sys
import time

remaining = int(os.environ["DEADLINE"]) - time.time() - 300
if remaining < 5:
    raise SystemExit(124)


def interrupt(signum, frame):
    print("wall-clock reserve reached", flush=True)
    raise KeyboardInterrupt


signal.signal(signal.SIGALRM, interrupt)
signal.setitimer(signal.ITIMER_REAL, remaining)
entry = Path(os.environ.get("RETEST_ENTRY", "/src/scripts/benchmark/bench.py"))
sys.path.insert(0, str(entry.parent))
out = Path(sys.argv[sys.argv.index("--out") + 1])
finished = threading.Event()
own_pid = os.getpid()


def check_space():
    while not finished.wait(30):
        usage = os.statvfs("/state")
        free = usage.f_bavail * usage.f_frsize
        if free < 50 * 1024**3:
            with (out / "resource-stop.log").open("a") as log:
                print(f"time={time.time()} pid={own_pid} state_available_bytes={free}", file=log)
            os.kill(own_pid, signal.SIGTERM)
            return


watcher = threading.Thread(target=check_space, daemon=True)
watcher.start()
try:
    runpy.run_path(str(entry), run_name="__main__")
finally:
    finished.set()
