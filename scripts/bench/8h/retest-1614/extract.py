"""Index actual suite attempts and retain selected non-secret diagnostics."""
from collections import Counter
from pathlib import Path
import csv
import json
import os
import re
import sys

base = Path(sys.argv[1])
dest = base / "H"
ansi = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
private = re.compile(r'(?i)("?(?:envdAccessToken|trafficAccessToken|api[_-]key|authorization|bearer)"?\s*[:=]\s*"?)[^" ,}]+')
interesting = re.compile(r"cap_sys_time|CAP_SYS_TIME|raw image fd|operation not permitted|permission denied|"
                         r"unsupported|not supported|criu.*(error|fail)|user namespace|userns.*(error|not)|"
                         r"failed to merge|checkpoint.*fail|restore.*(fail|error)|failed to (start|create)|"
                         r"timed out|deadline exceeded|panic|no space|core dump|error \(criu/", re.I)


def clean(line):
    return private.sub(r"\1[redacted]", ansi.sub("", line)).rstrip()


def sample_lines(path):
    with path.open(errors="replace") as f:
        for line in f:
            line = clean(line)
            if interesting.search(line) or line.startswith("FAIL "):
                yield line[:1400]


def suite_index():
    rows = []
    for mode, suite, trial, status in csv.reader((base / "B/status.tsv").open(), delimiter="\t"):
        path = base / "B" / mode / suite / f"r{trial}"
        lines = [clean(t) for t in (path / "suite.log").read_text(errors="replace").splitlines()]
        result = {"path": str(path.relative_to(base)), "mode": mode, "suite": suite,
                  "trial": int(trial), "rc": int(status),
                  "pass": sum(l.startswith("PASS ") for l in lines),
                  "fail": [l for l in lines if l.startswith("FAIL ")],
                  "skip": [l for l in lines if l.startswith("SKIP ")],
                  "times": [l for l in lines if re.match(r"^20\d\d-\d\d-\d\dT", l)],
                  "loads": [l.strip() for l in lines if "load average:" in l],
                  "baselines": [l for l in lines if l.startswith("outside ")]}
        if int(status) or suite.startswith("multinode-chain-"):
            evidence = dest / (mode + "-" + suite + "-r" + trial + ".txt")
            patterns = ["suite.log", "*server.log", "criu-logs/*/*/restore.log", "criu-logs/*/*/dump.log",
                        "c6/*.log", "diagnostics/*/*/server.log"]
            files = sorted(set(p for pattern in patterns for p in path.glob(pattern)))
            with evidence.open("w") as output:
                for source in files:
                    if not os.access(source, os.R_OK):
                        continue
                    selected = []
                    dedup = set()
                    for line in sample_lines(source):
                        key = re.sub(r"\d+|[a-f0-9]{8,}", "#", line[line.find(" ")+1:])
                        if key in dedup:
                            continue
                        dedup.add(key)
                        selected.append(line)
                        if len(selected) >= 35:
                            break
                    if selected:
                        print(str(source.relative_to(base)), *selected, sep="\n", file=output)
            result["excerpt"] = str(evidence.relative_to(base))
        rows.append(result)
    (dest / "suites.json").write_text(json.dumps(rows, ensure_ascii=False, indent=1))


suite_index()
