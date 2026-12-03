"""Attach node-merge observations to the existing 300-second E14 samples."""
from collections import OrderedDict
import json
import os
import subprocess
import time
import sys

sys.path.insert(0, "/src/scripts/benchmark")
import bench
from aenvbench import probe
from pathlib import Path
from aenvbench.guest import Workset
from aenvbench.server import Server

sample_node = probe.node_sample
seen_offset = 0
merged = OrderedDict()


def sample(server=None, heavy=False):
    global seen_offset
    row = sample_node(server, heavy)
    if server:
        events, seen_offset = server.log_events(seen_offset)
        for event in events:
            fields = event.get("fields", {})
            if fields.get("message") == "dump chain merged; later dumps build on it":
                merged[fields["dump"]] = fields["merge"]
        visible = [(ordinal, directory) for directory, ordinal in merged.items()
                   if Path(directory).is_dir()]
        row["finished_merges_with_live_dirs"] = len(visible)
        row["visible_merge_ordinals"] = [value for value, _ in visible]
        row["server_pid"] = server.pid
        row["server"] = [item for item in row["server"] if item["pid"] == server.pid]
    if heavy:
        cache = Path(os.environ["AENV_HOME_PATH"]) / "container/dump-cache"
        row["dump_cache_allocated_bytes"] = None
        if cache.is_dir():
            proc = subprocess.run(["du","-s","-B1","--",str(cache)], capture_output=True,
                                  text=True, timeout=30)
            if proc.returncode == 0 and proc.stdout.split():
                row["dump_cache_allocated_bytes"] = int(proc.stdout.split()[0])
    return row


# Record failure detail for original E14 branches that only return a boolean.
def note(server, operation, fields):
    event = {"ts_ns": time.time_ns(), "operation": operation, **fields}
    with (server.dir / "failure-detail.jsonl").open("a") as f:
        print(json.dumps(event, default=str), file=f)

original_exec = Server.exec
original_ctl = Workset.ctl
original_verify = Workset.verify
original_fork = Server.fork
original_delete = Server.delete


def guest_exec(self, sid, command, *args, **kwargs):
    result = original_exec(self, sid, command, *args, **kwargs)
    if command == "true" and result["code"]:
        note(self, "exec", {"sandbox": sid, "code": result["code"], "stderr": result["stderr"][-500:]})
    return result


def work_ctl(self, sid, *command, **kwargs):
    result = original_ctl(self, sid, *command, **kwargs)
    if command and command[0] == "write" and not result["ok"]:
        note(self.server, "write", {"sandbox": sid, "answer": result["answer"][-500:],
                                    "stderr": result["stderr"][-500:]})
    return result


def verified(self, sid):
    ok, result = original_verify(self, sid)
    if not ok:
        note(self.server, "verify", {"sandbox": sid, "answer": result["answer"][-500:],
                                     "stderr": result["stderr"][-500:]})
    return ok, result


def deleted(self, sid):
    result = original_delete(self, sid)
    if result["status"] != 204:
        note(self, "delete", {"sandbox": sid, "status": result["status"],
                              "detail": str(result["body"])[:500]})
    return result


def forked(self, sid, count, *args, **kwargs):
    result = original_fork(self, sid, count, *args, **kwargs)
    if len(result["kids"]) != count:
        note(self, "fork child count", {"sandbox": sid, "expected": count,
             "returned": len(result["kids"]), "http": result["status"]})
    return result


Server.fork = forked
Server.exec = guest_exec
Workset.ctl = work_ctl
Workset.verify = verified
Server.delete = deleted
probe.node_sample = sample
import capped_soak
capped_soak.bind(bench)
raise SystemExit(bench.main())
