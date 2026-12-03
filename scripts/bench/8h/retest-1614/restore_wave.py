"""Keep the stock E3 operations and identify each 32-instance wave on the same source."""
import json
import sys
import time

sys.path.insert(0, "/src/scripts/benchmark")
import bench
from aenvbench import experiments

original = experiments.launch_batch
wave = 0


def observe(ctx, template, count):
    global wave
    wave += 1
    before=time.time_ns()
    ids=original(ctx, template, count)
    with (ctx.server.dir/"waves.jsonl").open("a") as out:
        print(json.dumps({"wave":wave,"count":count,"source":template,"ids":ids,
                          "start_ns":before,"end_ns":time.time_ns()}),file=out)
    return ids


experiments.launch_batch=observe
raise SystemExit(bench.main())
