"""Check completeness, correctness, and teardown for an E5 round."""
import argparse
import json
from collections import defaultdict
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("measured", type=int)
    parser.add_argument("--new", action="store_true")
    args = parser.parse_args()
    root = args.root
    iters = set(range(args.measured + 2))
    if (root / "exit-status").read_text().strip() != "0":
        raise SystemExit("round exit-status is nonzero")
    checks = [json.loads(line) for line in (root / "checks.jsonl").read_text().splitlines()]
    resumed = [c for c in checks if c["check"] == "resumed verifies"]
    if len(resumed) != len(iters) or {c.get("iteration") for c in resumed} != iters or not all(
            c["ok"] for c in checks):
        raise SystemExit("missing or failed resumed verifies checks")
    metrics = defaultdict(set)
    for line in (root / "samples.jsonl").read_text().splitlines():
        sample = json.loads(line)
        if "iteration" in sample and sample["ok"]:
            metrics[sample["metric"]].add(sample["iteration"])
    required = ["pause_ms", "pause_capture_ms", "pause_dump_mib", "resume_ms",
                "resume_ready_ms", "chain_depth", "store_mib", "share_mapped_pages"]
    if args.new:
        required += ["share_overlaid_pages", "share_read_pages"]
    missing = {metric: sorted(iters - metrics[metric]) for metric in required
               if metrics[metric] != iters}
    if (root / "ublk-before.txt").read_bytes() != (root / "ublk-after.txt").read_bytes():
        raise SystemExit("ublk enumeration changed")
    logs = sum((root / "criu-logs" / f"restore-{i}.log").is_file() for i in iters)
    print(f"{root}: {len(resumed)}/{len(iters)} resumes verified; {logs}/{len(iters)} restore logs")
    if missing or logs != len(iters):
        raise SystemExit(f"missing sample iterations: {missing}")


if __name__ == "__main__":
    main()
