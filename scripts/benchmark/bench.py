#!/usr/bin/env python3
"""Runs one round of one experiment with one profile (spec sections 5-7).

Run it through run.sh, which gives each round private server state:

  run.sh OUT E3 CT-share 3 -- --mib 1024 --levels 1,8,32

Directly (inside run.sh's private namespace):

  bench.py --out DIR --exp E3 --profile CT-share --round 1 [options]
"""

import argparse
import signal
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from aenvbench import experiments, guest, probe, profiles, replay, rl, zoo  # noqa: E402
from aenvbench.record import Recorder, Sampler  # noqa: E402
from aenvbench.server import Server  # noqa: E402

ALL = {**experiments.EXPERIMENTS, **rl.EXPERIMENTS, **zoo.EXPERIMENTS, **replay.EXPERIMENTS}
WORKLOADS = {"E1": "W-idle", "E2": "W-idle", "E3": "W-mem", "E4": "W-mem", "E5": "W-mem",
             "E6": "W-write-p", "E7": "W-mem", "E8": "W-interleave-k", "E9": "W-micro",
             "E10": "W-py", "E11": "W-swe", "E12": "W-swe", "E13": "W-swe", "E14": "mixed", "E15": "W-trace", "E18": "W-zoo"}


def parse(argv):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--out", required=True, type=Path)
    p.add_argument("--exp", required=True, choices=sorted(ALL, key=lambda e: int(e[1:])))
    p.add_argument("--profile", required=True, choices=sorted(profiles.PROFILES))
    p.add_argument("--round", type=int, default=1)
    p.add_argument("--set", action="append", default=[], metavar="KEY=VALUE",
                   help="extra [container] key, e.g. restore_concurrency=32")
    p.add_argument("--cache", default="hot", choices=["hot", "cold"])
    p.add_argument("--mib", type=int, help="working set (E3-E9, E14) or heap (E10) size")
    p.add_argument("--levels", help="comma list: concurrency, N, counts, permille, strides, G")
    p.add_argument("--samples", type=int, help="samples, repeats or episodes")
    p.add_argument("--image", help="image for cold creates")
    p.add_argument("--tasks", help="RL tasks JSONL (E11-E13)")
    p.add_argument("--task-limit", type=int)
    p.add_argument("--concurrency", type=int, help="E11 parallel groups; E14 live sandboxes")
    p.add_argument("--budget-mib", type=int, help="E7 memory budget")
    p.add_argument("--write-permille", type=int, help="E7 writes per sandbox")
    p.add_argument("--batch", type=int, help="E7 launches per step")
    p.add_argument("--branch", type=int)
    p.add_argument("--depth", type=int)
    p.add_argument("--max-live", type=int)
    p.add_argument("--duration-s", type=float, help="E14")
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--settle-s", type=float, default=0.0,
                   help="E3/E4: seconds between levels, for the warm pool to refill")
    # E15 (aenvbench/replay.py): open-loop replay of a W-Trace.
    p.add_argument("--replay-mode", choices=["sync", "async"], help="E15: default from the trace's meta")
    p.add_argument("--trainers", type=int, default=1, help="E15: independent trainers (node concurrency)")
    p.add_argument("--groups-per-step", type=int, default=8, help="E15: groups in a logical training step")
    p.add_argument("--park-tau", type=float, default=-1.0, help="E15: pause after this many idle seconds; -1 never")
    p.add_argument("--think-scale", type=float, default=1.0, help="E15: think time multiplier")
    p.add_argument("--max-steps", type=int, help="E15: actions per episode at most")
    p.add_argument("--time-limit-s", type=float, help="E15: replay wall time at most")
    p.add_argument("--start", choices=["snapshot", "cold"], default="snapshot",
                   help="E15: episodes launch from the task's S0 snapshot, or are created and set up")
    p.add_argument("--oracle-every", type=int, default=8, help="E15: 1 in M episodes checked; 0 none")
    p.add_argument("--net-steps", choices=["run", "skip"], default="run",
                   help="E15: actions marked net (pip install, git fetch...) run, or sleep their time")
    p.add_argument("--sample-period", type=float, default=10.0)
    return p.parse_args(argv)


def value(text):
    for cast in (int, float):
        try:
            return cast(text)
        except ValueError:
            pass
    return {"true": True, "false": False}.get(text, text)


def main(argv=None):
    args = parse(argv or sys.argv[1:])
    signal.signal(signal.SIGTERM, lambda *_: (_ for _ in ()).throw(KeyboardInterrupt()))
    profile = profiles.get(args.profile)
    overrides = dict(kv.split("=", 1) for kv in args.set)
    overrides = {k: value(v) for k, v in overrides.items()}
    out = args.out
    out.mkdir(parents=True, exist_ok=True)
    rec = Recorder(out, args.exp, profile, args.round, WORKLOADS.get(args.exp), args.cache)
    rec.write_env(seed=args.seed, extra={"exp": args.exp, "args": vars(args) | {"out": str(out)},
                                         "overrides": overrides, "note": profile.note})
    bins = guest.build(out.parent / ".guest-bin")
    log_filter = None
    if profile.backend == "firecracker":
        log_filter = ("agentenv=info,agentenv::sandbox::firecracker::sandbox=debug,"
                      "agentenv::sandbox::envd=info,envd=info,uvm_ublk=info")
    status = 0
    started = time.monotonic()
    server = Server(profile, out, overrides, log_filter)
    sampler = None
    try:
        with server:
            heavy_every = [0]

            def sample():
                heavy_every[0] += 1
                heavy = args.exp == "E14" or heavy_every[0] % 12 == 0
                return probe.node_sample(server, heavy=heavy)

            sampler = Sampler(rec, sample, args.sample_period)
            sampler.start()
            ctx = experiments.Context(server, rec, bins, args)
            if args.exp == "E9":
                experiments.e9_host(rec, bins)
            ALL[args.exp](ctx)
    except KeyboardInterrupt:
        status = 130
        rec.check("run completed", False, error="interrupted")
    except Exception as err:
        status = 1
        rec.check("run completed", False, error=f"{type(err).__name__}: {err}"[:1000])
        import traceback
        traceback.print_exc()
    finally:
        if sampler:
            sampler.stop()
        rec.resource(probe.node_sample(None, heavy=True) | {"final": True})
        rec.sample("round_wall_s", time.monotonic() - started, ok=status == 0)
        rec.close()
    failed = rec.failed_checks
    print(f"{args.exp} {args.profile} round {args.round}: "
          f"{'ok' if status == 0 and not failed else 'FAILED'} ({failed} failed checks) -> {out}",
          flush=True)
    return status or (2 if failed else 0)


if __name__ == "__main__":
    raise SystemExit(main())
