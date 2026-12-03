#!/usr/bin/env python3
"""The table of a hotset.sh run, with the hot set's recall and precision.

  hotset_report.py OUT      (also writes OUT/report.json, for plots/fig_hotset.py)

For each mode, S3's hot set (what L had read on node a) is compared with
S3b's (what K read on node b after the launch), page by page within the
dump levels both name:

  recall     of the pages K read, the share S3's hot set had named
  precision  of the pages S3's hot set named, the share K read

both per page and per 1 MiB chunk (what the lazy store fetches; it also
hides the kernel's fault-around, which maps up to 16 cached neighbours of a
faulting page, so they count as read), and the inflation: S3's hot set over
the working set the workload reports reading in a step (hot.py's page count).

Snapshot manifests are found in the mode's repository: JSON files whose
container section has a hot set, matched to S3 and S3b by snapshot id in
the path or the text, else by age (S3b is the newest).
"""

import json
import os
import sys
from pathlib import Path


def manifests(repo):
    found = []
    for root, _dirs, files in os.walk(repo):
        for name in files:
            path = Path(root) / name
            try:
                if path.stat().st_size > 8 << 20:
                    continue
                text = path.read_text()
                doc = json.loads(text)
            except (OSError, UnicodeDecodeError, ValueError):
                continue
            hot = (doc.get("container") or {}).get("hot") if isinstance(doc, dict) else None
            if hot:
                found.append((path.stat().st_mtime, str(path), text, hot))
    return sorted(found)


def pick(found, snapshot_id):
    for _mtime, path, text, hot in found:
        if snapshot_id and (snapshot_id in path or snapshot_id in text):
            return hot
    return None


def pages(hot):
    out = set()
    for runs in hot:
        for start, count in runs["runs"]:
            for page in range(start, start + count):
                out.add((runs["digest"], runs["file"], page))
    return out


CHUNK_PAGES = (1 << 20) // 4096


def chunks(pages_):
    return {(d, f, p // CHUNK_PAGES) for d, f, p in pages_}


def share(both, of):
    return both / of if of else None


def pct(v):
    return f"{v:.0%}" if v is not None else "-"


def mib(n):
    return f"{n / 2**20:.0f}"


def main():
    out = Path(sys.argv[1])
    rows = [json.loads(l) for l in (out / "results.jsonl").read_text().splitlines() if l.strip()]
    print("| mode | S3 hot set | inflation | ready | fetched by ready | step 1 (in box / wall) | step 2 | "
          "demand | prefetch | recall (page / chunk) | precision (page / chunk) |")
    print("|---|---|---|---|---|---|---|---|---|---|---|")
    report = []
    for r in rows:
        recall = precision = "-"
        rec_v = prec_v = rec_c = prec_c = None
        found = manifests(r["repository"]) if os.path.isdir(r["repository"]) else []
        a, b = pick(found, r["s3"]), pick(found, r["s3b"])
        if (a is None or b is None) and len(found) >= 2:
            a, b = found[-2][3], found[-1][3]  # by age: S3, then S3b
        if a and b:
            pa, pb = pages(a), pages(b)
            levels = {(d, f) for d, f, _ in pb}
            pa = {p for p in pa if (p[0], p[1]) in levels}
            both = len(pa & pb)
            rec_v, prec_v = share(both, len(pb)), share(both, len(pa))
            ca, cb = chunks(pa), chunks(pb)
            rec_c, prec_c = share(len(ca & cb), len(cb)), share(len(ca & cb), len(ca))
        recall, precision = f"{pct(rec_v)} / {pct(rec_c)}", f"{pct(prec_v)} / {pct(prec_c)}"
        first = r["first_step"].split()
        # hot.py: "ok|bad ELAPSED_MS PAGES" -- the pages its step read.
        ws = int(first[2]) if len(first) > 2 and first[2].isdigit() else 0
        inflation = r["s3_hot_pages"] / ws if ws else None
        report.append({**r, "recall": rec_v, "precision": prec_v, "recall_chunk": rec_c,
                       "precision_chunk": prec_c, "working_set_pages": ws, "inflation": inflation})
        second = r["second_step"].split()
        infl = f"{inflation:.1f}x" if inflation else "-"
        print(f"| {r['mode']} | {r['s3_hot_pages'] * 4096 / 2**20:.0f} MiB | {infl} | {r['ready_ms']} ms | "
              f"{mib(r['ready_bytes'])} MiB | {first[1] if len(first) > 1 else '?'} / "
              f"{r['first_step_wall_ms']} ms | {second[1] if len(second) > 1 else '?'} ms | "
              f"{mib(r['demand_bytes'])} MiB | {mib(r['prefetch_bytes'])} MiB | {recall} | {precision} |")
    (out / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print("\nstep times: ms the workload took to read its working set (one eighth of the pages "
          "plus 2%), and the wall time of the exec around it; demand/prefetch: bytes the lazy "
          "store fetched for reads that waited, and in the background.")


if __name__ == "__main__":
    main()
