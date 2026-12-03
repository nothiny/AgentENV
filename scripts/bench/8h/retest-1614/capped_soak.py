"""Apply the requested target to E14's live list, preserving the upstream operations."""
from hashlib import sha256
import inspect
import json
from pathlib import Path
import sys
import textwrap


def bind(bench):
    module=bench.experiments
    original=textwrap.dedent(inspect.getsource(module.e14))
    start=original.index("        op = rng.choices(")
    end=original.index("        try:",start)
    selection='''        if not live:
            op = "launch"
        else:
            room = target - len(live)
            op = rng.choices(["launch", "exec", "write", "fork", "pause", "snapshot", "delete"],
                             [25 if room >= 1 else 0, 25, 15, 8 if room >= 2 else 0,
                              8, 4 if room >= 1 else 0, 15])[0]
'''
    source=original[:start]+selection+original[end:]
    namespace=dict(module.__dict__)
    exec(compile(source,"<capped E14>","exec"),namespace)
    bench.ALL["E14"]=namespace["e14"]
    d=Path(sys.argv[sys.argv.index("--out")+1])
    (d/"e14-selection.json").write_text(json.dumps({"original_function_sha256":sha256(original.encode()).hexdigest(),
            "adapted_function_sha256":sha256(source.encode()).hexdigest(),"changed":"op selection only",
            "live_target":int(sys.argv[sys.argv.index("--concurrency")+1])},indent=2))
