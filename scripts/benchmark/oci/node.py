"""Run one isolated test server and sample its sandbox processes on Linux."""
import hashlib
import json
import os
from pathlib import Path
import re
import select
import shutil
import subprocess
import sys


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def fields(log, offset=0):
    with log.open(errors="replace") as stream:
        stream.seek(offset)
        for line in stream:
            try:
                yield json.loads(line)["fields"]
            except (ValueError, KeyError, TypeError):
                continue


def page_images(maps):
    # Identify the backing files by device and inode across mount namespaces.
    images = set()
    for line in maps.splitlines():
        parts = line.split(maxsplit=5)
        if len(parts) == 6 and re.search(r"/pages-[0-9]+\.img( \(deleted\))?$", parts[5]):
            images.add((parts[3], parts[4]))
    return images


def pss_mib(ids, profile, log):
    if profile == "firecracker":
        work = {}
        for event in fields(log):
            sid = event.get("sandbox_id")
            directory = event.get("pool_work_dir") or event.get("work_dir")
            if sid in ids and directory:
                work[sid] = directory
        by_dir = {}
        for proc in Path("/proc").glob("[0-9]*"):
            try:
                if (proc / "comm").read_text().strip() == "firecracker":
                    by_dir[os.readlink(proc / "cwd")] = int(proc.name)
            except (FileNotFoundError, PermissionError, ProcessLookupError):
                continue
        groups = [{by_dir[work[sid]]} for sid in ids]
    else:
        groups = []
        for sid in ids:
            root = Path("/sys/fs/cgroup/aenv-container") / f"aenv-{sid}"
            groups.append({int(p) for f in root.rglob("cgroup.procs")
                           for p in f.read_text().split()})
    pids = set.union(*groups)
    if not all(groups) or len(pids) != sum(map(len, groups)):
        raise RuntimeError("incomplete or overlapping sandbox PID sets")
    if profile == "shared":
        images = []
        for group in groups:
            group_imgs = set()
            for pid in group:
                try:
                    group_imgs |= page_images(Path(f"/proc/{pid}/maps").read_text())
                except (FileNotFoundError, ProcessLookupError):
                    continue
            images.append(group_imgs)
        if not set.intersection(*images):
            raise RuntimeError("no common CRIU page image mapped across launches")
    total = 0
    for pid in pids:
        try:
            text = Path(f"/proc/{pid}/smaps_rollup").read_text()
        except (FileNotFoundError, ProcessLookupError):
            continue
        match = re.search(r"^Pss:\s+(\d+) kB$", text, re.M)
        if match:
            total += int(match[1])
    return total / 1024


def main():
    profile, directory, server, port, patched = sys.argv[1:]
    root = Path(directory)
    if profile != "firecracker":
        caps = int(re.search(r"^CapEff:\s+(\w+)", Path("/proc/self/status").read_text(), re.M)[1], 16)
        if not caps & (1 << 25):
            sys.exit("Rootful CRIU restore needs CAP_SYS_TIME for time namespace offsets")
        for name in ("runc", "criu"):
            path = patched if name == "criu" and patched else shutil.which(name)
            if not path:
                sys.exit(f"missing {name} on the node PATH")
            version = subprocess.check_output([path, "--version"], text=True).strip()
            print(json.dumps({"binary": path, "version": version, "sha256": sha256(Path(path))}),
                  file=sys.stderr, flush=True)
        if profile == "copy" and subprocess.run(
                ["criu", "check", "--share-pages"], capture_output=True).returncode == 0:
            sys.exit("copy requires stock CRIU on the node PATH")
    # The driver passes an ephemeral key over stdin, never in argv or the log.
    env = {k: v for k, v in os.environ.items() if not k.startswith("AENV_")}
    env.update(TMPDIR=str(root / "tmp"), AENV_API_KEY=input(), AENV_HOME_PATH=str(root / "home"),
               AENV_RUNTIME_PATH=str(root / "run"), AENV_DEPS_PATH=str(root / "deps"),
               API_ADDR=f"127.0.0.1:{port}", AENV_LOG_FORMAT="json",
               RUST_LOG="agentenv=info,agentenv::sandbox::firecracker=debug")
    # stderr is an already-open log file owned by the unprivileged driver.
    with subprocess.Popen([server, "--config", root / "server.toml"], env=env,
                          stdin=subprocess.DEVNULL, stdout=sys.stderr) as child:
        try:
            while child.poll() is None:
                if not select.select([sys.stdin], [], [], 0.5)[0]:
                    continue
                line = sys.stdin.readline()
                if not line:
                    break
                ids = json.loads(line)
                if not ids or not all(re.fullmatch(r"[a-zA-Z0-9-]+", sid) for sid in ids):
                    raise ValueError("invalid sandbox IDs")
                try:
                    sample = pss_mib(ids, profile, root / "server.log")
                except (OSError, KeyError, RuntimeError, TypeError, ValueError) as error:
                    # Keep the server alive so the driver can clean up the round.
                    print(f"memory sample failed: {error}", file=sys.stderr, flush=True)
                    sample = 0
                print(sample, flush=True)
        finally:
            child.terminate()
            try:
                child.wait(timeout=150)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
    if child.returncode != 0:
        sys.exit(f"test server exited with {child.returncode}")


if __name__ == "__main__":
    main()
