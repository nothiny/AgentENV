"""Compare the actual node-sampler byte metric with allocated blocks on one sparse fixture."""
import json
from pathlib import Path
import sys

sys.path.insert(0, "/src/scripts/benchmark")
from aenvbench import probe

folder = Path(sys.argv[1])
folder.mkdir(exist_ok=False)
p = folder / "placeholder.img"
with p.open("xb") as data:
    data.truncate(64 * 1024 ** 2)
print(json.dumps({"file_size": p.stat().st_size, "file_allocated": p.stat().st_blocks * 512,
                  "directory_allocated": folder.stat().st_blocks * 512,
                  "probe_du_bytes": probe.du_bytes(folder)}))
