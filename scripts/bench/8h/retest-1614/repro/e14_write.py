"""Exercise the original E14 write accounting with a failed write and valid old contents."""
import json
import sys
from types import SimpleNamespace
from unittest.mock import Mock, patch

sys.path.insert(0, "/src/scripts/benchmark")
from aenvbench import experiments


def record(metric, value, **fields):
    print(json.dumps({"metric":metric,"value":value,**fields}))


class Workset:
    def ctl(self, sid, command, *args):
        assert command == "write"
        record("write_response",False,sandbox=sid)
        return {"ok":False,"answer":"","stderr":"injected guest command failure"}

    def verify(self, sid):
        record("verify_previous_contents",True,sandbox=sid)
        return True, {"ok":True,"answer":"ok 256"}


server=SimpleNamespace(launch=lambda template:{"body":{"sandboxID":"one"}},
                       delete=lambda sid:{"status":204})
ctx=SimpleNamespace(args=SimpleNamespace(mib=1,seed=1,duration_s=1,concurrency=16),
                    server=server,ws=Workset(),rec=SimpleNamespace(sample=record))
randomizer=SimpleNamespace(choices=Mock(side_effect=(["launch"],["write"])),
                           choice=lambda values:values[0],randrange=lambda limit:1)
clock=SimpleNamespace(monotonic=Mock(side_effect=(0,.1,.2,2)))
with patch.object(experiments,"source_with_workset",return_value=("source","snapshot")), \
     patch.object(experiments,"time",clock), patch("random.Random",return_value=randomizer):
    experiments.e14(ctx)
