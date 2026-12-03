"""Experiments E1-E10 and E14 of AgentENV_Benchmark_Spec (section 5).

Each takes a Context and records samples and checks; E15 (node overhead) is
the resource sampler that runs alongside every experiment. A sample whose
correctness check failed is recorded with ok=false and left out of summaries.
"""

import json
import os
import re
import statistics
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass, field
from pathlib import Path

from . import probe
from .guest import Workset
from .server import find_events

HOME = Path(os.environ.get("AENV_HOME_PATH", "/state/home"))
STAGE = re.compile(r'^agentenv_sandbox_stage_duration_seconds_(sum|count)\{([^}]+)\} (\S+)$')


@dataclass
class Context:
    server: object
    rec: object
    bins: dict
    args: object
    ws: Workset = None
    extra: dict = field(default_factory=dict)

    def __post_init__(self):
        self.ws = Workset(self.server, self.bins)

    @property
    def shared(self):
        return bool(self.server.profile.container.get("shared_pages"))


def mib(args, default):
    return int(getattr(args, "mib", None) or default)


def image(args):
    return getattr(args, "image", None) or "docker.io/library/ubuntu:22.04"


def stage_totals(text):
    """create_cold stage -> (sum seconds, count) from /metrics."""
    out = {}
    for line in text.splitlines() if isinstance(text, str) else []:
        m = STAGE.match(line)
        if not m:
            continue
        kind, labels, value = m.groups()
        labels = dict(re.findall(r'(\w+)="([^"]*)"', labels))
        if labels.get("operation") != "create_cold" or labels.get("status") != "ok":
            continue
        s, c = out.get(labels["stage"], (0.0, 0))
        out[labels["stage"]] = (s + float(value), c) if kind == "sum" else (s, c + int(float(value)))
    return out


def ready_fields(server, sandbox_id, since=0):
    events, _ = server.log_events(since)
    found = find_events(events, "container ready", container=sandbox_id)
    return found[-1] if found else {}


def capture_fields(server, since, message):
    events, _ = server.log_events(since)
    found = find_events(events, message)
    return found[-1] if found else {}


def number(fields, key):
    try:
        return float(fields[key])
    except (KeyError, TypeError, ValueError):
        return None


def first_exec_ms(server, sandbox_id, start_mono, timeout=180):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if server.exec(sandbox_id, "true", timeout=30)["code"] == 0:
            return (time.monotonic() - start_mono) * 1000
        time.sleep(0.05)
    return None


def source_with_workset(ctx, size):
    """A cold sandbox holding `size` MiB of workset, and its snapshot S0."""
    r = ctx.server.create(image(ctx.args), memory_mb=size + 768, cpu=2)
    sid = r["body"]["sandboxID"]
    ctx.ws.start(sid, size)
    ok, _ = ctx.ws.verify(sid)
    ctx.rec.check("source verifies", ok, sandbox=sid)
    snap = ctx.server.snapshot(sid)
    return sid, snap["body"]["snapshotID"]


def delete_all(server, ids, workers=16):
    with ThreadPoolExecutor(max_workers=workers) as pool:
        list(pool.map(server.delete, list(ids)))


# -- E1: cold create latency --------------------------------------------------------

def e1(ctx):
    n = int(ctx.args.samples or 50)
    img = image(ctx.args)
    for i in range(n + 3):
        warm = i < 3
        before = stage_totals(ctx.server.metrics())
        offset = ctx.server.log_offset()
        start = time.monotonic()
        r = ctx.server.create(img, check=False)
        if r["status"] != 201:
            ctx.rec.sample("create_ms", r["ms"], ok=False, warmup=warm, http=r["status"],
                           error=str(r["body"])[:300])
            continue
        sid = r["body"]["sandboxID"]
        ready = first_exec_ms(ctx.server, sid, start)
        after = stage_totals(ctx.server.metrics())
        stages = {k: round((after[k][0] - before.get(k, (0, 0))[0]) * 1000, 2)
                  for k in after if after[k][1] > before.get(k, (0, 0))[1]}
        phases = {k: number(ready_fields(ctx.server, sid, offset), k) for k in
                  ("queued_ms", "storage_ms", "network_ms", "slot_ms", "netns_ms", "veth_ms",
                   "spawn_ms", "envd_ms", "init_ms")}
        ctx.rec.sample("create_ms", r["ms"], warmup=warm, image=img, stages=stages,
                       phases={k: v for k, v in phases.items() if v is not None})
        ctx.rec.sample("create_ready_ms", ready, ok=ready is not None, warmup=warm, image=img)
        d = ctx.server.delete(sid)
        ctx.rec.sample("delete_ms", d["ms"], ok=d["status"] == 204, warmup=warm)


# -- E2: cold create throughput ----------------------------------------------------

def e2(ctx):
    img = image(ctx.args)
    levels = [int(x) for x in (ctx.args.levels or "1,8,32,64").split(",")]
    ctx.server.delete(ctx.server.create(img)["body"]["sandboxID"])  # warm the image
    for level in levels:
        total = max(16, 2 * level)
        start = time.monotonic()
        results = []
        with ThreadPoolExecutor(max_workers=level) as pool:
            for r in pool.map(lambda _: ctx.server.create(img, check=False), range(total)):
                results.append(r)
        wall = time.monotonic() - start
        ok = [r for r in results if r["status"] == 201]
        for r in results:
            ctx.rec.sample("create_ms", r["ms"], ok=r["status"] == 201, concurrency=level,
                           image=img, http=r["status"])
        ctx.rec.sample("creates_per_s", len(ok) / wall, concurrency=level, n=total,
                       failures=total - len(ok), wall_s=wall, image=img)
        delete_all(ctx.server, [r["body"]["sandboxID"] for r in ok])


# -- E3: snapshot launch -------------------------------------------------------------

def launch_batch(ctx, template, n):
    """Launches n at once; each verifies its workset. Returns ids and timings."""
    start = time.monotonic()
    offset = ctx.server.log_offset()

    def one(_):
        r = ctx.server.launch(template, check=False)
        if r["status"] != 201:
            return None, r, None
        sid = r["body"]["sandboxID"]
        ok, _ = ctx.ws.verify(sid)
        return sid, r, (time.monotonic() - start) * 1000 if ok else None

    with ThreadPoolExecutor(max_workers=n) as pool:
        out = list(pool.map(one, range(n)))
    ids = [sid for sid, _, _ in out if sid]
    done = [t for _, _, t in out if t is not None]
    for sid, r, t in out:
        ctx.rec.check("launch verifies", sid is not None and t is not None,
                      sandbox=sid, http=r["status"])
        f = ready_fields(ctx.server, sid, offset) if sid else {}
        ctx.rec.sample("launch_http_ms", r["ms"], ok=sid is not None, n=n)
        if number(f, "restore_ms") is not None:
            ctx.rec.sample("restore_ms", number(f, "restore_ms"), n=n,
                           shared_pages=f.get("shared_pages"), dump=f.get("dump"))
    if done:
        ctx.rec.sample("launch_first_ms", min(done), n=n, ok=len(done) == n)
        ctx.rec.sample("launch_all_ms", max(done), n=n, ok=len(done) == n)
    return ids


def settle(ctx):
    """--settle-s: a pause between levels, so the warm pool refills (each
    network slot takes about a second to build) and a level does not pay
    for the one before it."""
    seconds = float(getattr(ctx.args, "settle_s", None) or 0)
    if seconds > 0:
        time.sleep(seconds)


def memory_samples(ctx, ids, state, **fields):
    share_samples(ctx, ids, state=state, **fields)
    rows = probe.sandbox_memory(ctx.server, ids, shared=ctx.shared)
    for sid, row in rows.items():
        for key in ("pss_kb", "private_kb", "rss_kb", "anon_kb", "image_mapped_kb"):
            if row.get(key) is not None:
                ctx.rec.sample(key.replace("_kb", "_mib"), row[key] / 1024, state=state,
                               sandbox=sid, **fields)
    node = probe.node_sample(ctx.server)
    ctx.rec.sample("node_cgroup_mib", (node["cgroup_current"] or 0) / 2**20, state=state,
                   running=len(ids), **fields)
    return rows


def e3(ctx):
    size = mib(ctx.args, 1024)
    _, template = source_with_workset(ctx, size)
    for n in [int(x) for x in (ctx.args.levels or "1,8,32").split(",")]:
        ids = launch_batch(ctx, template, n)
        memory_samples(ctx, ids, "after-verify", n=n)
        delete_all(ctx.server, ids)
        settle(ctx)


# -- E4: fork fan-out ----------------------------------------------------------------

def e4(ctx):
    size = mib(ctx.args, 1024)
    _, template = source_with_workset(ctx, size)
    src = ctx.server.launch(template)["body"]["sandboxID"]
    ctx.rec.check("fork source verifies", ctx.ws.verify(src)[0])
    for count in [int(x) for x in (ctx.args.levels or "1,4,16,32").split(",")]:
        start = time.monotonic()
        offset = ctx.server.log_offset()
        r = ctx.server.fork(src, count, check=False)
        kids = r["kids"]
        ctx.rec.sample("fork_ms", r["ms"], ok=len(kids) == count, n=count)
        with ThreadPoolExecutor(max_workers=max(1, count)) as pool:
            oks = list(pool.map(lambda k: ctx.ws.verify(k)[0], kids))
        ctx.rec.check("fork children verify", all(oks) and len(kids) == count, n=count)
        ctx.rec.sample("fork_all_ms", (time.monotonic() - start) * 1000,
                       ok=len(kids) == count and all(oks), n=count)
        cap = capture_fields(ctx.server, offset, "container captured for a full fork")
        for key in ("frozen_ms", "dump_ms", "pre_dump_ms"):
            if number(cap, key) is not None:
                ctx.rec.sample(f"fork_{key}", number(cap, key), n=count)
        memory_samples(ctx, kids, "after-verify", n=count)
        delete_all(ctx.server, kids)
        settle(ctx)


# -- E5: pause / resume --------------------------------------------------------------

def e5(ctx):
    size = mib(ctx.args, 1024)
    _, template = source_with_workset(ctx, size)
    sid = ctx.server.launch(template)["body"]["sandboxID"]
    for i in range(int(ctx.args.samples or 20) + 2):
        cycle = {"warmup": i < 2, "iteration": i}
        ctx.ws.ctl(sid, "write", 10, i)
        offset = ctx.server.log_offset()
        p = ctx.server.pause(sid, check=False)
        ctx.rec.sample("pause_ms", p["ms"], ok=p["status"] // 100 == 2, **cycle)
        paused = capture_fields(ctx.server, offset, "container paused")
        if number(paused, "capture_ms") is not None:
            ctx.rec.sample("pause_capture_ms", number(paused, "capture_ms"),
                           shared_parent=paused.get("shared_parent"), **cycle)
        size_mib = pause_dump_mib(sid)
        if size_mib is not None:
            ctx.rec.sample("pause_dump_mib", size_mib, **cycle)
        for metric, value in pause_chain_samples(sid).items():
            ctx.rec.sample(metric, value, **cycle)
        start = time.monotonic()
        r = ctx.server.resume(sid, check=False)
        ready = first_exec_ms(ctx.server, sid, start)
        ctx.rec.sample("resume_ms", r["ms"], ok=r["status"] // 100 == 2, **cycle)
        ctx.rec.sample("resume_ready_ms", ready, ok=ready is not None, **cycle)
        record_restore(ctx, sid, i, **cycle)
        ctx.rec.check("resumed verifies", ctx.ws.verify(sid)[0], iteration=i)


def pause_chain_samples(sid):
    root = HOME / "persisted-sandboxes/artifacts" / sid
    dumps = list(root.rglob("criu"))
    samples = {}
    if len(dumps) != 1 or not dumps[0].is_dir():
        return samples
    try:
        path = dumps[0].resolve(strict=True)
        seen = {path}
        while (path / "parent").is_symlink():
            path = (path / "parent").resolve(strict=True)
            if path in seen or not path.is_dir():
                break
            seen.add(path)
        else:
            samples["chain_depth"] = len(seen) - 1
    except (OSError, RuntimeError):
        pass
    try:
        # A single du counts hard links once across both roots and leaves symlinks unfollowed.
        cache = HOME / "container/dump-cache"
        size = subprocess.run(["du", "-sb", "-c", "--", root, cache],
                              capture_output=True, text=True, check=True, timeout=2)
        samples["store_mib"] = int(size.stdout.splitlines()[-1].split()[0]) / 2**20
    except (OSError, subprocess.SubprocessError, IndexError, ValueError):
        pass
    return samples


SHARE_COUNTS = {"mapped": "share_mapped_pages", "overlaid": "share_overlaid_pages",
                "share_read": "share_read_pages", "restored_pages": "restored_pages"}


def share_counts(text):
    """The page counts a patched CRIU's restore log reports, summed over its
    processes, and two shares of them:

      share_mapped_ratio  mapped / (mapped + overlaid + read): of the memory
                          that could be mapped from the dump, what was
      share_coverage      mapped / (mapped + restored): of all the private
                          memory restored, what was mapped (memory CRIU does
                          not map at all, e.g. of a process with children,
                          counts as restored)

    Empty for a log without share-pages counts (a copy restore, a cold
    create)."""
    counts = {}
    for field, value in re.findall(
            r"\bnr_(mapped|overlaid|share_read|restored_pages):\s*(\d+)\b", text):
        counts[SHARE_COUNTS[field]] = counts.get(SHARE_COUNTS[field], 0) + int(value)
    if "share_mapped_pages" not in counts:
        return {}
    mapped = counts["share_mapped_pages"]
    shareable = mapped + counts.get("share_overlaid_pages", 0) + counts.get("share_read_pages", 0)
    counts["share_mapped_ratio"] = mapped / shareable if shareable else None
    total = mapped + counts.get("restored_pages", 0)
    counts["share_coverage"] = mapped / total if total else None
    return counts


def restore_log(sid):
    return HOME / "container/sandboxes" / sid / "criu/restore.log"


def restore_log_samples(directory, sid, iteration):
    source = restore_log(sid)
    target = directory / "criu-logs" / f"restore-{iteration}.log"
    try:
        data = source.read_bytes()
        target.parent.mkdir(exist_ok=True)
        target.write_bytes(data)
    except OSError:
        return {}
    return {k: v for k, v in share_counts(data.decode(errors="replace")).items() if v is not None}


def record_restore(ctx, sid, tag, **fields):
    """Keeps the sandbox's last restore log in the round (criu-logs/restore-TAG.log)
    and records its share-pages counts, once: memory_samples skips a restore
    recorded here."""
    counts = restore_log_samples(ctx.rec.dir, sid, tag)
    try:
        ctx.extra.setdefault("share_logs", set()).add((sid, restore_log(sid).stat().st_mtime_ns))
    except OSError:
        pass
    for metric, value in counts.items():
        ctx.rec.sample(metric, value, sandbox=sid, **fields)
    return counts


def share_samples(ctx, ids, **fields):
    """Records the share-pages counts of each sandbox's last restore, once
    per restore (a restore log seen before, unchanged, is skipped)."""
    if ctx.server.profile.backend != "container" or not ctx.shared:
        return
    seen = ctx.extra.setdefault("share_logs", set())
    for sid in ids:
        log = restore_log(sid)
        try:
            key = (sid, log.stat().st_mtime_ns)
            if key in seen:
                continue
            text = log.read_text(errors="replace")
        except OSError:
            continue
        seen.add(key)
        for metric, value in share_counts(text).items():
            if value is not None:
                ctx.rec.sample(metric, value, sandbox=sid, **fields)


def pause_dump_mib(sandbox_id):
    """Top-level page images of a container pause dump, without its parent."""
    root = HOME / "persisted-sandboxes/artifacts" / sandbox_id
    if not root.exists():
        return None
    total = sum(p.stat().st_size for p in root.rglob("criu/pages-*.img"))
    return total / 2**20


# -- E6: capture cost by write ratio ------------------------------------------------

def e6(ctx):
    size = mib(ctx.args, 1024)
    _, template = source_with_workset(ctx, size)
    sid = ctx.server.launch(template)["body"]["sandboxID"]
    permilles = [int(x) for x in (ctx.args.levels or "0,10,100,500,1000").split(",")]
    repeats = int(ctx.args.samples or 5)
    for permille in permilles:
        for rep in range(repeats):
            for kind in ("snapshot", "pause", "fork"):
                ctx.ws.ctl(sid, "write", permille, rep * 7 + len(kind))
                capture(ctx, sid, kind, permille=permille, rep=rep)


def capture(ctx, sid, kind, **fields):
    offset = ctx.server.log_offset()
    store_before = probe.du_bytes(HOME / "snapshot-store")
    if kind == "snapshot":
        r = ctx.server.snapshot(sid, check=False)
        ok = r["status"] == 201
        cap = capture_fields(ctx.server, offset, "container captured for a snapshot")
        arch = capture_fields(ctx.server, offset, "container snapshot dump archived")
        if number(arch, "archive_bytes") is not None:
            ctx.rec.sample("archive_mib", number(arch, "archive_bytes") / 2**20, kind=kind, **fields)
        ctx.rec.sample("store_growth_mib",
                       ((probe.du_bytes(HOME / "snapshot-store") or 0) - (store_before or 0)) / 2**20,
                       kind=kind, **fields)
        top = newest_cache_entry_mib(offset_time=r["start_ns"])
        if top is not None:
            ctx.rec.sample("dump_top_mib", top, kind=kind, **fields)
        if ok:
            ctx.server.delete_snapshot(r["body"]["snapshotID"])
    elif kind == "pause":
        r = ctx.server.pause(sid, check=False)
        ok = r["status"] // 100 == 2
        cap = capture_fields(ctx.server, offset, "container paused")
        top = pause_dump_mib(sid)
        if top is not None:
            ctx.rec.sample("dump_top_mib", top, kind=kind, **fields)
        resumed = ctx.server.resume(sid, check=False)
        ok = ok and resumed["status"] // 100 == 2
    else:
        r = ctx.server.fork(sid, 1, check=False)
        ok = len(r["kids"]) == 1
        cap = capture_fields(ctx.server, offset, "container captured for a full fork")
        if ok:
            ctx.rec.check("fork child verifies", ctx.ws.verify(r["kids"][0])[0], **fields)
            ctx.server.delete(r["kids"][0])
    ctx.rec.sample(f"{kind}_api_ms", r["ms"], ok=ok, kind=kind, **fields)
    for key in ("frozen_ms", "capture_ms", "dump_ms", "pre_dump_ms"):
        if number(cap, key) is not None:
            ctx.rec.sample(key, number(cap, key), kind=kind,
                           shared_parent=cap.get("shared_parent"), **fields)
    trust = dump_trust(sid)
    if trust:
        ctx.rec.sample("trusted_tasks", trust[0], kind=kind, untrusted=trust[1], **fields)
    ctx.rec.check(f"{kind} source verifies", ctx.ws.verify(sid)[0], **fields)
    return ok


def newest_cache_entry_mib(offset_time):
    """Top-level page images of the dump-cache entry made after offset_time."""
    cache = HOME / "container/dump-cache"
    if not cache.exists():
        return None
    newest = None
    for entry in cache.iterdir():
        if entry.name.startswith(".") or entry.name.startswith("linked-"):
            continue
        mtime = entry.stat().st_mtime_ns
        if mtime >= offset_time and (newest is None or mtime > newest.stat().st_mtime_ns):
            newest = entry
    if newest is None:
        return None
    return sum(p.stat().st_size for p in newest.glob("pages-*.img")) / 2**20


def dump_trust(sandbox_id):
    """(trusted, untrusted) task counts in the sandbox's last CRIU dump log."""
    work = HOME / "container/sandboxes"
    logs = sorted(work.glob(f"*{sandbox_id}*/criu/dump.log"), key=lambda p: p.stat().st_mtime)
    if not logs:
        return None
    text = logs[-1].read_text(errors="replace")
    return (len(re.findall(r"share-pages: pid \d+ trusts", text)),
            len(re.findall(r"share-pages: pid \d+ does not trust", text)))


# -- E7: density ---------------------------------------------------------------------

def budget_bytes(args):
    if getattr(args, "budget_mib", None):
        return int(args.budget_mib) << 20
    limit = probe.read_int(probe.CGROUP / "memory.max")
    avail = probe.read_kv("/proc/meminfo").get("MemAvailable", 0) * 1024
    return int(0.75 * min(limit or avail, avail + (probe.read_int(probe.CGROUP / "memory.current") or 0)))


def e7(ctx):
    size = mib(ctx.args, 1024)
    _, template = source_with_workset(ctx, size)
    budget = budget_bytes(ctx.args)
    ids = []
    step = int(getattr(ctx.args, "batch", None) or 4)
    cap = int(ctx.args.samples or 400)
    while len(ids) < cap:
        current = probe.read_int(probe.CGROUP / "memory.current") or 0
        if current + step * (64 << 20) > budget:
            break
        batch = launch_batch(ctx, template, step)
        ids += batch
        if len(batch) < step:
            break
        for sid in batch:
            ctx.ws.ctl(sid, "touch")
            if getattr(ctx.args, "write_permille", None):
                ctx.ws.ctl(sid, "write", int(ctx.args.write_permille), 99)
        if (probe.read_int(probe.CGROUP / "memory.current") or 0) > budget:
            break
    oks = [ctx.ws.verify(sid)[0] for sid in ids]
    alive = sum(oks)
    ctx.rec.check("all dense sandboxes verify", all(oks), alive=alive, total=len(ids))
    ctx.rec.sample("max_sandboxes", alive, budget_mib=budget >> 20, mib=size,
                   write_permille=getattr(ctx.args, "write_permille", None))
    memory_samples(ctx, ids, "dense")
    delete_all(ctx.server, ids)


# -- E8: interleaved writes --------------------------------------------------------

def e8(ctx):
    size = mib(ctx.args, 1024)
    _, template = source_with_workset(ctx, size)
    for k in [int(x) for x in (ctx.args.levels or "2,10,100").split(",")]:
        sid = ctx.server.launch(template)["body"]["sandboxID"]
        ctx.ws.ctl(sid, "stride", k)
        ctx.server.pause(sid)
        start = time.monotonic()
        ctx.server.resume(sid)
        ctx.rec.sample("resume_ms", (time.monotonic() - start) * 1000, stride=k)
        r = ctx.server.fork(sid, 4, check=False)
        oks = [ctx.ws.verify(kid)[0] for kid in r["kids"]]
        ctx.rec.check("interleaved children verify", all(oks) and len(oks) == 4, stride=k)
        memory_samples(ctx, r["kids"], "after-verify", stride=k)
        delete_all(ctx.server, r["kids"] + [sid])


# -- E9: execution overhead --------------------------------------------------------

def e9(ctx):
    size = mib(ctx.args, 256)
    _, template = source_with_workset(ctx, size)
    sid = ctx.server.launch(template)["body"]["sandboxID"]
    for i in range(int(ctx.args.samples or 200) + 5):
        r = ctx.server.exec(sid, "true", timeout=30)
        ctx.rec.sample("exec_ms", r["ms"], ok=r["code"] == 0, warmup=i < 5)
    for args, metric, key in [(("cpu", 5), "cpu_iters_per_s", "iters_per_s"),
                              (("syscall", 2000000), "syscall_ns", "ns"),
                              (("mmap", 20000), "mmap_ns", "ns")]:
        for _ in range(3):
            out = ctx.ws.micro(sid, *args)
            ctx.rec.sample(metric, out.get(key), ok=key in out, where="sandbox", detail=out)
    for where, path in (("rootfs", "/root"), ("tmp", "/tmp")):
        out = ctx.ws.micro(sid, "fileio", path, 256)
        for key in ("seq_write_mib_s", "seq_read_mib_s", "rand_write_fsync_ops_s"):
            ctx.rec.sample(f"fileio_{key}", out.get(key), ok=key in out, where=where)
    for _ in range(3):
        r = ctx.ws.ctl(sid, "bench_madvise", 20000)
        m = re.match(r"shared_ns (\d+) private_ns (\d+)", r["answer"])
        if m:
            ctx.rec.sample("madvise_shared_ns", int(m.group(1)))
            ctx.rec.sample("madvise_private_ns", int(m.group(2)))
    r = ctx.ws.ctl(sid, "dontneed", 7)
    ctx.rec.sample("dontneed_result", r["answer"], ok=r["ok"])


def e9_host(rec, bins):
    """The same microbenchmarks on the host (dev container), for ratios."""
    import subprocess
    for args, metric, key in [(("cpu", "5"), "cpu_iters_per_s", "iters_per_s"),
                              (("syscall", "2000000"), "syscall_ns", "ns"),
                              (("mmap", "20000"), "mmap_ns", "ns")]:
        for _ in range(3):
            out = json.loads(subprocess.run([str(bins["micro"]), *args], capture_output=True,
                                            text=True).stdout)
            rec.sample(metric, out.get(key), where="host")


# -- E10: real runtimes ------------------------------------------------------------

PY_WORKLOAD = r'''
import gc, hashlib, json, random, sys
random.seed(7)
mib = int(sys.argv[1])
data = [bytes(random.getrandbits(8) for _ in range(1024)) for _ in range(mib * 1024 // 4)]
table = {i: [i] * 32 for i in range(mib * 200)}
gc.collect()
digest = hashlib.sha256(b"".join(data[:2000])).hexdigest()
print(json.dumps({"digest": digest, "objects": len(data) + len(table)}))
'''


def e10(ctx):
    """A Python heap (lists, dicts, gc) through launch, fork and pause."""
    img = getattr(ctx.args, "image", None) or "docker.io/library/python:3.12"
    size = mib(ctx.args, 256)
    r = ctx.server.create(img, memory_mb=size * 4 + 768)
    sid = r["body"]["sandboxID"]
    ctx.server.exec(sid, "mkdir -p /root/bench && cat > /root/bench/heap.py <<'EOF'\n"
                    + PY_WORKLOAD + "\nimport time\nprint('ready', flush=True)\n"
                    "open('/root/bench/heap.ready','w').write(digest)\ntime.sleep(10**9)\nEOF",
                    user="root")
    ctx.server.exec(sid, f"nohup python3 /root/bench/heap.py {size} > /root/bench/heap.out 2>&1 &",
                    user="root")
    deadline = time.monotonic() + 900
    digest = ""
    while time.monotonic() < deadline and not digest:
        digest = ctx.server.exec(sid, "cat /root/bench/heap.ready 2>/dev/null", user="root")["stdout"].strip()
        time.sleep(2)
    ctx.rec.check("python heap built", bool(digest))
    snap = ctx.server.snapshot(sid)["body"]["snapshotID"]
    ids = launch_batch_plain(ctx, snap, 4)
    alive = [ctx.server.exec(i, "pgrep -f heap.py >/dev/null && cat /root/bench/heap.ready",
                             user="root")["stdout"].strip() == digest for i in ids]
    ctx.rec.check("python launches keep their heap", all(alive), n=len(ids))
    memory_samples(ctx, ids, "python-launched")
    r = ctx.server.fork(ids[0], 2, check=False)
    memory_samples(ctx, r["kids"], "python-forked")
    p = ctx.server.pause(ids[1], check=False)
    ctx.rec.sample("pause_ms", p["ms"], ok=p["status"] // 100 == 2, workload="python")
    q = ctx.server.resume(ids[1], check=False)
    ctx.rec.sample("resume_ms", q["ms"], ok=q["status"] // 100 == 2, workload="python")
    delete_all(ctx.server, ids + r["kids"] + [sid])


def launch_batch_plain(ctx, template, n):
    with ThreadPoolExecutor(max_workers=n) as pool:
        rs = list(pool.map(lambda _: ctx.server.launch(template, check=False), range(n)))
    for r in rs:
        ctx.rec.sample("launch_http_ms", r["ms"], ok=r["status"] == 201, n=n)
    return [r["body"]["sandboxID"] for r in rs if r["status"] == 201]


# -- E14: soak -----------------------------------------------------------------------

def e14(ctx):
    """Mixed launch, exec, write, fork, pause/resume, snapshot and delete."""
    import random
    rng = random.Random(int(getattr(ctx.args, "seed", None) or 1))
    size = mib(ctx.args, 256)
    _, template = source_with_workset(ctx, size)
    duration = float(getattr(ctx.args, "duration_s", None) or 3600)
    target = int(getattr(ctx.args, "concurrency", None) or 16)
    live = []
    end = time.monotonic() + duration
    errors = 0
    while time.monotonic() < end:
        # Launches, forks (two children) and snapshot launches only while
        # they keep the live set within the target.
        room = target - len(live)
        op = rng.choices(["launch", "exec", "write", "fork", "pause", "snapshot", "delete"],
                         [25 if room > 0 else 0, 25, 15, 8 if room >= 2 else 0, 8,
                          4 if room > 0 else 0, 15])[0]
        if not live:
            op = "launch"
        try:
            if op == "launch":
                r = ctx.server.launch(template)
                live.append(r["body"]["sandboxID"])
                ok = ctx.ws.verify(live[-1])[0]
            elif op == "exec":
                ok = ctx.server.exec(rng.choice(live), "true")["code"] == 0
            elif op == "write":
                sid = rng.choice(live)
                wrote = ctx.ws.ctl(sid, "write", rng.choice([10, 100]), rng.randrange(1 << 20))
                ok = wrote["ok"] and ctx.ws.verify(sid)[0]
            elif op == "fork":
                # Children that started are live even if another failed.
                r = ctx.server.fork(rng.choice(live), 2, check=False)
                live += r["kids"]
                ok = len(r["kids"]) == 2 and all(ctx.ws.verify(k)[0] for k in r["kids"])
            elif op == "pause":
                sid = rng.choice(live)
                ctx.server.pause(sid)
                ctx.server.resume(sid)
                ok = ctx.ws.verify(sid)[0]
            elif op == "snapshot":
                sid = rng.choice(live)
                snap = ctx.server.snapshot(sid)["body"]["snapshotID"]
                r = ctx.server.launch(snap)
                live.append(r["body"]["sandboxID"])
                ok = ctx.ws.verify(live[-1])[0]
                ctx.server.delete_snapshot(snap)
            else:
                sid = live.pop(rng.randrange(len(live)))
                ok = ctx.server.delete(sid)["status"] == 204
        except Exception as err:  # counted, not fatal
            ok = False
            ctx.rec.check(f"soak {op}", False, error=str(err)[:300])
        errors += not ok
        ctx.rec.sample("soak_op_ok", int(ok), op=op, live=len(live))
    ctx.rec.sample("soak_errors", errors, live=len(live))
    delete_all(ctx.server, live)


# -- E0: image warm-up (run.sh, before the measured rounds) --------------------------

def e0(ctx):
    """One sandbox from each image the run uses (--image, the --tasks images),
    so the node's image cache holds them converted. run.sh runs it on the seed
    home before the rounds, which copy that cache: no round pulls an image."""
    images = {ctx.args.image} if ctx.args.image else set()
    if ctx.args.tasks:
        for line in Path(ctx.args.tasks).read_text().splitlines():
            if line.strip():
                images.add(json.loads(line)["image"])
    for image in sorted(images):
        ok = False
        for attempt in range(3):
            t0 = time.monotonic()
            body = {"image": image, "backend": ctx.server.profile.backend, "cpuCount": 1,
                    "memoryMB": 1024, "timeout": 3600, "autoPause": False}
            r = ctx.server.request("POST", "/sandboxes-cold", body, timeout=3600)
            ok = r["status"] == 201
            ctx.rec.sample("warm_create_ms", (time.monotonic() - t0) * 1000, ok=ok,
                           image=image, attempt=attempt)
            if ok:
                ctx.server.delete(r["body"]["sandboxID"])
                break
        ctx.rec.check(f"image {image} is in the image cache", ok)


EXPERIMENTS = {"E0": e0, "E1": e1, "E2": e2, "E3": e3, "E4": e4, "E5": e5, "E6": e6, "E7": e7,
               "E8": e8, "E9": e9, "E10": e10, "E14": e14}
