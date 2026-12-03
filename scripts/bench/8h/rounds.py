"""Extract functional test verdicts and operational data."""
from collections import Counter, defaultdict
import csv
from datetime import datetime, timedelta, timezone
from pathlib import Path
import sys

from data import jsonl, stats

tz = timezone(timedelta(hours=8))
base = Path(sys.argv[1])
grouped = defaultdict(list)
with (base / "B/status.tsv").open() as f:
    for mode, suite, trial, status in csv.reader(f, delimiter="\t"):
        entries = (base / f"B/{mode}/{suite}/r{trial}/suite.log").read_text(errors="replace").splitlines()
        grouped[mode, suite].append((status, sum(e.startswith("PASS ") for e in entries),
                                     sum(e.startswith("FAIL ") for e in entries)))
print("| 配置 | 套件 | 各轮退出码 | 各轮 PASS / FAIL 行数 |")
print("| --- | --- | --- | --- |")
for (mode, suite), rows in grouped.items():
    status = " / ".join(row[0] for row in rows)
    checks = "、".join(f"{good}/{bad}" for _, good, bad in rows)
    print(f"| {mode} | {suite} | {status} | {checks} |")

for phase in ("C", "D", "F"):
    print(f"\n### {phase}\n")
    for f in sorted((base / phase).glob("*/*/r*/checks.jsonl")):
        root = f.parent
        data = jsonl(root / "samples.jsonl")
        checks = jsonl(f)
        status = root / "exit-status"
        print(f"- `{root.relative_to(base)}` 退出 "
              f"{status.read_text().strip() if status.is_file() else '未退出'}，"
              f"checks {sum(c['ok'] for c in checks)}/{len(checks)}，samples {len(data)}")
        problems = Counter(c["check"] for c in checks if not c["ok"])
        if problems:
            print("  - " + "；".join(f"{key} × {n}" for key, n in problems.items()))
        if phase != "D":
            continue
        operations = [s for s in data if s["metric"] == "soak_op_ok"]
        totals = Counter(r["op"] for r in operations)
        failures = Counter(r["op"] for r in operations if not r["value"])
        if operations:
            count = sum(failures.values())
            print(f"  - {count}/{len(operations)} ({count/len(operations):.3%})，"
                  + "；".join(f"{op} {failures[op]}/{n}" for op, n in sorted(totals.items())))
        print("\n| UTC+8 | server RSS KiB / fd | ublk RSS KiB / fd | mounts | runc | netns | ublk 数 | cache 总数 / linked / bytes | state 可用 bytes |")
        print("| --- | --- | --- | ---: | ---: | ---: | ---: | --- | ---: |")
        for r in jsonl(root / "resources.jsonl"):
            if "ts_ns" not in r:
                continue
            def proc(key):
                return " + ".join(f"{p['rss_kb']} / {p['fds']}" for p in r.get(key, [])) or "—"
            stamp = datetime.fromtimestamp(r["ts_ns"]/1e9, tz).strftime("%m-%d %H:%M:%S")
            cache = " / ".join(str(r.get(k, "—")) for k in ("dump_cache_entries", "dump_cache_linked", "dump_cache_bytes"))
            devices = len(r["ublk_devices"]) if "ublk_devices" in r else "—"
            print(f"| {stamp} | {proc('server')} | {proc('ublk')} | {r.get('sandbox_mounts', '—')} "
                  f"| {r.get('runc_containers', '—')} | {r.get('netns', '—')} | {devices} | {cache} | {r.get('state_free_bytes', '—')} |")
        print()

print("\n### N=32 恢复阶段\n")
print("| 指标（ms） | restore_concurrency=8 | restore_concurrency=32 |")
print("| --- | ---: | ---: |")
ready = []
for limit in (8, 32):
    root = base / f"E/E3-concurrency{limit}/CT-share-u/r1"
    ids = {r.get("sandbox") for r in jsonl(root / "checks.jsonl") if r["check"] == "launch verifies"}
    fields = [e.get("fields", {}) for e in jsonl(root / "server.log")]
    ready.append([f for f in fields if f.get("message") == "container ready"
                  and (f.get("container") or "")[5:] in ids])
for key in ("queued_ms", "storage_ms", "network_ms", "slot_ms", "netns_ms", "veth_ms",
            "dump_ms", "spawn_ms", "restore_ms", "envd_ms", "init_ms"):
    print(f"| {key} | " + " | ".join(stats([r[key] for r in rows if key in r and r[key] >= 0])
                                    for rows in ready) + " |")
