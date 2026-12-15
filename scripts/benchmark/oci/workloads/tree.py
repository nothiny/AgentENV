"""Controlled multi-process, multi-thread, multi-VMA, multi-FD scaling workload."""
import shlex
from . import WorkloadSpec

GUEST_TREE_PY = r'''
"""Resident multi-process tree with distinct VMAs, live threads, open FDs, and pipes."""
import ctypes
import hashlib
import json
import mmap
import os
from pathlib import Path
import resource
import select
import socket
import sys
import threading

PROT_NONE = 0
PAGE_SIZE = os.sysconf("SC_PAGE_SIZE")
LIBC = ctypes.CDLL(None, use_errno=True)
LIBC.mprotect.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int]
LIBC.mprotect.restype = ctypes.c_int


def alloc_distinct_vmas(total_bytes: int, rw_vmas: int) -> list[tuple[mmap.mmap, int]]:
    """Allocate rw_vmas anonymous mappings separated by PROT_NONE guard pages.

    Trailing PROT_NONE pages prevent Linux vma_merge() from collapsing adjacent
    anonymous regions into a single VMA. Each pair yields 2 distinct VMAs.
    """
    rw_vmas = max(1, rw_vmas)
    chunk = max(PAGE_SIZE, ((total_bytes // rw_vmas) + PAGE_SIZE - 1) & ~(PAGE_SIZE - 1))
    regions: list[tuple[mmap.mmap, int]] = []
    # Fill with fast pseudorandom blocks so every page is faulted and non-zero.
    seed_block = os.urandom(1 << 20)
    for idx in range(rw_vmas):
        mm = mmap.mmap(-1, chunk + PAGE_SIZE, flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS)
        offset = 0
        while offset < chunk:
            take = min(len(seed_block), chunk - offset)
            # Mix index byte so every VMA has distinct content.
            mm[offset:offset + take] = seed_block[:take]
            mm[offset] = (mm[offset] + idx) & 0xFF
            offset += take
        addr = ctypes.addressof(ctypes.c_char.from_buffer(mm))
        if LIBC.mprotect(addr + chunk, PAGE_SIZE, PROT_NONE) != 0:
            err = ctypes.get_errno()
            raise OSError(err, f"mprotect guard page failed: {os.strerror(err)}")
        regions.append((mm, chunk))
    return regions


def start_worker_threads(extra_threads: int):
    """Spawn resident threads that answer a barrier round-trip on every probe."""
    if extra_threads <= 0:
        return lambda: 1
    gate = threading.Barrier(extra_threads + 1)
    done = threading.Barrier(extra_threads + 1)
    alive = [0] * extra_threads

    def loop(slot: int):
        while True:
            gate.wait()
            alive[slot] += 1
            done.wait()

    for slot in range(extra_threads):
        t = threading.Thread(target=loop, args=(slot,), daemon=True)
        t.start()

    def ping() -> int:
        gate.wait()
        done.wait()
        return 1 + extra_threads

    return ping


def open_sentinel_fds(fd_dir: Path, worker_idx: int, count: int):
    """Keep real file descriptors and an epoll FD open across checkpoint/restore."""
    files = []
    sentinels = []
    for j in range(count):
        p = fd_dir / f"w{worker_idx}_f{j}.dat"
        payload = f"worker={worker_idx}:fd={j}:pid={os.getpid()}\n".encode()
        p.write_bytes(payload)
        f = p.open("rb")
        files.append(f)
        sentinels.append(payload)
    ep = select.epoll()
    return files, sentinels, ep


def verify_fds(files, sentinels) -> None:
    for f, expected in zip(files, sentinels):
        f.seek(0)
        got = f.read()
        if got != expected:
            raise RuntimeError(f"open FD content mismatch: {got!r} != {expected!r}")


def hash_regions(regions: list[tuple[mmap.mmap, int]]) -> str:
    h = hashlib.sha256()
    for mm, size in regions:
        h.update(memoryview(mm)[:size])
    return h.hexdigest()


def mutate_regions(regions: list[tuple[mmap.mmap, int]]) -> None:
    """Dirty 1 byte in every hundredth 4 KiB page across all RW VMAs."""
    stride = 100 * PAGE_SIZE
    for mm, size in regions:
        for off in range(0, size, stride):
            mm[off] ^= 1


def run_worker(worker_idx: int, req_fd: int, rep_fd: int,
               fd_dir: Path, bytes_per_proc: int, rw_vmas: int,
               threads_per_proc: int, fds_per_proc: int) -> None:
    req_f = os.fdopen(req_fd, "r", buffering=1)
    rep_f = os.fdopen(rep_fd, "w", buffering=1)
    regions = alloc_distinct_vmas(bytes_per_proc, rw_vmas)
    ping_threads = start_worker_threads(threads_per_proc - 1)
    files, sentinels, _ep = open_sentinel_fds(fd_dir, worker_idx, fds_per_proc)
    worker_nonce = os.urandom(8).hex()
    rep_f.write(json.dumps({"ready": True, "pid": os.getpid()}) + "\n")
    rep_f.flush()
    for line in req_f:
        cmd = line.strip()
        if not cmd:
            continue
        if cmd == "MUTATE":
            mutate_regions(regions)
        verify_fds(files, sentinels)
        t_alive = ping_threads()
        digest = hash_regions(regions)
        rep_f.write(json.dumps({
            "idx": worker_idx,
            "nonce": worker_nonce,
            "threads": t_alive,
            "digest": digest,
        }) + "\n")
        rep_f.flush()


def serve(root: Path, volume: Path, total_mib: int,
          procs: int, threads_per_proc: int, extra_vmas_per_proc: int,
          fds_per_proc: int) -> None:
    try:
        soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
        want = min(hard, max(soft, procs * 4 + fds_per_proc + 256))
        if want > soft:
            resource.setrlimit(resource.RLIMIT_NOFILE, (want, hard))
    except OSError:
        pass

    fd_dir = root / "fds"
    fd_dir.mkdir(parents=True, exist_ok=True)
    # Each RW+guard pair produces 2 distinct VMAs.
    rw_vmas = max(1, extra_vmas_per_proc // 2)
    bytes_per_proc = max(1 << 20, (total_mib << 20) // max(1, procs))

    # Fork child workers BEFORE allocating coordinator memory so interpreter pages stay COW.
    workers = []
    for idx in range(1, procs):
        c2w_r, c2w_w = os.pipe()
        w2c_r, w2c_w = os.pipe()
        pid = os.fork()
        if pid == 0:
            os.close(c2w_w)
            os.close(w2c_r)
            for prev_w, prev_r in workers:
                prev_w.close()
                prev_r.close()
            try:
                run_worker(idx, c2w_r, w2c_w, fd_dir, bytes_per_proc,
                           rw_vmas, threads_per_proc, fds_per_proc)
            finally:
                os._exit(0)
        os.close(c2w_r)
        os.close(w2c_w)
        workers.append((os.fdopen(c2w_w, "w", buffering=1),
                        os.fdopen(w2c_r, "r", buffering=1)))

    # Offset the coordinator's post-fork mmap addresses by one PROT_NONE page so
    # its [start, end] VMA ranges do not accidentally coincide with forked
    # workers (which would otherwise trip CRIU's check_cow_vmas() heuristic).
    _coord_va_anchor = mmap.mmap(-1, (64 << 20) + PAGE_SIZE, flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS, prot=PROT_NONE)
    # Coordinator holds its own slice as worker 0.
    regions = alloc_distinct_vmas(bytes_per_proc, rw_vmas)
    ping_threads = start_worker_threads(threads_per_proc - 1)
    files, sentinels, _ep = open_sentinel_fds(fd_dir, 0, fds_per_proc)
    nonce = os.urandom(16).hex()
    generation = 0
    markers = (root / "marker", volume / "marker")

    # Wait for all forked workers to finish allocating memory, VMAs, threads, and FDs.
    for _, rep_f in workers:
        line = rep_f.readline()
        info = json.loads(line)
        if not info.get("ready"):
            raise RuntimeError(f"worker failed to start: {line!r}")

    def publish():
        for path in markers:
            with path.open("w") as f:
                f.write(str(generation))
                f.flush()
                os.fsync(f.fileno())

    publish()

    sock_path = root / "ctl.sock"
    sock_path.unlink(missing_ok=True)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(str(sock_path))
    srv.listen(16)
    (root / "ready").write_text(str(os.getpid()))

    while True:
        conn, _ = srv.accept()
        with conn:
            cmd = conn.recv(64).decode().strip()
            if cmd == "MUTATE":
                mutate_regions(regions)
                for req_f, _ in workers:
                    req_f.write("MUTATE\n")
                    req_f.flush()
                generation += 1
                publish()
            else:
                for req_f, _ in workers:
                    req_f.write("CHECK\n")
                    req_f.flush()

            if any(p.read_text().strip() != str(generation) for p in markers):
                resp = {"error": "inconsistent filesystem markers"}
            else:
                verify_fds(files, sentinels)
                total_threads = ping_threads()
                combined = hashlib.sha256()
                combined.update(f"0:{nonce}:{hash_regions(regions)}\n".encode())
                for _, rep_f in workers:
                    row = json.loads(rep_f.readline())
                    total_threads += int(row["threads"])
                    combined.update(f"{row['idx']}:{row['nonce']}:{row['digest']}\n".encode())
                resp = {
                    "nonce": nonce,
                    "generation": generation,
                    "digest": combined.hexdigest(),
                    "workers": procs,
                    "threads": total_threads,
                }
            conn.sendall((json.dumps(resp) + "\n").encode())


if __name__ == "__main__":
    serve(
        Path(sys.argv[1]),
        Path(sys.argv[2]),
        int(sys.argv[3]),
        int(sys.argv[4]),
        int(sys.argv[5]),
        int(sys.argv[6]),
        int(sys.argv[7]),
    )
'''

PROBE_TREE_PY = r'''
import json, socket, sys
cmd = "MUTATE\n" if sys.argv[1] == "1" else "CHECK\n"
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(120)
s.connect("/root/probe/ctl.sock")
s.sendall(cmd.encode())
buf = b""
while not buf.endswith(b"\n"):
    chunk = s.recv(4096)
    if not chunk:
        break
    buf += chunk
data = json.loads(buf.decode())
if "error" in data:
    raise SystemExit(data["error"])
print(json.dumps(data))
'''


def _make_tree_workload(
    name: str,
    description: str,
    total_mib: int,
    procs: int,
    threads_per_proc: int,
    extra_vmas_per_proc: int,
    fds_per_proc: int,
) -> WorkloadSpec:
    def start_cmd() -> str:
        prog = shlex.quote(GUEST_TREE_PY)
        return f"""mkdir -p /root/probe
cat > /root/probe/guest_tree.py <<'PYEOF'
{GUEST_TREE_PY}
PYEOF
nohup python3 /root/probe/guest_tree.py /root/probe /data {total_mib} {procs} {threads_per_proc} {extra_vmas_per_proc} {fds_per_proc} </dev/null >/root/probe/log 2>&1 &
for i in $(seq 1 1800); do
  test -s /root/probe/ready && test -S /root/probe/ctl.sock && exit 0
  sleep 0.1
done
tail -n 50 /root/probe/log >&2 || true
exit 1"""

    def probe_cmd(write: bool) -> str:
        flag = "1" if write else "0"
        return f"python3 -c {shlex.quote(PROBE_TREE_PY)} {flag}"

    return WorkloadSpec(
        name=name,
        category="tree",
        description=description,
        image_key="python",
        cpu_count=4,
        memory_mb=4096,
        volume_mb=256,
        start_cmd=start_cmd,
        probe_cmd=probe_cmd,
    )


def tree_workloads(total_mib: int = 512) -> list[WorkloadSpec]:
    return [
        _make_tree_workload(
            "T1-single",
            f"1 proc, 1 thread, ~2 extra VMAs, 4 FDs ({total_mib} MiB)",
            total_mib=total_mib, procs=1, threads_per_proc=1, extra_vmas_per_proc=2, fds_per_proc=4,
        ),
        _make_tree_workload(
            "T2-medium",
            f"16 procs, 64 threads, ~512 extra VMAs, 256 FDs ({total_mib} MiB)",
            total_mib=total_mib, procs=16, threads_per_proc=4, extra_vmas_per_proc=32, fds_per_proc=16,
        ),
        _make_tree_workload(
            "T3-large",
            f"64 procs, 256 threads, ~2048 extra VMAs, 1024 FDs ({total_mib} MiB)",
            total_mib=total_mib, procs=64, threads_per_proc=4, extra_vmas_per_proc=32, fds_per_proc=16,
        ),
        _make_tree_workload(
            "T4-extreme",
            f"128 procs, 512 threads, ~4096 extra VMAs, 2048 FDs ({total_mib} MiB)",
            total_mib=total_mib, procs=128, threads_per_proc=4, extra_vmas_per_proc=32, fds_per_proc=16,
        ),
    ]
