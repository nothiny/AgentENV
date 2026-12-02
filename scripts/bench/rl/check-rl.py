"""Validate RL rounds before proceeding to the next experiment size."""
import argparse
from collections import Counter
from pathlib import Path

from importlib import import_module

jsonl = import_module("export-rl").jsonl


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("experiment", choices=["E11", "E12", "E13"])
    parser.add_argument("--groups", type=int, nargs="+", default=[4])
    parser.add_argument("--episodes", type=int, default=6)
    args = parser.parse_args()
    root = args.directory
    status = int((root / "exit-status").read_text())
    if status:
        raise SystemExit(status)
    if (root / "ublk-before.txt").read_bytes() != (root / "ublk-after.txt").read_bytes():
        raise SystemExit("ublk enumeration changed")
    checks = jsonl(root / "checks.jsonl")
    samples = jsonl(root / "samples.jsonl")
    if any(not row["ok"] for row in checks + samples):
        raise SystemExit("failed correctness check or sample")
    names = Counter(row["check"] for row in checks)
    metrics = Counter((row["metric"], row.get("G"), row.get("mode")) for row in samples
                      if row["value"] is not None)
    if args.experiment == "E11":
        if names["rollout matches the oracle"] != sum(args.groups):
            raise SystemExit("missing rollout checks")
        for g in args.groups:
            for metric in ("t_first_action_ms", "t_all_started_ms", "group_wall_s", "steps_per_s"):
                if metrics[metric, g, None] < 1:
                    raise SystemExit(f"missing {metric} for G={g}")
            for metric in ("pss_mib", "private_mib"):
                if metrics[metric, g, None] != g:
                    raise SystemExit(f"missing per-rollout {metric} for G={g}")
    elif args.experiment == "E13":
        for mode, episodes in (("launch", args.episodes), ("cold", max(3, args.episodes // 20))):
            for metric in ("reset_ms", "episode_s", "episodes_per_h"):
                if metrics[metric, None, mode] != (1 if metric == "episodes_per_h" else episodes):
                    raise SystemExit(f"missing {metric} samples for {mode}")
    else:
        for check in ("branch matches its linear replay", "snapshot launch keeps the state"):
            if not names[check]:
                raise SystemExit(f"missing {check}")
        for metric in ("tree_store_mib", "tree_fork_ms", "tree_snapshot_ms", "pss_mib", "private_mib"):
            if not metrics[metric, None, None]:
                raise SystemExit(f"missing {metric}")
        if metrics["tree_resume_ms", None, None] != names["resumed node keeps its state"]:
            raise SystemExit("missing post-resume state checks")
    print(f"{root}: {len(checks)}/{len(checks)} checks, {len(samples)} valid samples")


if __name__ == "__main__":
    main()
