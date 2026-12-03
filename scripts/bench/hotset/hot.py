"""A memory image with a working set: the workload of hotset.sh.

  hot.py DIR MIB

Maps MIB MiB of anonymous memory, page i holding i in its first 8 bytes,
writes DIR/ready, then serves commands written to DIR/cmd ("NUM OP ARGS"),
answering in DIR/done ("NUM ok|bad ELAPSED_MS PAGES"):

  touch PHASE SEED PERMILLE  read the first bytes of phase PHASE's region
                             (one eighth of the pages) and PERMILLE/1000 of
                             all pages (chosen by SEED); bad if a page does
                             not hold its number
  write SEED PERMILLE        write bytes 8..16 of PERMILLE/1000 of the pages

So a step's working set is one region plus a few scattered pages, and a
phase change moves it: what a snapshot's hot set records is either the
next step's working set or a stale one.
"""

import mmap
import os
import random
import sys
import time

D, MIB = sys.argv[1], int(sys.argv[2])
P = 4096
N = MIB * 256
REGION = N // 8

m = mmap.mmap(-1, N * P, flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS)
for i in range(N):
    m[i * P:i * P + 8] = i.to_bytes(8, "little")


def put(name, text):
    with open(f"{D}/{name}.tmp", "w") as f:
        f.write(text)
    os.replace(f"{D}/{name}.tmp", f"{D}/{name}")


def pages(seed, permille):
    return random.Random(seed).sample(range(N), N * permille // 1000)


put("ready", f"{N}\n")
last = ""
while True:
    time.sleep(0.01)
    try:
        cmd = open(f"{D}/cmd").read()
    except OSError:
        continue
    if cmd == last:
        continue
    last = cmd
    f = cmd.split()
    num, op = f[0], f[1]
    t0 = time.monotonic()
    bad, count = 0, 0
    if op == "touch":
        phase, seed, permille = int(f[2]), int(f[3]), int(f[4])
        want = list(range(phase * REGION, (phase + 1) * REGION)) + pages(seed, permille)
        for i in want:
            if int.from_bytes(m[i * P:i * P + 8], "little") != i:
                bad += 1
        count = len(want)
    elif op == "write":
        seed, permille = int(f[2]), int(f[3])
        stamp = seed.to_bytes(8, "little")
        for i in pages(seed, permille):
            m[i * P + 8:i * P + 16] = stamp
            count += 1
    ms = (time.monotonic() - t0) * 1000
    put("done", f"{num} {'bad' if bad else 'ok'} {ms:.1f} {count}\n")
