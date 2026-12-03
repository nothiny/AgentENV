"""Process-local drivers for fault, crash, and merge correctness tests."""
import os
from pathlib import Path
import random
import subprocess
import sys
import threading
import time

sys.path.insert(0, "/src/scripts/benchmark")
import bench
from aenvbench import probe
from aenvbench.guest import wait_until
from aenvbench.experiments import image, source_with_workset
from aenvbench.server import redact

HOME = Path(os.environ["AENV_HOME_PATH"])


def inventory():
    cache = HOME / "container/dump-cache"
    artifacts = HOME / "persisted-sandboxes/artifacts"
    return {
        "mounts": sorted(line.split()[4] for line in Path("/proc/self/mountinfo").read_text().splitlines()
                         if "/container/sandboxes/" in line),
        "ublk": sorted(p.name for p in Path("/dev").glob("ublkb*")),
        "artifacts": sorted(p.name for p in artifacts.iterdir()) if artifacts.is_dir() else [],
        "cache": sorted(p.name for p in cache.iterdir()) if cache.is_dir() else [],
        "temporaries": sorted(str(p.relative_to(cache)) for p in cache.rglob("*")
                              if p.name.endswith(".tmp") or p.name.endswith(".merge.log")),
    }


def status(ctx, operation, response, **extra):
    ctx.rec.sample(operation, response["ms"], http=response["status"],
                   response=redact(response["body"]), **extra)


def verify(ctx, label, sid, **extra):
    ok, result = ctx.ws.verify(sid)
    return ctx.rec.check(label, ok, sandbox=sid, result=result["answer"], **extra)


def failpoint(ctx):
    server = ctx.server
    point = os.environ["BENCH_CASE"]
    size = ctx.args.mib or 64
    sid = None
    before = inventory()
    if point == "container-mount-drive":
        drive = {"driveID": "d2", "source": {"image": "docker.io/library/alpine:3.19"},
                 "mountPath": "/mnt/d2", "readOnly": True}
        result = server.create(image(ctx.args), check=False, attachedDrives=[drive])
    else:
        sid, snap = source_with_workset(ctx, size)
        before = inventory()
        if point == "container-restore":
            result = server.launch(snap, check=False)
        elif point in ("container-pause-seal", "persist-paused-record"):
            result = server.pause(sid, check=False)
        else:
            result = server.request("POST", f"/sandboxes/{sid}/images",
                                    {"name": f"bench-8h-fault-{time.time_ns()}"})
    status(ctx, "fault_api_ms", result, failpoint=point, before=before, after=inventory())
    events, _ = server.log_events()
    seen = any(point in str(row.get("fields", {})) for row in events)
    ctx.rec.check("failpoint observed in server log or response",
                  seen or point in str(result["body"]), failpoint=point, http=result["status"])
    if point == "publish-rootfs-delay":
        ctx.rec.check("publication returns after delay", result["status"] == 201 and result["ms"] >= 200,
                      failpoint=point)
    else:
        ctx.rec.check("injected operation reports an error", result["status"] >= 400, failpoint=point)
    if sid and point != "restack-rewrite-config":
        verify(ctx, "source verifies after injection", sid, failpoint=point)
    if sid and point == "restack-rewrite-config":
        found = server.request("GET", f"/sandboxes/{sid}")
        ctx.rec.check("terminal restack does not leave running source",
                      found["status"] != 200 or found["body"].get("state") != "running",
                      response=redact(found["body"]))
    if point in ("container-pause-seal", "persist-paused-record"):
        ctx.rec.check("failed pause leaves no artifacts",
                      not any((HOME / "persisted-sandboxes/artifacts" / sid).glob("*")), failpoint=point)
    if point in ("container-mount-drive", "container-restore"):
        after = inventory()
        ctx.rec.check("temporary devices and mounts return to prior state",
                      all(after[key] == before[key] for key in ("mounts", "ublk", "artifacts")),
                      before=before, after=after)
    valid, snapshot = source_with_workset(ctx, size)
    resumed = server.launch(snapshot)["body"]["sandboxID"]
    verify(ctx, "launch after injection verifies", resumed, failpoint=point)
    server.delete(resumed)
    server.delete(valid)


def delete_tracked(server):
    for sid in sorted(server.ids):
        server.delete(sid)
    for snap in sorted(server.snapshots):
        server.delete_snapshot(snap)


def crash(ctx):
    server = ctx.server
    randomizer = random.Random(1363145)
    for i, op in enumerate(("pause", "resume", "fork", "snapshot", "launch", "merge") * 2, 1):
        if int(os.environ["DEADLINE"]) - time.time() < 180:
            break
        sid, snap = source_with_workset(ctx, 1024 if op == "merge" else 64)
        keeper = server.launch(snap)["body"]["sandboxID"]
        server.pause(keeper)
        if op == "resume":
            server.pause(sid)
        elif op == "merge":
            sid = server.launch(snap)["body"]["sandboxID"]
            for j in range(3):
                ctx.ws.ctl(sid, "write", 10, j)
                server.pause(sid)
                server.resume(sid)
            ctx.ws.ctl(sid, "write", 10, 3)
            server.pause(sid)
        action = {
            "pause": lambda: server.pause(sid, check=False),
            "resume": lambda: server.resume(sid, check=False),
            "fork": lambda: server.fork(sid, 2, check=False),
            "snapshot": lambda: server.snapshot(sid, check=False),
            "launch": lambda: server.launch(snap, check=False),
            "merge": lambda: server.resume(sid, check=False),
        }[op]
        proc = server.process
        delay = randomizer.uniform(.20, .50) if op == "merge" else randomizer.uniform(.025, .1)
        offset = server.log_offset()
        killer = threading.Timer(delay, proc.kill)
        ctx.rec.sample("sigkill_delay_ms", delay * 1000, operation=op, trial=i, pid=proc.pid)
        killer.start()
        result = action()
        killer.join()
        dead = proc.wait(timeout=30)
        events, _ = server.log_events(offset)
        ctx.rec.check("recorded server died by SIGKILL", dead == -9, operation=op, trial=i)
        status(ctx, "interrupted_operation_ms", result, operation=op, trial=i,
               interrupted_log=[event.get("fields", {}).get("message") for event in events])
        started = time.monotonic()
        server.restart()
        ctx.rec.sample("restart_ms", (time.monotonic() - started) * 1000, operation=op, trial=i)
        listed = server.request("GET", f"/sandboxes/{keeper}")
        ctx.rec.check("paused anchor remains accessible", listed["status"] == 200,
                      response=redact(listed["body"]), operation=op, trial=i)
        recovered = server.resume(keeper, check=False)
        status(ctx, "recovery_resume_ms", recovered, operation=op, trial=i)
        if recovered["status"] // 100 == 2:
            verify(ctx, "recovered anchor verifies", keeper, operation=op, trial=i)
        else:
            ctx.rec.check("recovered anchor verifies", False, operation=op, trial=i)
        after = inventory()
        ctx.rec.check("restart leaves no temporary dump paths", not after["temporaries"],
                      operation=op, trial=i, inventory=after)
        child, _ = source_with_workset(ctx, 64)
        result = server.fork(child, 1, check=False)
        ok = len(result["kids"]) == 1 and ctx.ws.verify(result["kids"][0])[0]
        ctx.rec.check("create, snapshot and fork work after restart", ok, operation=op, trial=i)
        delete_tracked(server)


def merge(ctx):
    server = ctx.server
    _, snap = source_with_workset(ctx, ctx.args.mib or 1024)
    ids = [server.launch(snap)["body"]["sandboxID"] for _ in range(2)]
    expected = {sid: ctx.ws.ctl(sid, "fingerprint")["answer"] for sid in ids}
    for i in range(16):
        sid = ids[i % 2]
        work = ctx.ws.ctl(sid, "write", 10, 1000 + i)
        ctx.rec.check("distinct write completed", work["ok"], iteration=i)
        expected[sid] = ctx.ws.ctl(sid, "fingerprint")["answer"]
        server.pause(sid)
        server.resume(sid)
        if i in (6, 7, 8, 9, 14, 15):
            result = server.snapshot(sid)
            status(ctx, "merge_snapshot_ms", result, iteration=i)
            made = result["body"]["snapshotID"]
            restored = server.launch(made)["body"]["sandboxID"]
            verify(ctx, "snapshot descendant verifies", restored, iteration=i)
            assert_fingerprint(ctx, restored, expected[sid], i)
            server.delete(restored)
            server.delete_snapshot(made)
            result = server.fork(sid, 1)
            status(ctx, "merge_fork_ms", result, iteration=i)
            for kid in result["kids"]:
                verify(ctx, "fork descendant verifies", kid, iteration=i)
                assert_fingerprint(ctx, kid, expected[sid], i)
                server.delete(kid)
        for branch in ids:
            verify(ctx, "shared-ancestor sandbox verifies", branch, iteration=i)
            assert_fingerprint(ctx, branch, expected[branch], i)
        ctx.rec.sample("merge_cycle", i, inventory=inventory())


def assert_fingerprint(ctx, sid, expected, iteration):
    actual = ctx.ws.ctl(sid, "fingerprint")
    ctx.rec.check("page fingerprint matches pre-capture value",
                  actual["ok"] and expected.startswith("fingerprint ") and actual["answer"] == expected,
                  expected=expected, actual=actual["answer"], sandbox=sid, iteration=iteration)


def kept_merges(ctx):
    server = ctx.server
    root = HOME / "container/dump-cache"
    merged_dirs = []
    for i in range(9):
        sid, snap = source_with_workset(ctx, 128 if i < 8 else 64)
        child = server.launch(snap)["body"]["sandboxID"]
        ctx.ws.ctl(child, "write", 10, i)
        offset = server.log_offset()
        server.pause(child)
        server.resume(child)
        verify(ctx, "independent chain verifies", child, iteration=i)
        def merged():
            events, _ = server.log_events(offset)
            return [event["fields"]["dump"] for event in events
                    if event.get("fields", {}).get("message") == "dump chain merged; later dumps build on it"]
        if ctx.rec.check("independent chain merged", wait_until(merged, timeout=20), iteration=i):
            merged_dirs.extend(merged())
        server.delete(child)
        server.delete(sid)
        server.delete_snapshot(snap)
        present = [path for path in merged_dirs if Path(path).is_dir()]
        ctx.rec.sample("retained_merge_dirs", len(present), iteration=i, present=present,
                       cache_bytes=probe.du_bytes(root))
    ctx.rec.check("ninth merge evicts oldest directory",
                  len(merged_dirs) == 9 and not Path(merged_dirs[0]).exists(),
                  directories=merged_dirs)


def store_growth(ctx):
    server = ctx.server
    sid, _ = source_with_workset(ctx, ctx.args.mib or 1024)
    root = HOME / "snapshot-store"
    baseline = probe.du_bytes(root)
    ctx.rec.check("snapshot repository measured", baseline is not None, path=str(root))
    if baseline is None:
        return
    for i in range(ctx.args.samples or 5):
        written = ctx.ws.ctl(sid, "write", 1000, 6000 + i)
        ctx.rec.check("all pages rewritten", written["ok"], iteration=i, answer=written["answer"])
        snapshot = server.snapshot(sid)["body"]["snapshotID"]
        size = probe.du_bytes(root)
        ctx.rec.sample("retained_store_growth_mib", (size - baseline) / 2**20 if size is not None else None,
                       iteration=i, ok=size is not None, snapshot=snapshot)
        launched = server.launch(snapshot)["body"]["sandboxID"]
        verify(ctx, "retained snapshot verifies", launched, iteration=i)
        server.delete(launched)


case = os.environ["BENCH_CASE"]
bench.ALL["E5"] = {"crash": crash, "merge": merge, "store": store_growth,
                  "kept-merges": kept_merges}.get(case, failpoint)
raise SystemExit(bench.main())
