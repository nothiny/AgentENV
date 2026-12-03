"""Exercise failure accounting in the shipped E4 workload without a live server."""
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
import json
import sys

sys.path.insert(0, "/src/scripts/benchmark")
from aenvbench import experiments


class ResultRecorder:
    def sample(self, metric, value, **fields):
        print(json.dumps({"metric": metric, "value": value, **fields}))

    def check(self, check, ok, **fields):
        print(json.dumps({"check": check, "ok": ok, **fields}))
        return ok


class EmptyFork:
    def launch(self, template):
        return {"body": {"sandboxID": "parent"}}

    def fork(self, sandbox, count, check=False):
        return {"kids": [], "status": 503, "ms": 9}

    def delete(self, sandbox_id):
        raise AssertionError("no child in the injected response")

    def log_offset(self):
        return 0


ctx = SimpleNamespace(args=SimpleNamespace(mib=1, levels="1"), rec=ResultRecorder(),
                      server=EmptyFork(), ws=SimpleNamespace(verify=lambda sandbox: (True, {})))
with patch.object(experiments, "source_with_workset", return_value=("source", "template")), \
     patch.object(experiments, "capture_fields", return_value={}), \
     patch.object(experiments, "memory_samples", return_value={}):
    experiments.e4(ctx)
