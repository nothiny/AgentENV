"""Record acknowledged page counts alongside the stock bounded E7 density experiment."""
import json
import re
import sys

sys.path.insert(0, "/src/scripts/benchmark")
import bench
from aenvbench.guest import Workset

original_ctl = Workset.ctl


def observed_ctl(self, sid, *command, **kwargs):
    response = original_ctl(self, sid, *command, **kwargs)
    if command and command[0] in ("write", "touch"):
        match = re.fullmatch(r"(touched|wrote) (\d+)", response["answer"])
        with (self.server.dir / "density-pages.jsonl").open("a") as f:
            print(json.dumps({"sandbox":sid,"command":command[0],"ok":response["ok"],
                              "answer":response["answer"][:120],"pages":int(match[2]) if match else None}),file=f)
    return response


Workset.ctl = observed_ctl
raise SystemExit(bench.main())
