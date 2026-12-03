"""Record the E12 first cold-create interval and the observed active image-copy processes."""
from collections import defaultdict
import json
import os
from pathlib import Path
import threading
import time

from aenvbench.server import Server


class FirstColdTrace(Server):
    measured = False

    def request(self, method, path, body=None, timeout=600):
        if self.measured or method != "POST" or path != "/sandboxes-cold":
            return super().request(method, path, body, timeout)
        self.measured = True
        log = self.dir / "first-cold.jsonl"
        with log.open("a") as f:
            print(json.dumps(dict(event="start", epoch_ns=time.time_ns(), server=self.pid,
                                  image=(body or {}).get("image"), period_ms=100)), file=f)
        done = threading.Event()
        samples = defaultdict(list)
        scans = []

        def sample():
            tasks = Path(f"/proc/{self.pid}/task")
            while not done.is_set():
                pids = set()
                for children in tasks.glob("*/children"):
                    try:
                        pids.update(map(int, children.read_text().split()))
                    except OSError:
                        continue
                stamp = time.time_ns()
                scans.append(stamp)
                for pid in pids:
                    try:
                        argv = (Path("/proc") / str(pid) / "cmdline").read_bytes().split(b"\0")
                        if "regctl" in Path(os.fsdecode(argv[0])).name and any(
                                argv[i:i+2] == [b"image", b"copy"] for i in range(1, len(argv)-1)):
                            samples[pid].append(stamp)
                    except OSError:
                        continue
                done.wait(.1)

        thread = threading.Thread(target=sample, daemon=True)
        thread.start()
        try:
            result = super().request(method, path, body, timeout)
            with log.open("a") as f:
                print(json.dumps(dict(event="response", start_ns=result["start_ns"],
                                      ms=result["ms"], http=result["status"],
                                      sandbox=result["body"].get("sandboxID")
                                      if isinstance(result["body"], dict) else None)), file=f)
            return result
        finally:
            done.set()
            thread.join()
            with log.open("a") as f:
                print(json.dumps(dict(event="observations", scans=len(scans),
                                      processes=[dict(pid=pid, first_ns=ns[0], last_ns=ns[-1],
                                                      observations=len(ns))
                                                 for pid, ns in samples.items()])), file=f)
