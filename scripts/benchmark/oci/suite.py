"""Multi-process & real-agent workload benchmark matrix for Firecracker vs runc/CRIU."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import platform
import secrets
import shutil
import socket
import subprocess
import time
from threading import Lock
import traceback
import urllib.error
import urllib.request

from node import fields, sha256
from run import PROFILES, config, elapsed, require, summarize
from workloads import (
    WorkloadSpec,
    build_registry,
    inspect_tree_cmd,
    parse_probe_output,
    state_key,
)

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def seed_deps(deps_cache: Path | None, dest: Path) -> None:
    if not deps_cache or not deps_cache.is_dir() or dest.exists():
        return
    try:
        shutil.copytree(deps_cache, dest, copy_function=os.link)
    except OSError:
        if dest.exists():
            shutil.rmtree(dest)
        shutil.copytree(deps_cache, dest)


def extract_failure_diagnostics(log_path: Path, max_lines: int = 25) -> list[str]:
    if not log_path.exists():
        return []
    interesting = []
    for line in log_path.read_text(errors="replace").splitlines():
        low = line.lower()
        if any(k in low for k in ('"level":"error"', '"level":"warn"', "criu", "checkpoint", "restore", "failed", "panic")):
            interesting.append(line[:500])
    return interesting[-max_lines:]


class WorkloadTrial:
    """Runs one (workload, profile) combination on a dedicated isolated AgentENV node."""

    def __init__(self, workload: WorkloadSpec, image_ref: str, profile: str, directory: Path, args):
        self.workload = workload
        self.image_ref = image_ref
        self.profile = profile
        self.backend = "firecracker" if profile == "firecracker" else "container"
        self.root = directory
        self.args = args
        self.key = secrets.token_hex(32)
        self.url = f"http://127.0.0.1:{args.port}"
        self.http = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        self.log = directory / "server.log"
        self.node = None
        (directory / "tmp").mkdir(mode=0o700, exist_ok=True)
        seed_deps(args.deps_cache, directory / "deps")
        server_cfg = config(profile, args)
        if profile == "shared" and workload.shared_pages_discard:
            server_cfg = server_cfg.replace(
                "shared_pages = true\n",
                f'shared_pages = true\nshared_pages_discard = "{workload.shared_pages_discard}"\n',
                1,
            )
        (directory / "server.toml").write_text(server_cfg)
        self.credentials = directory / "aenv/credentials"
        self.credentials.parent.mkdir(mode=0o700, exist_ok=True)
        self.credentials.write_text(f'url = "{self.url}"\napi_key = "{self.key}"\n')

    def start(self):
        cmd = [
            "python3", "-I", str(HERE / "node.py"),
            self.profile, str(self.root), str(self.args.bin / "server"),
            str(self.args.port), str(self.args.criu) if self.profile == "shared" else "",
        ]
        with self.log.open("a") as log:
            self.node = subprocess.Popen(
                (["sudo", "-n"] if self.args.sudo else []) + cmd,
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log, text=True,
            )
        self.node.stdin.write(self.key + "\n")
        self.node.stdin.flush()
        deadline = time.monotonic() + 300
        while time.monotonic() < deadline:
            if self.node.poll() is not None:
                raise RuntimeError(f"test server exited early ({self.node.returncode}); see {self.log}")
            try:
                with self.http.open(self.url + "/health", timeout=2):
                    self.api("GET", "/volumes?limit=1")
                    return
            except urllib.error.HTTPError:
                raise
            except (urllib.error.URLError, TimeoutError, OSError):
                time.sleep(0.3)
        raise TimeoutError(f"test server did not become healthy; see {self.log}")

    def stop(self):
        if self.node is None:
            return
        try:
            self.node.stdin.close()
        except OSError:
            pass
        try:
            rc = self.node.wait(timeout=180)
        except subprocess.TimeoutExpired:
            self.node.kill()
            self.node.wait(timeout=10)
            rc = -9
        self.node = None
        require(rc == 0, f"test server exited with {rc}; see {self.log}")

    @contextmanager
    def running(self):
        try:
            self.start()
            yield
        finally:
            self.credentials.unlink(missing_ok=True)
            try:
                self.stop()
            except Exception:
                if self.node is not None:
                    self.node.kill()
                    self.node.wait(timeout=10)
                    self.node = None

    def api(self, method: str, path: str, body=None, timeout: int = 300):
        data = None if body is None else json.dumps(body).encode()
        headers = {"X-API-Key": self.key}
        if data is not None:
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request(self.url + path, data=data, headers=headers, method=method)
        try:
            with self.http.open(req, timeout=timeout) as resp:
                raw = resp.read()
                return json.loads(raw) if raw else None
        except urllib.error.HTTPError as error:
            detail = error.read().decode(errors="replace")
            raise RuntimeError(f"{method} {path} -> HTTP {error.code}: {detail}") from error

    def exec(self, sid: str, command: str, timeout: int | None = None) -> str:
        env = {**os.environ, "XDG_CONFIG_HOME": str(self.root), "HOME": str(self.root)}
        proc = subprocess.run(
            [str(self.args.bin / "aenv"), "exec", sid, "--", "sh", "-lc", command],
            env=env, capture_output=True, text=True,
            timeout=timeout or self.workload.probe_timeout_s,
        )
        require(proc.returncode == 0, f"aenv exec failed in {sid} (rc={proc.returncode}): {proc.stderr.strip() or proc.stdout.strip()}")
        return proc.stdout.strip()

    def probe(self, sid: str, write: bool = False) -> dict:
        out = self.exec(sid, self.workload.probe_cmd(write), timeout=self.workload.probe_timeout_s)
        return parse_probe_output(out)

    def inspect_tree(self, sid: str) -> dict:
        out = self.exec(sid, inspect_tree_cmd(), timeout=60)
        for line in reversed(out.splitlines()):
            line = line.strip()
            if line.startswith("{") and line.endswith("}"):
                return json.loads(line)
        raise RuntimeError(f"failed to parse inspect_tree output: {out!r}")

    def verify_restore(self, sid: str, since: int = 0):
        if self.backend == "container":
            ready = [
                f for f in fields(self.log, since)
                if f.get("message") == "container ready"
                and f.get("container") == f"aenv-{sid}"
                and f.get("restored")
            ]
            require(
                ready and ready[-1]["shared_pages"] == (self.profile == "shared"),
                f"missing restore evidence or unexpected CRIU fallback for {sid}",
            )

    def round(self, restart: bool = False, partial: dict | None = None) -> tuple[dict, dict]:
        metrics = partial if partial is not None else {}
        live, snapshots, volumes = set(), [], set()
        seen = set()
        args = self.args
        wl = self.workload

        def register(box: dict) -> str:
            sid = box["sandboxID"]
            require(sid not in seen, "reused sandbox ID")
            seen.add(sid)
            live.add(sid)
            require(box["backend"] == self.backend, f"wrong backend: {box['backend']}")
            return sid

        def remove(sid: str):
            try:
                mounts = self.api("GET", "/sandboxes/" + sid).get("volumeMounts", [])
                volumes.update(m["name"] for m in mounts)
            except Exception:
                pass
            finally:
                try:
                    self.api("DELETE", "/sandboxes/" + sid)
                finally:
                    live.discard(sid)

        def snapshot(sid: str, name: str) -> str:
            offset = self.log.stat().st_size
            start = time.monotonic_ns()
            result = self.api("POST", f"/sandboxes/{sid}/snapshots", {"name": secrets.token_hex(8)}, timeout=600)
            metrics[name + "_api_ms"] = elapsed(start)
            snapshots.append(result["snapshotID"])
            if self.backend == "container":
                events = [
                    f for f in fields(self.log, offset)
                    if f.get("container") == "aenv-" + sid
                    and f.get("message") == "container captured for a snapshot"
                ]
                require(events, "missing container capture timings")
                metrics[name + "_frozen_ms"] = events[-1]["frozen_ms"]
                archive = "chain layered" if self.profile == "shared" else "archived"
                dumps = [
                    f for f in fields(self.log, offset)
                    if f.get("container") == "aenv-" + sid
                    and f.get("message") == "container snapshot dump " + archive
                ]
                require(dumps, "missing dump archive evidence")
                dump = dumps[-1]
                metrics[name + "_pack_ms"] = dump["pack_ms"]
                if self.profile == "shared":
                    if name == "recapture":
                        require(
                            events[-1].get("shared_parent") and dump.get("levels", 0) > 1,
                            "recapture did not use an incremental dump chain",
                        )
                    metrics[name + "_packed_bytes"] = dump["packed_bytes"]
                    metrics[name + "_chain_bytes"] = dump["chain_bytes"]
                else:
                    metrics[name + "_packed_bytes"] = dump["archive_bytes"]
            return snapshots[-1]

        register_lock = Lock()

        def launch(template: str):
            start = time.monotonic_ns()
            box = self.api("POST", "/sandboxes", {
                "templateID": template,
                "timeout": 900,
                "secure": bool(args.tools_url),
            }, timeout=300)
            api_time = elapsed(start)
            with register_lock:
                sid = register(box)
            self.exec(sid, args.command, timeout=60)
            return sid, api_time, elapsed(start)

        def delete_volumes():
            for name in list(volumes):
                try:
                    self.api("DELETE", "/volumes/" + name)
                except Exception:
                    pass

        def cleanup():
            for sid in list(live):
                try:
                    remove(sid)
                except Exception:
                    pass
            for snap in list(snapshots):
                try:
                    self.api("DELETE", "/snapshots/" + snap)
                except Exception:
                    pass
            delete_volumes()

        with ExitStack() as stack:
            stack.callback(cleanup)
            volume = "mp-" + secrets.token_hex(6)
            self.api("POST", "/volumes", {"name": volume, "sizeMB": wl.volume_mb})
            volumes.add(volume)
            src = register(self.api("POST", "/sandboxes-cold", {
                "image": self.image_ref,
                "backend": self.backend,
                "timeout": 900,
                "cpuCount": wl.cpu_count,
                "memoryMB": wl.memory_mb,
                "secure": bool(args.tools_url),
                "volumeMounts": [{"name": volume, "path": "/data"}],
            }, timeout=300))

            self.exec(src, wl.start_cmd(), timeout=wl.start_timeout_s)
            base = self.probe(src, write=False)
            require(int(base["generation"]) == 0, f"bad initial generation: {base}")
            tree_stats = self.inspect_tree(src)
            self._last_tree_stats = tree_stats

            original = snapshot(src, "capture")
            changed = self.probe(src, write=True)
            require(
                changed["nonce"] == base["nonce"]
                and int(changed["generation"]) == 1
                and changed["digest"] != base["digest"],
                f"source did not continue independently after capture: base={base} changed={changed}",
            )
            remove(src)
            try:
                self.api("DELETE", "/volumes/" + volume)
                volumes.discard(volume)
            except Exception:
                pass

            with ThreadPoolExecutor(max_workers=args.count) as pool:
                start = time.monotonic_ns()
                launches = list(pool.map(launch, [original] * args.count))
                metrics["launch_all_commands_ms"] = elapsed(start)
                ids = [sid for sid, _, _ in launches]
                metrics["launch_api_ms"] = [api for _, api, _ in launches]
                metrics["launch_to_command_ms"] = [cmd for _, _, cmd in launches]
                probed = list(pool.map(lambda s: self.probe(s, write=False), ids))
                require(
                    all(state_key(st) == state_key(base) for st in probed),
                    f"snapshot mismatch: base={base} probed={probed}",
                )
                metrics["launch_all_verified_ms"] = elapsed(start)
                for sid in ids:
                    self.verify_restore(sid)
                self.node.stdin.write(json.dumps(ids) + "\n")
                self.node.stdin.flush()
                pss = self.node.stdout.readline()
                require(pss and float(pss) > 0, f"missing memory evidence, see {self.log}")
                metrics["launch_total_pss_mib"] = float(pss)

                parent = ids[0]
                after_write = self.probe(parent, write=True)
                require(
                    after_write["nonce"] == base["nonce"]
                    and int(after_write["generation"]) == 1
                    and after_write["digest"] != base["digest"],
                    f"unexpected state after write: {after_write}",
                )
                for sid in ids[1:]:
                    sib = self.probe(sid, write=False)
                    require(state_key(sib) == state_key(base), f"write leaked to sibling {sid}: {sib}")
                    remove(sid)

                delta = snapshot(parent, "recapture")
                restored, api_ms, cmd_ms = launch(delta)
                metrics["recapture_launch_api_ms"] = api_ms
                metrics["recapture_launch_to_command_ms"] = cmd_ms
                delta_state = self.probe(restored, write=False)
                require(state_key(delta_state) == state_key(after_write), f"recapture lost changes: {delta_state} vs {after_write}")
                self.verify_restore(restored)
                remove(restored)

                start = time.monotonic_ns()
                self.api("POST", f"/sandboxes/{parent}/pause", timeout=300)
                metrics["pause_api_ms"] = elapsed(start)
                if restart:
                    self.stop()
                    self.start()
                require(self.api("GET", "/sandboxes/" + parent)["state"] == "paused", "lost pause state")
                before_resume = self.log.stat().st_size
                start = time.monotonic_ns()
                resumed = self.api("POST", f"/sandboxes/{parent}/resume", {"timeout": 900}, timeout=300)
                metrics["resume_api_ms"] = elapsed(start)
                require(resumed["sandboxID"] == parent, "resume changed sandbox ID")
                self.exec(parent, args.command, timeout=60)
                metrics["resume_to_command_ms"] = elapsed(start)
                self.verify_restore(parent, before_resume)
                resumed_state = self.probe(parent, write=False)
                require(state_key(resumed_state) == state_key(after_write), f"resume lost state: {resumed_state}")

                before_fork = self.log.stat().st_size
                start = time.monotonic_ns()
                outcomes = self.api("POST", f"/sandboxes/{parent}/fork", {
                    "mode": "full",
                    "count": args.count,
                }, timeout=600)
                metrics["fork_api_ms"] = elapsed(start)
                successes = [o["sandbox"] for o in outcomes if o.get("sandbox")]
                live.update(box["sandboxID"] for box in successes)
                children = [register(box) for box in successes]
                require(len(outcomes) == len(children) == args.count, f"partial fork: {outcomes}")
                list(pool.map(lambda s: self.exec(s, args.command, timeout=60), children))
                metrics["fork_all_commands_ms"] = elapsed(start)
                child_states = list(pool.map(lambda s: self.probe(s, write=False), children))
                require(
                    all(state_key(st) == state_key(after_write) for st in child_states),
                    f"fork child state mismatch: {child_states}",
                )
                metrics["fork_all_verified_ms"] = elapsed(start)
                for child in children:
                    self.verify_restore(child, before_fork)

                # Mutate child 0 and verify parent and sibling children are unaffected.
                child_next = self.probe(children[0], write=True)
                require(
                    child_next["nonce"] == after_write["nonce"]
                    and int(child_next["generation"]) == 2
                    and child_next["digest"] != after_write["digest"],
                    f"child write failed: {child_next}",
                )
                for sid in [parent, *children[1:]]:
                    st = self.probe(sid, write=False)
                    require(state_key(st) == state_key(after_write), f"child write leaked to {sid}: {st}")
                for sid in [parent, *children]:
                    remove(sid)

        return metrics, tree_stats


def resolve_image(image_key: str, args) -> str:
    override = getattr(args, f"image_{image_key}", None)
    if override:
        return override
    if args.image_dir:
        candidate = args.image_dir / f"oci-{image_key}"
        if candidate.is_dir():
            return f"ocidir://{candidate.resolve()}:latest"
    if image_key == "python":
        return "docker.io/library/python:3.12-slim"
    raise SystemExit(
        f"missing OCI image for {image_key!r}: run images/build.sh or pass --image-dir / --image-{image_key}"
    )


def run_cell(wl: WorkloadSpec, image_ref: str, profile: str, cell_dir: Path, args) -> dict:
    cell_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    result = {
        "workload": wl.name,
        "category": wl.category,
        "description": wl.description,
        "profile": profile,
        "image": image_ref,
        "cpu_count": wl.cpu_count,
        "memory_mb": wl.memory_mb,
        "count": args.count,
        "rounds": args.rounds,
        "ok": False,
        "passed_rounds": 0,
        "tree_stats": None,
        "summary": None,
        "error": None,
        "diagnostics": [],
    }
    trial = WorkloadTrial(wl, image_ref, profile, cell_dir, args)
    samples = []
    tree_samples = []
    try:
        with trial.running(), (cell_dir / "samples.jsonl").open("w") as out:
            for i in range(args.rounds + 1):
                row = {"workload": wl.name, "profile": profile, "round": i, "warmup": i == 0, "ok": False}
                partial_metrics = {}
                trial._last_tree_stats = None
                try:
                    data, tree_stats = trial.round(
                        restart=(i == 0 and not args.no_restart_warmup),
                        partial=partial_metrics,
                    )
                    row.update(ok=True, tree_stats=tree_stats, metrics=data)
                    tree_samples.append(tree_stats)
                    if i > 0:
                        samples.append(data)
                except Exception as err:
                    if trial._last_tree_stats:
                        tree_samples.append(trial._last_tree_stats)
                        row["tree_stats"] = trial._last_tree_stats
                    if partial_metrics:
                        row["partial_metrics"] = partial_metrics
                        result["partial_metrics"] = partial_metrics
                    row.update(ok=False, error=str(err))
                    print(json.dumps(row), file=out, flush=True)
                    print(f"[{wl.name}][{profile}] round {i} FAILED: {err}", flush=True)
                    raise
                print(json.dumps(row), file=out, flush=True)
                print(
                    f"[{wl.name}][{profile}] round {i} passed "
                    f"(procs={tree_stats['proc_count']} threads={tree_stats['thread_count']} "
                    f"vmas={tree_stats['vma_count']} fds={tree_stats['fd_count']} rss={tree_stats['guest_rss_mib']}MiB "
                    f"cap={data['capture_api_ms']}ms launch={data['launch_all_verified_ms']}ms "
                    f"pss={data['launch_total_pss_mib']:.1f}MiB fork={data['fork_api_ms']}ms)",
                    flush=True,
                )
        result["ok"] = True
        result["passed_rounds"] = len(samples)
        result["tree_stats"] = tree_samples[-1] if tree_samples else None
        result["summary"] = summarize(samples)
        (cell_dir / "summary.json").write_text(json.dumps(result["summary"], indent=2) + "\n")
    except Exception as err:
        result["ok"] = False
        result["passed_rounds"] = len(samples)
        result["tree_stats"] = tree_samples[-1] if tree_samples else None
        result["error"] = f"{type(err).__name__}: {err}"
        result["traceback"] = traceback.format_exc()
        result["diagnostics"] = extract_failure_diagnostics(trial.log)
        if not args.keep_going:
            (cell_dir / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            raise
    (cell_dir / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workloads", default="T1-single,T2-medium,T3-large,T4-extreme,W1-coding,W2-jupyter,W3-chromium")
    parser.add_argument("--profiles", default="firecracker,copy,shared")
    parser.add_argument("--bin", type=Path, default=REPO / "target/release")
    parser.add_argument("--criu", type=Path, help="patched CRIU binary for shared restores")
    parser.add_argument("--deps-cache", type=Path, help="optional pre-downloaded deps directory to hardlink")
    parser.add_argument("--image-dir", type=Path, help="directory containing oci-{python,coding,jupyter,chromium}")
    parser.add_argument("--image-python", help="override image ref for tree workloads")
    parser.add_argument("--image-coding", help="override image ref for W1-coding")
    parser.add_argument("--image-jupyter", help="override image ref for W2-jupyter")
    parser.add_argument("--image-chromium", help="override image ref for W3-chromium")
    parser.add_argument("--chromium-extra-flags", default="", help="extra flags passed to headless Chromium")
    parser.add_argument("--tools-url", help="OverlayBD tools OCI reference with token rotation")
    parser.add_argument("--tools-version", help="release tag to use with --tools-url")
    parser.add_argument("--sudo", action="store_true", help="use sudo -n for the test node only")
    parser.add_argument("--command", default="true", help="first read-only command after restore")
    parser.add_argument("--tree-mib", type=int, default=512, help="total anonymous working set MiB for T1-T4")
    parser.add_argument("--count", type=int, default=4, help="concurrent restores and fork children")
    parser.add_argument("--rounds", type=int, default=3, help="measured rounds (excluding warmup round 0)")
    parser.add_argument("--port", type=int, default=18000)
    parser.add_argument("--no-restart-warmup", action="store_true", help="skip server restart during warmup pause")
    parser.add_argument("--fail-fast", dest="keep_going", action="store_false", default=True)
    parser.add_argument("--out", type=Path, required=True, help="new output directory on a short path")
    args = parser.parse_args()

    registry = build_registry(tree_mib=args.tree_mib, chromium_extra_flags=args.chromium_extra_flags)
    workload_names = [w.strip() for w in args.workloads.split(",") if w.strip()]
    profiles = [p.strip() for p in args.profiles.split(",") if p.strip()]
    for w in workload_names:
        if w not in registry:
            parser.error(f"unknown workload {w!r}; choose from {', '.join(registry)}")
    for p in profiles:
        if p not in PROFILES:
            parser.error(f"unknown profile {p!r}; choose from {', '.join(PROFILES)}")
    if "shared" in profiles and not args.criu:
        parser.error("shared profile requires --criu /path/to/patched/criu")
    if bool(args.tools_url) != bool(args.tools_version):
        parser.error("--tools-url and --tools-version must be used together")

    for attr in ("bin", "criu", "deps_cache", "image_dir", "out"):
        if getattr(args, attr):
            setattr(args, attr, getattr(args, attr).resolve())

    binaries = [args.bin / name for name in ("server", "aenv", "uvm-ublk-daemon")]
    if "shared" in profiles:
        binaries.append(args.criu)
    devices = ["/dev/ublk-control"] + (["/dev/kvm"] if "firecracker" in profiles else [])
    missing = [str(p) for p in binaries if not os.access(p, os.X_OK)]
    missing += [p for p in devices if not Path(p).exists()]
    if missing:
        parser.error("missing prerequisites: " + ", ".join(missing))
    if not args.sudo and os.geteuid() != 0:
        parser.error("the rootful test node requires --sudo on this host")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", args.port))

    resolved_images = {w: resolve_image(registry[w].image_key, args) for w in workload_names}
    args.out.mkdir(mode=0o700, parents=True, exist_ok=False)

    manifest = {
        "kernel": platform.release(),
        "machine": platform.machine(),
        "cpus": os.cpu_count(),
        "workloads": workload_names,
        "profiles": profiles,
        "tree_mib": args.tree_mib,
        "count": args.count,
        "rounds": args.rounds,
        "chromium_extra_flags": args.chromium_extra_flags,
        "images": resolved_images,
        "sha256": {path.name: sha256(path) for path in binaries},
    }
    (args.out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")

    results = []
    for w_name in workload_names:
        wl = registry[w_name]
        for profile in profiles:
            # Keep subpaths ultra-short so Firecracker Unix sockets never hit 108-byte SUN_LEN.
            short_p = {"firecracker": "fc", "copy": "cp", "shared": "sh"}[profile]
            cell_dir = args.out / f"{w_name}_{short_p}"
            res = run_cell(wl, resolved_images[w_name], profile, cell_dir, args)
            results.append(res)
            (args.out / "results.json").write_text(json.dumps({"manifest": manifest, "results": results}, indent=2) + "\n")

    from report import render_markdown
    md = render_markdown(manifest, results)
    (args.out / "report.md").write_text(md)
    print("\n" + md)


if __name__ == "__main__":
    main()
