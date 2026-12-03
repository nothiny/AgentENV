"""E18: language runtimes under shared pages (week-1 checks 2 and 3).

For each runtime (--levels, default py,pyjemalloc,go) a daemon builds a heap
of --mib MiB, the sandbox is snapshotted, and 4 sandboxes are launched from
it. Then --samples cycles (default 6) run on all of them: each frees and
reallocates part of the heap (the allocator returns memory with madvise) and
rewrites 2% of it; the last cycle frees half the heap. Between cycles the
first sandbox is paused and resumed.

Recorded: the restore's mapped/overlaid/read page counts (mapped ratio), the
memory of every sandbox after every cycle (with shared pages, what the
DONTNEED guard keeps), and checks that every sandbox ends each cycle in the
same heap state.
"""

import time
from concurrent.futures import ThreadPoolExecutor

from .experiments import delete_all, launch_batch_plain, memory_samples, mib, restore_log_samples

D = "/root/bench"

PY = r'''
import gc, hashlib, os, random, sys, time
MIB = int(sys.argv[1]); D = "/root/bench"; CHUNK = 64 * 1024
base = random.Random(1).randbytes(CHUNK)
def chunk(i):
    b = bytearray(base); b[0:8] = i.to_bytes(8, "little"); return b
big = [chunk(i) for i in range(MIB * 2**20 * 6 // 10 // CHUNK)]
small = [{"k": i, "v": str(i) * 4} for i in range(MIB * 2**20 * 4 // 10 // 250)]
def digest():
    h = hashlib.sha256()
    for b in big: h.update(b)
    for d in small[::31]: h.update(repr(d).encode())
    h.update(str((len(big), len(small))).encode())
    return h.hexdigest()
def put(name, text):
    with open(f"{D}/{name}.tmp", "w") as f: f.write(text)
    os.replace(f"{D}/{name}.tmp", f"{D}/{name}")
put("ready", digest())
last = ""
while True:
    time.sleep(0.02)
    try: cmd = open(f"{D}/cmd").read()
    except OSError: continue
    if cmd == last: continue
    last = cmd
    num, op = cmd.split()[:2]; num = int(num); r = random.Random(1000 + num)
    if op == "step":
        for k in r.sample(range(len(big)), len(big) // 50): big[k][8:16] = num.to_bytes(8, "little")
        for k in r.sample(range(len(big)), len(big) // 20): big[k] = chunk(k)
        for k in r.sample(range(len(small)), len(small) // 50): small[k] = {"k": k, "v": str(num) * 4}
    elif op == "shrink":
        del big[len(big) // 2:]; del small[len(small) // 2:]
    gc.collect()
    if op == "shrink": time.sleep(3)  # allocator decay (jemalloc dirty_decay_ms=1000)
    put("done", f"{num} {digest()}\n")
'''

GO = r'''
package main

import (
	"crypto/sha256"
	"encoding/binary"
	"fmt"
	"math/rand"
	"os"
	"runtime"
	"runtime/debug"
	"strconv"
	"strings"
	"time"
)

const D = "/root/bench"
const CHUNK = 64 * 1024

var base = make([]byte, CHUNK)

func chunk(i int) []byte {
	b := make([]byte, CHUNK)
	copy(b, base)
	binary.LittleEndian.PutUint64(b, uint64(i))
	return b
}

func digest(big [][]byte) string {
	h := sha256.New()
	for _, b := range big {
		h.Write(b)
	}
	fmt.Fprintf(h, "%d", len(big))
	return fmt.Sprintf("%x", h.Sum(nil))
}

func put(name, text string) {
	os.WriteFile(D+"/"+name+".tmp", []byte(text), 0644)
	os.Rename(D+"/"+name+".tmp", D+"/"+name)
}

func main() {
	mib, _ := strconv.Atoi(os.Args[1])
	rand.New(rand.NewSource(1)).Read(base)
	big := make([][]byte, mib*1024*1024/CHUNK)
	for i := range big {
		big[i] = chunk(i)
	}
	put("ready", digest(big))
	last := ""
	for {
		time.Sleep(20 * time.Millisecond)
		c, err := os.ReadFile(D + "/cmd")
		if err != nil || string(c) == last {
			continue
		}
		last = string(c)
		f := strings.Fields(last)
		num, _ := strconv.Atoi(f[0])
		r := rand.New(rand.NewSource(int64(1000 + num)))
		switch f[1] {
		case "step":
			for j := 0; j < len(big)/50; j++ {
				binary.LittleEndian.PutUint64(big[r.Intn(len(big))][8:], uint64(num))
			}
			for j := 0; j < len(big)/20; j++ {
				k := r.Intn(len(big))
				big[k] = chunk(k)
			}
		case "shrink":
			for k := len(big) / 2; k < len(big); k++ {
				big[k] = nil
			}
			big = big[:len(big)/2]
		}
		runtime.GC()
		debug.FreeOSMemory()
		put("done", fmt.Sprintf("%d %s\n", num, digest(big)))
	}
}
'''

RUNTIMES = {
    "py": {"image": "docker.io/library/python:3.12", "file": "zoo.py", "source": PY,
           "start": "python3 /root/bench/zoo.py {mib}"},
    "pyjemalloc": {"image": "docker.io/library/python:3.12", "file": "zoo.py", "source": PY,
                   "setup": "apt-get update -qq >/dev/null && apt-get install -y -qq libjemalloc2 >/dev/null"
                            " && ls /usr/lib/x86_64-linux-gnu/libjemalloc.so.2",
                   "start": "env LD_PRELOAD=/usr/lib/x86_64-linux-gnu/libjemalloc.so.2"
                            " MALLOC_CONF=dirty_decay_ms:1000,muzzy_decay_ms:0"
                            " python3 /root/bench/zoo.py {mib}"},
    "go": {"image": "docker.io/library/golang:1.22", "file": "main.go", "source": GO,
           "setup": "cd /root/bench && export PATH=/usr/local/go/bin:$PATH GOCACHE=/root/.cache/go"
                    " GOFLAGS=-mod=mod && (go mod init zoo >/dev/null 2>&1 || true) && go build -o zoo .",
           "start": "env GOGC=50 /root/bench/zoo {mib}"},
}


def e18(ctx):
    names = (ctx.args.levels or "py,pyjemalloc,go").split(",")
    size = mib(ctx.args, 1024)
    cycles = int(ctx.args.samples or 6)
    for name in names:
        runtime(ctx, name, RUNTIMES[name], size, 4, cycles)


def runtime(ctx, name, rt, size, n, cycles):
    server = ctx.server
    r = server.create(rt["image"], memory_mb=size * 3 + 1024, cpu=2)
    src = r["body"]["sandboxID"]
    server.exec(src, f"mkdir -p {D} && cat > {D}/{rt['file']} <<'EOF'\n{rt['source']}\nEOF", user="root")
    if rt.get("setup"):
        s = server.exec(src, rt["setup"], timeout=1800, user="root")
        ctx.rec.check(f"{name} setup", s["code"] == 0, stderr=s["stderr"][-300:])
        if s["code"] != 0:
            server.delete(src)
            return
    start = rt["start"].format(mib=size)
    server.exec(src, f"cd {D} && nohup {start} > {D}/out 2>&1 &", user="root")
    want = ""
    deadline = time.monotonic() + 1200
    while time.monotonic() < deadline and not want:
        want = server.exec(src, f"cat {D}/ready 2>/dev/null", user="root")["stdout"].strip()
        time.sleep(2)
    ctx.rec.check(f"{name} heap built", bool(want),
                  out=server.exec(src, f"tail -5 {D}/out", user="root")["stdout"][-300:])
    if not want:
        server.delete(src)
        return
    memory_samples(ctx, [src], "source", lang=name)
    snap = server.snapshot(src)["body"]["snapshotID"]
    server.delete(src)

    ids = launch_batch_plain(ctx, snap, n)
    ctx.rec.check(f"{name} launches", len(ids) == n, n=len(ids))
    for j, sid in enumerate(ids):
        for metric, value in restore_log_samples(ctx.rec.dir, sid, f"{name}-launch-{j}").items():
            ctx.rec.sample(metric, value, lang=name, phase="launch", sandbox=sid)
    same = [server.exec(i, f"pgrep -f '/root/bench/[z]oo' >/dev/null && cat {D}/ready", user="root")["stdout"].strip()
            for i in ids]
    ctx.rec.check(f"{name} launches keep the heap", all(s == want for s in same))
    rows = memory_samples(ctx, ids, "launched", lang=name, cycle=0)
    memcg(ctx, rows, "launched", name, 0)

    for c in range(1, cycles + 1):
        op = "shrink" if c == cycles else "step"
        with ThreadPoolExecutor(max_workers=n) as pool:
            out = list(pool.map(lambda sid: step(server, sid, c, op), ids))
        ctx.rec.check(f"{name} cycle ends in the same heap everywhere",
                      len(set(out)) == 1 and bool(out[0]), cycle=c, op=op, digests=out)
        rows = memory_samples(ctx, ids, op, lang=name, cycle=c)
        memcg(ctx, rows, op, name, c)
        if c < cycles:
            p = server.pause(ids[0], check=False)
            ctx.rec.sample("pause_ms", p["ms"], ok=p["status"] // 100 == 2, lang=name, cycle=c)
            q = server.resume(ids[0], check=False)
            ctx.rec.sample("resume_ms", q["ms"], ok=q["status"] // 100 == 2, lang=name, cycle=c)
            for metric, value in restore_log_samples(ctx.rec.dir, ids[0], f"{name}-resume-{c}").items():
                ctx.rec.sample(metric, value, lang=name, phase="resume", cycle=c)
    delete_all(server, ids)
    server.delete_snapshot(snap)


def step(server, sid, num, op):
    r = server.exec(sid, f"echo '{num} {op}' > {D}/cmd.tmp && mv {D}/cmd.tmp {D}/cmd && "
                    f"for i in $(seq 3000); do grep -q '^{num} ' {D}/done 2>/dev/null && break; "
                    f"sleep 0.1; done; cat {D}/done", timeout=600, user="root")
    parts = r["stdout"].split()
    return parts[1] if len(parts) >= 2 and parts[0] == str(num) else ""


def memcg(ctx, rows, state, name, cycle):
    for sid, row in rows.items():
        for key in ("memcg_current", "memcg_anon", "memcg_file"):
            if row.get(key) is not None:
                ctx.rec.sample(key + "_mib", row[key] / 2**20, state=state, lang=name,
                               cycle=cycle, sandbox=sid)


EXPERIMENTS = {"E18": e18}
