"""Measure whether a tracked merge is still live after an ordinary capture request starts."""
from contextlib import contextmanager
import os
from pathlib import Path
import select
import threading
import time


def direct_merges(server):
    own_children = set()
    for listing in Path(f"/proc/{server.pid}/task").glob("*/children"):
        try:
            own_children.update(int(n) for n in listing.read_text().split())
        except FileNotFoundError:
            continue
    for pid in sorted(own_children):
        try:
            argv = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
            if argv[1:3] == [b"merge-images", b"-D"]:
                return pid, os.fsdecode(argv[3])
        except (OSError, IndexError):
            continue
    return None


@contextmanager
def track(pid):
    samples = {"last_alive_ns": None}
    try:
        fd = os.pidfd_open(pid)
    except ProcessLookupError:
        yield samples
        return
    stop = threading.Event()
    ready = threading.Event()

    def observe():
        poll = select.poll()
        poll.register(fd, select.POLLIN)
        while True:
            # Timestamp before the nonblocking observation, yielding a lower bound.
            before = time.time_ns()
            if poll.poll(0):
                break
            samples["last_alive_ns"] = before
            ready.set()
            if stop.wait(.002):
                break
        ready.set()

    sampler = threading.Thread(target=observe, daemon=True)
    sampler.start()
    ready.wait()
    try:
        yield samples
    finally:
        stop.set()
        sampler.join()
        os.close(fd)


def exercise(ctx, source_with_workset, verify):
    server = ctx.server
    _, snap = source_with_workset(ctx, 1024)
    for index, target in enumerate(("snapshot", "fork", "pause")):
        sid = server.launch(snap)["body"]["sandboxID"]
        confirmed = False
        for attempt in range(3):
            written = ctx.ws.ctl(sid, "write", 10, 31*index+attempt)
            ctx.rec.check("overlap write acknowledged", written["ok"], target=target, attempt=attempt)
            expected = ctx.ws.ctl(sid, "fingerprint")
            server.pause(sid)
            offset = server.log_offset()
            server.resume(sid)
            deadline = time.monotonic()+1
            candidate = direct_merges(server)
            while candidate is None and time.monotonic()<deadline:
                time.sleep(.003)
                candidate=direct_merges(server)
            if candidate is None:
                ctx.rec.sample("merge_overlap_attempt", 0, target=target, attempt=attempt)
                continue
            pid, staging = candidate
            with track(pid) as observation:
                before = time.time_ns()
                if target=="fork":
                    result = server.fork(sid, 1)
                elif target=="snapshot":
                    result = server.snapshot(sid)
                else:
                    result = server.pause(sid)
            still_live = (observation["last_alive_ns"] or 0) >= result["start_ns"]
            if target=="snapshot":
                created=server.launch(result["body"]["snapshotID"])["body"]["sandboxID"]
            elif target=="fork":
                created=result["kids"][0]
            else:
                server.resume(sid)
                created=sid
            verify(ctx,"descendant page check after overlapping capture",created,target=target)
            actual=ctx.ws.ctl(created,"fingerprint")
            ctx.rec.check("external pre-pause fingerprint",expected["ok"] and actual["ok"] and
                          actual["answer"]==expected["answer"],target=target,
                          expected=expected["answer"],actual=actual["answer"])
            if target=="pause":
                server.pause(sid)
                server.resume(sid)
                verify(ctx,"second pause and resume verifies",sid,target=target)
            events, _=server.log_events(offset)
            fields=[dict(timestamp=e.get("timestamp"),**e["fields"]) for e in events
                    if "merge" in str(e.get("fields",{}).get("message",""))]
            own_completion=next((e for e in fields if e.get("dump")==staging.removesuffix(".tmp")
                                 and e.get("container")=="aenv-"+sid),None)
            confirmed = still_live and own_completion is not None
            ctx.rec.sample("merge_overlap_attempt",1,target=target,attempt=attempt,server=server.pid,
                           sandbox=sid,criu=pid,staging=staging,before_call_ns=before,
                           last_confirmed_alive_ns=observation["last_alive_ns"],
                           request_start_ns=result["start_ns"],request_ms=result["ms"],
                           alive_after_request_start=still_live,same_sandbox_completion=own_completion,
                           confirmed=confirmed,merge_events=fields)
            if created!=sid:
                server.delete(created)
            if target=="snapshot":
                server.delete_snapshot(result["body"]["snapshotID"])
            if confirmed:
                break
        ctx.rec.check("same sandbox merge overlapped requested API",confirmed,target=target)
        server.delete(sid)
