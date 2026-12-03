"""Track the suite shell PID and stop it before the run's hard cutoff."""
import os
from pathlib import Path
import subprocess
import sys
import time

out = Path(os.environ["SUITE_OUTPUT_8H"])
deadline = int(os.environ["DEADLINE"])
remaining = deadline - time.time() - 310
if remaining <= 0:
    raise SystemExit(124)
proc = subprocess.Popen(sys.argv[1:])
(out / "suite-process.txt").write_text(f"pid={proc.pid}\nstart={time.time()}\n")
try:
    code = proc.wait(timeout=remaining)
except subprocess.TimeoutExpired:
    with (out / "suite-process.txt").open("a") as log:
        print(f"deadline signal=TERM pid={proc.pid} time={time.time()}", file=log)
    proc.terminate()
    try:
        proc.wait(timeout=20)
    except subprocess.TimeoutExpired:
        with (out / "suite-process.txt").open("a") as log:
            print(f"deadline signal=KILL pid={proc.pid} time={time.time()}", file=log)
        proc.kill()
        proc.wait()
    code = 124
raise SystemExit(128-code if code < 0 else code)
