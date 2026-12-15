"""Multi-process and real-agent workload definitions for OCI vs Firecracker benchmarks."""
from dataclasses import dataclass
import json
import shlex
from typing import Callable


INSPECT_TREE_PY = r"""
import collections, json, os
from pathlib import Path

self_pid = os.getpid()
ppid = os.getppid()
skip = {self_pid, ppid}
# Also walk one ancestor up (the `sh -c` wrapper spawned by envd) if it is a shell.
try:
    for line in Path(f"/proc/{ppid}/status").read_text().splitlines():
        if line.startswith("PPid:"):
            gppid = int(line.split()[1])
            try:
                gcomm = Path(f"/proc/{gppid}/comm").read_text().strip()
                if gcomm in ("sh", "bash", "dash"):
                    skip.add(gppid)
            except OSError:
                pass
            break
except OSError:
    pass

procs = 0
threads = 0
vmas = 0
fds = 0
rss_kb = 0
comms = collections.Counter()

for entry in Path("/proc").iterdir():
    if not entry.name.isdigit():
        continue
    pid = int(entry.name)
    if pid in skip:
        continue
    try:
        status = (entry / "status").read_text()
    except OSError:
        continue
    # Skip kernel threads (Firecracker guest kernel threads have no VmSize).
    if "VmSize:" not in status:
        continue
    t_count = 1
    p_rss = 0
    comm = "?"
    for line in status.splitlines():
        if line.startswith("Name:"):
            comm = line.split("\t", 1)[1].strip()
        elif line.startswith("Threads:"):
            t_count = int(line.split()[1])
        elif line.startswith("VmRSS:"):
            p_rss = int(line.split()[1])
    try:
        p_vmas = sum(1 for _ in (entry / "maps").open())
    except OSError:
        p_vmas = 0
    try:
        p_fds = len(os.listdir(entry / "fd"))
    except OSError:
        p_fds = 0
    procs += 1
    threads += t_count
    vmas += p_vmas
    fds += p_fds
    rss_kb += p_rss
    comms[comm] += 1

print(json.dumps({
    "proc_count": procs,
    "thread_count": threads,
    "vma_count": vmas,
    "fd_count": fds,
    "guest_rss_mib": round(rss_kb / 1024.0, 2),
    "top_comms": dict(comms.most_common(8)),
}))
"""


@dataclass(frozen=True)
class WorkloadSpec:
    name: str
    category: str
    description: str
    image_key: str
    cpu_count: int
    memory_mb: int
    volume_mb: int
    start_cmd: Callable[[], str]
    probe_cmd: Callable[[bool], str]
    start_timeout_s: int = 180
    probe_timeout_s: int = 180
    shared_pages_discard: str | None = None


def inspect_tree_cmd() -> str:
    return f"python3 -c {shlex.quote(INSPECT_TREE_PY)}"


def parse_probe_output(raw: str) -> dict:
    for line in reversed(raw.splitlines()):
        line = line.strip()
        if line.startswith("{") and line.endswith("}"):
            data = json.loads(line)
            for key in ("nonce", "generation", "digest"):
                if key not in data:
                    raise ValueError(f"missing {key!r} in probe output: {data}")
            return data
    raise ValueError(f"no JSON probe line in output: {raw!r}")


def state_key(state: dict) -> tuple:
    return (str(state["nonce"]), int(state["generation"]), str(state["digest"]))


def build_registry(tree_mib: int = 512, chromium_extra_flags: str = "") -> dict[str, WorkloadSpec]:
    from .chromium import chromium_workload
    from .coding import coding_workload
    from .jupyter import jupyter_workload
    from .tree import tree_workloads

    specs: list[WorkloadSpec] = []
    specs.extend(tree_workloads(total_mib=tree_mib))
    specs.append(coding_workload())
    specs.append(jupyter_workload())
    specs.append(chromium_workload(extra_flags=chromium_extra_flags))
    return {spec.name: spec for spec in specs}
