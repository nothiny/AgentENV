"""Count captured diagnostic signatures for each failed individual execution."""
from pathlib import Path
import csv
import json
import sys
b=Path(sys.argv[1])
groups=json.loads((b/"H/suites.json").read_text())
with (b/"H/failure-causes.tsv").open("w") as f:
    w=csv.writer(f,delimiter="\t")
    w.writerow(("mode","suite","trial","exit","first_failing_check","timens","raw_fd","where","issue"))
    for r in groups:
        if not r["rc"]:continue
        info=(b/r["excerpt"]).read_text(errors="replace")
        matches=[]
        source=None
        for line in info.splitlines():
            if line.startswith("B/"):
                source=line
            if "Unable to set a monotonic clock offset" in line and source and source not in matches:
                matches.append(source)
        w.writerow((r["mode"],r["suite"],r["trial"],r["rc"],r["fail"][0] if r["fail"] else "",
                    int(bool(matches)),int("Failed getting raw image fd" in info),",".join(matches),
                    "P3-001" if r["suite"]=="c2" and any("outbound HTTP" in s for s in r["fail"]) else ""))
