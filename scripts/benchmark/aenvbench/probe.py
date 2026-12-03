"""Memory and node probes (spec 4.3 and 4.6).

Sandbox processes:
  container   the processes in /sys/fs/cgroup/aenv-container/aenv-<id>
  firecracker the firecracker process whose --api-sock lies in the work
              directory the server logged for the sandbox
"""

import os
import re
import shutil
import subprocess
import time
from pathlib import Path

from .server import event_fields

CGROUP = Path("/sys/fs/cgroup")
CT_CGROUP = CGROUP / "aenv-container"
IMAGE_MAPPING = re.compile(r"/pages-\d+\.img( \(deleted\))?$")


def read_kv(path, scale=1):
    out = {}
    try:
        for line in Path(path).read_text().splitlines():
            parts = line.replace(":", " ").split()
            if len(parts) >= 2:
                try:
                    out[parts[0]] = int(parts[1]) * scale
                except ValueError:
                    pass
    except OSError:
        pass
    return out


def read_int(path):
    try:
        return int(Path(path).read_text().split()[0])
    except (OSError, ValueError, IndexError):
        return None


# -- which processes belong to a sandbox ------------------------------------------

def container_pids(sandbox_id):
    pids = []
    root = CT_CGROUP / f"aenv-{sandbox_id}"
    for procs in root.rglob("cgroup.procs") if root.exists() else []:
        try:
            pids += [int(p) for p in procs.read_text().split()]
        except OSError:
            pass
    return sorted(set(pids))


def firecracker_work_dirs(server):
    """sandbox id -> work directory, from the server log (debug events)."""
    events, _ = server.log_events()
    dirs = {}
    for event in events:
        fields = event_fields(event)
        sandbox_id = fields.get("sandbox_id")
        work_dir = fields.get("work_dir") or fields.get("pool_work_dir")
        if sandbox_id and work_dir:
            dirs[str(sandbox_id)] = str(work_dir)
    return dirs


def firecracker_pids(server, sandbox_ids):
    dirs = firecracker_work_dirs(server)
    by_dir = {}
    for proc in Path("/proc").iterdir():
        if not proc.name.isdigit():
            continue
        try:
            argv = (proc / "cmdline").read_bytes().split(b"\0")
            if Path(argv[0].decode(errors="replace")).name != "firecracker":
                continue
            sock = argv[argv.index(b"--api-sock") + 1].decode() if b"--api-sock" in argv else ""
            cwd = str((proc / "cwd").readlink())
            for d in {str(Path(sock).parent), cwd}:
                by_dir[d] = int(proc.name)
        except (OSError, ValueError, IndexError):
            continue
    return {sid: [by_dir[dirs[sid]]] if dirs.get(sid) in by_dir else [] for sid in sandbox_ids}


def sandbox_pids(server, sandbox_ids):
    if server.profile.backend == "container":
        return {sid: container_pids(sid) for sid in sandbox_ids}
    return firecracker_pids(server, sandbox_ids)


# -- memory of processes -------------------------------------------------------------

def rollup(pid):
    r = read_kv(f"/proc/{pid}/smaps_rollup")
    return {"pss_kb": r.get("Pss", 0), "rss_kb": r.get("Rss", 0),
            "private_kb": r.get("Private_Clean", 0) + r.get("Private_Dirty", 0),
            "anon_kb": r.get("Anonymous", 0), "swap_kb": r.get("Swap", 0)}


def image_mapped_kb(pid):
    """Rss of the process's mappings of dump page images (shared pages)."""
    total, mapped = 0, False
    try:
        with open(f"/proc/{pid}/smaps") as smaps:
            for line in smaps:
                if line[0] in "0123456789abcdef" and "-" in line.split(" ", 1)[0]:
                    mapped = bool(IMAGE_MAPPING.search(line.rstrip("\n")))
                elif mapped and line.startswith("Rss:"):
                    total += int(line.split()[1])
    except OSError:
        pass
    return total


def sandbox_memory(server, sandbox_ids, shared=False):
    """Per sandbox: Pss, Rss, private, anon (KiB; summed over its processes)."""
    out = {}
    for sid, pids in sandbox_pids(server, sandbox_ids).items():
        row = {"pids": len(pids), "pss_kb": 0, "rss_kb": 0, "private_kb": 0, "anon_kb": 0,
               "swap_kb": 0}
        for pid in pids:
            for key, value in rollup(pid).items():
                row[key] += value
            if shared:
                row["image_mapped_kb"] = row.get("image_mapped_kb", 0) + image_mapped_kb(pid)
        if server.profile.backend == "container":
            cg = CT_CGROUP / f"aenv-{sid}"
            row["memcg_current"] = read_int(cg / "memory.current")
            stat = read_kv(cg / "memory.stat")
            row["memcg_anon"], row["memcg_file"] = stat.get("anon"), stat.get("file")
        out[sid] = row
    return out


# -- the node ----------------------------------------------------------------------

def psi(kind):
    try:
        some = Path(f"/proc/pressure/{kind}").read_text().splitlines()[0]
        return float(dict(f.split("=") for f in some.split()[1:])["avg10"])
    except (OSError, KeyError, ValueError, IndexError):
        return None


def process_stats(name_match):
    rows = []
    for proc in Path("/proc").iterdir():
        if not proc.name.isdigit():
            continue
        try:
            argv0 = (proc / "cmdline").read_bytes().split(b"\0")[0].decode(errors="replace")
            if not name_match(argv0):
                continue
            status = read_kv(proc / "status")
            stat = (proc / "stat").read_text().rsplit(")", 1)[1].split()
            rows.append({"pid": int(proc.name), "rss_kb": status.get("VmRSS"),
                         "fds": len(os.listdir(proc / "fd")),
                         "cpu_ticks": int(stat[11]) + int(stat[12])})
        except (OSError, ValueError, IndexError):
            continue
    return rows


def du_bytes(path):
    """Actual bytes under path (hard links once), or None."""
    if not Path(path).exists():
        return None
    try:
        out = subprocess.run(["du", "-sb", "--", str(path)], capture_output=True,
                             text=True, timeout=300).stdout.split()
        return int(out[0]) if out else None
    except (OSError, subprocess.SubprocessError, ValueError):
        return None


def node_sample(server=None, heavy=False):
    """Memory, pressure, server/ublk processes and, if heavy, disk usage."""
    home = Path(os.environ.get("AENV_HOME_PATH", "/state/home"))
    mem = read_kv("/proc/meminfo")
    stat = read_kv(CGROUP / "memory.stat")
    row = {
        "ts_ns": time.time_ns(),
        "mem_available_kb": mem.get("MemAvailable"), "cached_kb": mem.get("Cached"),
        "cgroup_current": read_int(CGROUP / "memory.current"),
        "cgroup_anon": stat.get("anon"), "cgroup_file": stat.get("file"),
        "psi_cpu": psi("cpu"), "psi_memory": psi("memory"), "psi_io": psi("io"),
        "server": process_stats(lambda a: a.endswith("/server")),
        "ublk": process_stats(lambda a: a.endswith("uvm-ublk-daemon")),
        "sandbox_mounts": sum(1 for l in open("/proc/self/mountinfo") if "/container/sandboxes/" in l),
        "server_tracked": len(server.ids) if server else None,
    }
    cache = home / "container/dump-cache"
    if cache.exists():
        names = os.listdir(cache)
        row["dump_cache_entries"] = sum(1 for n in names if not n.startswith("."))
        row["dump_cache_linked"] = sum(1 for n in names if n.startswith("linked-"))
    if heavy:
        row["dump_cache_bytes"] = du_bytes(cache)
        row["store_bytes"] = du_bytes(home / "snapshot-store")
        row["artifacts_bytes"] = du_bytes(home / "persisted-sandboxes")
        usage = shutil.disk_usage("/state")
        row["state_free_bytes"] = usage.free
    if heavy and os.environ.get("BENCH_8H_SOAK"):
        runtime = Path(os.environ["AENV_RUNTIME_PATH"])
        netns = runtime / "netns"
        row["netns"] = len(list(netns.iterdir())) if netns.is_dir() else 0
        result = subprocess.run(["runc", "--root", runtime / "container/runtime", "list", "-q"],
                                capture_output=True, text=True, timeout=5)
        row["runc_containers"] = sum(line.startswith("aenv-") for line in result.stdout.splitlines())
        row["ublk_devices"] = sorted(path.name for path in Path("/dev").glob("ublkb*"))
    return row
