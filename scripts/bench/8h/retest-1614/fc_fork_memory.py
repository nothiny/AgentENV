"""Keep the original FC E4 PSS and independently observe the VMM of each fork child."""
from collections import defaultdict
import json
import os
from pathlib import Path
import sys
import time

sys.path.insert(0, "/src/scripts/benchmark")
import bench
from aenvbench import probe

original = probe.sandbox_memory


def observe(server, sandbox_ids, shared=False):
    rows = original(server, sandbox_ids, shared)
    events, _ = server.log_events()
    directories = {}
    for event in events:
        fields = event.get("fields", {})
        if fields.get("message") == "linked tools drive into Firecracker work directory":
            sid = fields.get("sandbox_id")
            if sid in rows and fields.get("destination"):
                directories[sid] = Path(fields["destination"]).parent

    matches = defaultdict(list)
    child_pids = set()
    for children in Path(f"/proc/{server.pid}/task").glob("*/children"):
        try:
            child_pids.update(int(pid) for pid in children.read_text().split())
        except OSError:
            continue
    for pid in child_pids:
        proc = Path("/proc") / str(pid)
        try:
            if (proc / "comm").read_text().strip() != "firecracker":
                continue
            cwd = (proc / "cwd").readlink()
            if cwd not in directories.values():
                continue
            args = (proc / "cmdline").read_bytes().split(b"\0")
            sock = Path(os.fsdecode(args[args.index(b"--api-sock") + 1]))
            if (cwd / sock).parent == cwd:
                matches[cwd].append(pid)
        except (OSError, ValueError, IndexError):
            continue

    with (server.dir / "fork-memory.jsonl").open("a") as out:
        for sid, raw in rows.items():
            directory = directories.get(sid)
            found = matches[directory]
            pss = None
            if len(found) == 1:
                proc = Path("/proc") / str(found[0])
                stats = probe.read_kv(proc / "smaps_rollup")
                try:
                    if (proc / "cwd").readlink() == directory:
                        pss = stats.get("Pss")
                except OSError:
                    pass
            print(json.dumps(dict(ts_ns=time.time_ns(), sandbox=sid, n=len(sandbox_ids),
                                  original_pids=raw["pids"], original_pss_kib=raw["pss_kb"],
                                  work_dir=str(directory) if directory else None,
                                  matched_pids=found, observed_pss_kib=pss)), file=out)
    return rows


probe.sandbox_memory = observe
raise SystemExit(bench.main())
