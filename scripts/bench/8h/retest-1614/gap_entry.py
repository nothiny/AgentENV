"""Stamp each E5 pause at its API boundary, after a controlled per-call delay."""
import json
import os
from pathlib import Path
import sys
import time

sys.path.insert(0, "/src/scripts/benchmark")
import bench
from aenvbench.server import Server

original_pause = Server.pause
delay_ms = int(os.environ["GAP_MS"])
if delay_ms not in (0, 750):
    raise ValueError("unexpected gap")


def timed_pause(self, sid, *args, **kwargs):
    wait_start = time.monotonic_ns()
    if delay_ms:
        time.sleep(delay_ms / 1000)
    elapsed_ms = (time.monotonic_ns() - wait_start) / 1e6
    response = original_pause(self, sid, *args, **kwargs)
    stamp = {"start_ns": response["start_ns"], "api_ms": response["ms"],
             "http": response["status"], "requested_gap_ms": delay_ms,
             "actual_gap_ms": elapsed_ms, "sandbox": sid}
    with (self.dir / "pause-boundary.jsonl").open("a") as f:
        print(json.dumps(stamp), file=f)
    return response


Server.pause = timed_pause
raise SystemExit(bench.main())
