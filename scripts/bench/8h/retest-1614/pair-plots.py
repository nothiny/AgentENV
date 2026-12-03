"""Use the checked-in two-version E5 statistics and plots on each matched pair."""
import os
from pathlib import Path
import subprocess
import sys

data, scripts = map(Path, sys.argv[1:])
for name, previous in [("server", "E5-before"), ("criu","E5-old-criu")]:
    view = data / "H" / "evo-pairs" / name
    for key, tag in (("new","E5-current"),("old",previous)):
        source = data / "E" / tag
        directory = view / key
        directory.mkdir(parents=True,exist_ok=True)
        link = directory / "E5"
        if not link.is_symlink():
            link.symlink_to(os.path.relpath(source,directory),target_is_directory=True)
    if not all((view / key / "E5/CT-share-u/r1/samples.jsonl").is_file() for key in ("new","old")):
        continue
    with (view / "stats.txt").open("w") as f:
        stats=subprocess.run([sys.executable,"-B",str(scripts/"stats-evo.py"),str(view)],stdout=f,stderr=subprocess.STDOUT)
    with (view / "plot.log").open("w") as f:
        plot=subprocess.run([sys.executable,"-B",str(scripts/"plot-evo.py"),str(view)],stdout=f,stderr=subprocess.STDOUT)
    (view/"status.txt").write_text(f"stats={stats.returncode}\nplot={plot.returncode}\n")
