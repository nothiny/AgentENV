"""Measure ordinary E3 instances while all 32 verified siblings remain alive."""
from collections import Counter
import json
from pathlib import Path
import re
import sys
import time

sys.path.insert(0, "/src/scripts/benchmark")
import bench
from aenvbench import probe

original_memory = probe.sandbox_memory
fields = {"Rss","Pss","Private_Clean","Private_Dirty","Shared_Clean","Shared_Dirty",
          "Anonymous","AnonHugePages","FilePmdMapped","Swap"}
header = re.compile(r"^[0-9a-fA-F]+-[0-9a-fA-F]+\s")


def mapped_pages(pid):
    image = Counter()
    all_maps = Counter()
    files = set()
    matched = False
    with (Path("/proc") / str(pid) / "smaps").open() as f:
        for line in f:
            if header.match(line):
                parts = line.rstrip().split(None,5)
                matched = len(parts)==6 and bool(probe.IMAGE_MAPPING.search(parts[5]))
                if matched:
                    files.add((parts[3],parts[4]))
            else:
                key,_,rest = line.partition(":")
                if key in fields:
                    value = int(rest.split()[0])
                    all_maps[key] += value
                    if matched:image[key] += value
    return all_maps,image,files


def observed_memory(server, ids, shared=False):
    original = original_memory(server, ids, shared)
    if len(ids)!=32:return original
    start = time.monotonic()
    for sample in ("first","after_2s"):
        if sample=="after_2s":time.sleep(2)
        with (server.dir / "mapping-composition.jsonl").open("a") as output:
            for sid in ids:
                pids = probe.container_pids(sid)
                total=Counter()
                image=Counter()
                files=set()
                failed=[]
                for pid in pids:
                    try:
                        whole,mapped,inodes = mapped_pages(pid)
                    except OSError as err:
                        failed.append([pid,err.errno])
                        continue
                    total.update(whole)
                    image.update(mapped)
                    files.update(inodes)
                row={"epoch_ns":time.time_ns(),"seconds_from_first_scan":time.monotonic()-start,
                     "sample":sample,"sandbox":sid,"pids":pids,"unreadable":failed,
                     "total_kib":dict(total),"image_kib":dict(image),"image_inodes":sorted(files)}
                print(json.dumps(row),file=output)
    return original


if __name__ == "__main__":
    probe.sandbox_memory = observed_memory
    raise SystemExit(bench.main())
