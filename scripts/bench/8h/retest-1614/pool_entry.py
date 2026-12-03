"""Run stock E3 with a measured network pool target and startup time."""
import json
import os
import re
import sys
import time

sys.path.insert(0, "/src/scripts/benchmark")
import bench
from aenvbench import experiments, profiles
from aenvbench.server import Server

watermark = int(os.environ["BENCH_NET_LOW"])
if watermark not in (2, 16, 32):
    raise ValueError("unexpected pool watermark")

make_config = profiles.Profile.server_toml
start_server = Server.__enter__
launch_batch = experiments.launch_batch
times = {"low_watermark": watermark}

def pool_config(self, overrides=None):
    text = make_config(self, overrides)
    for section, key, old, new in (("pool", "low_watermark", "2", str(watermark)),
                                    ("pool.firecracker", "enabled", "true", "false")):
        pattern = rf"(?ms)(^\[{re.escape(section)}\]\n(?:(?!^\[).)*?^{key} = ){old}$"
        text, count = re.subn(pattern, lambda m: m[1] + new, text)
        if count != 1:
            raise ValueError(f"expected one {section}.{key} in the private configuration")
    if not re.search(r"(?ms)^\[pool.block\]\n(?:(?!^\[).)*?^enabled = false$",text):
        raise ValueError("block pool must already be disabled")
    return text

def start(self):
    times["start_ns"] = time.monotonic_ns()
    result = start_server(self)
    times["ready_ns"] = time.monotonic_ns()
    return result

def observe(ctx, template, n):
    times["batch_start_ns"] = time.monotonic_ns()
    ids = launch_batch(ctx, template, n)
    (ctx.server.dir/"network-watermark.json").write_text(json.dumps({**times,"ids":ids})+"\n")
    return ids

profiles.Profile.server_toml = pool_config
Server.__enter__ = start
experiments.launch_batch = observe
raise SystemExit(bench.main())
