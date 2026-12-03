"""One E14 step with no live sandboxes and a scheduled delete."""
import json
from types import SimpleNamespace
from unittest.mock import Mock, patch
import sys
sys.path.insert(0, "/src/scripts/benchmark")
from aenvbench import experiments


class TestServer:
    def launch(self, template):
        print(json.dumps({"actual": "launch"}))
        return {"body": {"sandboxID": "one"}}

    def delete(self, sid):
        print(json.dumps({"cleanup": "delete", "sandbox": sid}))
        return {"status": 204}


def emit(name, value, **labels):
    print(json.dumps({"metric": name, "value": value, **labels}))


ctx = SimpleNamespace(args=SimpleNamespace(mib=1, seed=1, duration_s=1, concurrency=16),
                      server=TestServer(), rec=SimpleNamespace(sample=emit),
                      ws=SimpleNamespace(verify=lambda sid: (True, {})))
rng = SimpleNamespace(choices=lambda *args: ["delete"])
clock = SimpleNamespace(monotonic=Mock(side_effect=(0.0, 0.1, 2.0)))
with patch.object(experiments, "source_with_workset", return_value=("source", "template")), \
     patch.object(experiments, "time", clock), patch("random.Random", return_value=rng):
    experiments.e14(ctx)
