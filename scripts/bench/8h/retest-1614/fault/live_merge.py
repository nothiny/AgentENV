"""Interrupt two tracked debug servers at observed points in a 1 GiB merge."""
import os
from pathlib import Path
import select
import threading
import time

def children(server):
    root=Path(f"/proc/{server.pid}/task")
    pids=set()
    for childlist in root.glob("*/children"):
        try:
            pids.update(int(n) for n in childlist.read_text().split())
        except FileNotFoundError:
            pass
    for pid in pids:
        try:
            args=Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
            if args[1:2]==[b"merge-images"]:
                return pid
        except (OSError,ValueError):
            pass


def run(ctx, source_with_workset, verify, inventory):
    server=ctx.server
    for trial,timing in enumerate(("during","after-log"),1):
        _,snap=source_with_workset(ctx,1024)
        anchor=server.launch(snap)["body"]["sandboxID"]
        ctx.ws.ctl(anchor,"write",10,trial+1703)
        signature=ctx.ws.ctl(anchor,"fingerprint")["answer"]
        server.pause(anchor)
        ctx.rec.sample("anchor_saved",1,timing=timing,anchor=anchor,signature=signature,server_pid=server.pid)
        sid=server.launch(snap)["body"]["sandboxID"]
        time.sleep(1)
        child=server.process
        start=server.log_offset()
        cancel=threading.Event()
        hit=threading.Event()
        ready=threading.Event()
        def observe():
            try:
                ready.set()
                while not cancel.is_set():
                    pid=children(server)
                    if pid is None:
                        time.sleep(.002)
                        continue
                    try:
                        fd=os.pidfd_open(pid)
                    except ProcessLookupError:
                        continue
                    try:
                        seen=time.time_ns()
                        poll=select.poll()
                        poll.register(fd,select.POLLIN)
                        completed=None
                        if timing=="after-log":
                            if not poll.poll(30000): continue
                            until=time.monotonic()+5
                            while time.monotonic()<until and not cancel.is_set():
                                events,_=server.log_events(start)
                                matching=[x for x in events if x.get("fields",{}).get("message")=="dump chain merged; later dumps build on it" and x["fields"].get("container")=="aenv-"+sid]
                                if matching:
                                    completed=matching[-1]["timestamp"]
                                    break
                                time.sleep(.002)
                            else: continue
                        if cancel.is_set():return
                        ctx.rec.sample("identified_merge_target",1,timing=timing,server_pid=child.pid,
                                       merge_pid=pid,observed_ns=seen,completion_log=completed)
                        if timing=="during" and poll.poll(0):
                            continue
                        signaled=time.time_ns()
                        child.kill()
                        ctx.rec.sample("matched_merge_kill",1,timing=timing,server_pid=child.pid,
                                       merge_pid=pid,observed_ns=seen,signaled_ns=signaled,completion_log=completed)
                        hit.set()
                        return
                    finally:
                        os.close(fd)
            except Exception as err:
                ctx.rec.check("merge observer",False,error=str(err),timing=timing)
        observer=threading.Thread(target=observe,daemon=True)
        observer.start()
        ready.wait()
        try:
            for i in range(8):
                if child.poll() is not None or hit.is_set():break
                w=ctx.ws.ctl(sid,"write",10,trial*40+i)
                if not w["ok"]:break
                r=server.pause(sid,check=False)
                if r["status"]//100!=2:break
                r=server.resume(sid,check=False)
                hit.wait(.8)
                if r["status"]//100!=2:break
        finally:
            cancel.set()
            observer.join(timeout=35)
        if not ctx.rec.check("merge kill matched requested window", hit.is_set(),timing=timing):
            for tracked in sorted(server.ids):server.delete(tracked)
            continue
        child.wait(timeout=20)
        before=time.monotonic()
        server.restart()
        ctx.rec.sample("restart_ms",(time.monotonic()-before)*1000,timing=timing)
        after_restart=inventory()
        ctx.rec.check("restart leaves no temporary dump paths",not after_restart["temporaries"],
                      timing=timing,inventory=after_restart)
        get=server.request("GET","/v2/sandboxes?state=paused")
        ctx.rec.check("paused anchor listed",get["status"]==200 and anchor in str(get["body"]),timing=timing)
        r=server.resume(anchor,check=False)
        ctx.rec.check("paused anchor resumes",r["status"]//100==2,timing=timing)
        if r["status"]//100==2:
            verify(ctx,"anchor pages verify",anchor,timing=timing)
            after=ctx.ws.ctl(anchor,"fingerprint")
            ctx.rec.check("external anchor fingerprint",after["ok"] and signature.startswith("fingerprint ") and after["answer"]==signature,timing=timing)
        parent,_=source_with_workset(ctx,64)
        r=server.fork(parent,1,check=False)
        ctx.rec.check("post-crash create snapshot and fork",len(r["kids"])==1 and ctx.ws.verify(r["kids"][0])[0],timing=timing)
        for tracked in sorted(server.ids):server.delete(tracked)
        for saved in sorted(server.snapshots):server.delete_snapshot(saved)
