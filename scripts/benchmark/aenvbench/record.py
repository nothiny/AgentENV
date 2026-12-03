"""Where a round's data goes (spec section 7).

<out>/manifest.json         the machine and the binaries when run.sh started,
                            with its arguments (manifest-<time>.json for each
                            start; manifest.json is the latest)
<round dir>/env.json        the same machine fields, and profile, server.toml,
                            seed
<round dir>/samples.jsonl   one sample per line
<round dir>/resources.jsonl periodic node samples (see probe.node_sample)
<round dir>/checks.jsonl    correctness checks
"""

import hashlib
import json
import os
import platform
import subprocess
import sys
import threading
import time
from pathlib import Path


def _run(*args):
    try:
        return subprocess.run(args, capture_output=True, text=True, timeout=30).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return ""


def sha256_file(path):
    try:
        digest = hashlib.sha256()
        with open(path, "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                digest.update(chunk)
        return digest.hexdigest()
    except OSError:
        return None


def _read(path):
    try:
        return Path(path).read_text().strip()
    except OSError:
        return None


def machine():
    """The machine, the code and the binaries a run measures."""
    cpu = ""
    try:
        cpu = next(l.split(":", 1)[1].strip() for l in open("/proc/cpuinfo")
                   if l.startswith("model name"))
    except (OSError, StopIteration):
        pass
    mem_kb = next((int(l.split()[1]) for l in open("/proc/meminfo") if l.startswith("MemTotal")), 0)
    patch = Path("/src/images/criu/patches/0001-restore-share-pages.patch")
    return {
        "commit": os.environ.get("BENCH_COMMIT") or _run("git", "-C", "/src", "rev-parse", "HEAD"),
        "dirty": False if os.environ.get("BENCH_COMMIT") else bool(_run("git", "-C", "/src", "status", "--porcelain", "--", "src", "images",
                           "config", "storage", "crates")),
        "criu_patch_sha256": sha256_file(patch),
        "criu_binary_sha256": sha256_file(os.environ.get("BENCH_CRIU", "/state/criu-shared/criu")),
        "kernel": platform.release(),
        "cpu": cpu,
        "cpus": os.cpu_count(),
        "mem_total_mib": mem_kb // 1024,
        "cgroup_memory_max": Path("/sys/fs/cgroup/memory.max").read_text().strip()
        if Path("/sys/fs/cgroup/memory.max").exists() else None,
        "state_fs": _run("findmnt", "-no", "FSTYPE", "-T", "/state"),
        "git_branch": _run("git", "-C", "/src", "rev-parse", "--abbrev-ref", "HEAD"),
        "server": os.environ.get("BENCH_SERVER", "/target/debug/server"),
        "server_sha256": sha256_file(os.environ.get("BENCH_SERVER", "/target/debug/server")),
        "cli_sha256": sha256_file(os.environ.get("BENCH_CLI", "/target/debug/aenv")),
        "unprivileged_userfaultfd": _read("/proc/sys/vm/unprivileged_userfaultfd"),
        "cpu_governor": _read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"),
        "bench_env": {k: v for k, v in sorted(os.environ.items())
                      if k.startswith(("BENCH_", "AENV_CONTAINER_", "HOT_"))},
        "uptime": _run("uptime"),
    }


def environment(profile, seed=None, extra=None):
    return {
        **machine(),
        "profile": profile.name,
        "backend": profile.backend,
        "runtime": profile.runtime,
        "seed": seed,
        "started_ns": time.time_ns(),
        **(extra or {}),
    }


def write_manifest(out, argv):
    """OUT/manifest-<time>.json, copied to OUT/manifest.json."""
    data = {**machine(), "argv": argv, "started": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            "started_ns": time.time_ns()}
    text = json.dumps(data, indent=2) + "\n"
    out = Path(out)
    (out / f"manifest-{time.strftime('%Y%m%d-%H%M%S')}.json").write_text(text)
    (out / "manifest.json").write_text(text)


class Recorder:
    def __init__(self, directory, exp, profile, round_no, workload=None, cache="hot"):
        self.dir = Path(directory)
        self.dir.mkdir(parents=True, exist_ok=True)
        self.exp, self.profile, self.round = exp, profile, round_no
        self.workload, self.cache = workload, cache
        self._lock = threading.Lock()
        self._samples = (self.dir / "samples.jsonl").open("a")
        self._checks = (self.dir / "checks.jsonl").open("a")
        self._resources = (self.dir / "resources.jsonl").open("a")
        self._count = 0
        self.failed_checks = 0

    def write_env(self, seed=None, extra=None):
        (self.dir / "env.json").write_text(
            json.dumps(environment(self.profile, seed, extra), indent=2) + "\n")

    def sample(self, metric, value, ok=True, warmup=False, n=None, **fields):
        with self._lock:
            self._count += 1
            row = {"exp": self.exp, "config": self.profile.name, "round": self.round,
                   "sample": self._count, "warmup": warmup, "metric": metric, "value": value,
                   "n": n, "workload": fields.pop("workload", self.workload),
                   "cache": fields.pop("cache", self.cache), "runtime": self.profile.runtime
                   if self.profile.backend == "container" else "firecracker",
                   "ok": ok, "ts_ns": time.time_ns(), **fields}
            self._samples.write(json.dumps(row, default=str) + "\n")
            self._samples.flush()

    def check(self, name, ok, **detail):
        with self._lock:
            if not ok:
                self.failed_checks += 1
            self._checks.write(json.dumps({"exp": self.exp, "config": self.profile.name,
                                           "round": self.round, "check": name, "ok": bool(ok),
                                           "ts_ns": time.time_ns(), **detail}, default=str) + "\n")
            self._checks.flush()
        if not ok:
            print(f"CHECK FAILED {self.exp}/{self.profile.name}: {name} {detail}", flush=True)
        return ok

    def resource(self, row):
        with self._lock:
            self._resources.write(json.dumps(row, default=str) + "\n")
            self._resources.flush()

    def close(self):
        for f in (self._samples, self._checks, self._resources):
            f.close()


class Sampler(threading.Thread):
    """Calls `fn()` every `period` seconds and records what it returns."""

    def __init__(self, recorder, fn, period=10.0):
        super().__init__(daemon=True)
        self.recorder, self.fn, self.period = recorder, fn, period
        self._stop = threading.Event()

    def run(self):
        while not self._stop.is_set():
            try:
                self.recorder.resource(self.fn())
            except Exception as err:  # sampling must never stop the run
                self.recorder.resource({"sampler_error": str(err), "ts_ns": time.time_ns()})
            self._stop.wait(self.period)

    def stop(self):
        self._stop.set()
        self.join(timeout=self.period + 5)


if __name__ == "__main__":
    # run.sh: record.py OUT ARGV...
    write_manifest(sys.argv[1], sys.argv[2:])
