"""Compare one snapshot lifecycle on Firecracker and two runc/CRIU profiles."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import json
import math
import os
from pathlib import Path
import platform
import secrets
import shlex
import socket
from statistics import median
import subprocess
import time
from threading import Lock
import urllib.error
import urllib.request

from node import fields, sha256

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
PROFILES = ("firecracker", "copy", "shared")


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def elapsed(start):
    return round((time.monotonic_ns() - start) / 1e6, 3)


def config(profile, args):
    backend = "firecracker" if profile == "firecracker" else "container"
    lines = [f'enabled_backends = ["{backend}"]', '[ublk]',
             'daemon_binary_path = ' + json.dumps(str(args.bin / "uvm-ublk-daemon")),
             'daemon_metrics_listen_addr = ""', '[snapshot]', 'repository_backend = "posix_fs"']
    if args.tools_url:
        lines += ['[tools]', 'version = ' + json.dumps(args.tools_version),
                  'url = ' + json.dumps(args.tools_url)]
    if backend == "container":
        lines += ['[container]', 'runtime = "runc"', 'user_namespace = false',
                  'restore_pid_file = true', 'criu_network_lock = "iptables"']
        if profile == "shared":
            lines += ['shared_pages = true', 'snapshot_dump_layout = "chain"',
                      'criu_path = ' + json.dumps(str(args.criu))]
        else:
            lines += ['shared_pages = false', 'snapshot_dump_layout = "self-contained"']
    return "\n".join(lines) + "\n"


class Trial:
    def __init__(self, profile, directory, args):
        self.profile = profile
        self.backend = "firecracker" if profile == "firecracker" else "container"
        self.root = directory
        self.args = args
        self.key = secrets.token_hex(32)
        self.url = f"http://127.0.0.1:{args.port}"
        self.http = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        self.log = directory / "server.log"
        (directory / "tmp").mkdir(mode=0o700)
        (directory / "server.toml").write_text(config(profile, args))
        self.credentials = directory / "aenv/credentials"
        self.credentials.parent.mkdir(mode=0o700)
        self.credentials.write_text(f'url = "{self.url}"\napi_key = "{self.key}"\n')

    def start(self):
        cmd = ["python3", "-I", str(HERE / "node.py"), self.profile,
               str(self.root), str(self.args.bin / "server"), str(self.args.port),
               str(self.args.criu) if self.profile == "shared" else ""]
        with self.log.open("a") as log:
            self.node = subprocess.Popen((["sudo", "-n"] if self.args.sudo else []) + cmd,
                                         stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                         stderr=log, text=True)
        self.node.stdin.write(self.key + "\n")
        self.node.stdin.flush()
        for _ in range(600):
            require(self.node.poll() is None, f"server failed, see {self.log}")
            try:
                with self.http.open(self.url + "/health", timeout=2):
                    # A pre-existing listener must never receive test operations.
                    self.api("GET", "/volumes?limit=1")
                    return
            except urllib.error.HTTPError:
                raise
            except (urllib.error.URLError, TimeoutError):
                time.sleep(0.5)
        raise TimeoutError(f"server did not start, see {self.log}")

    def stop(self):
        self.node.stdin.close()
        self.node.stdout.close()
        require(self.node.wait(timeout=180) == 0, f"server failed, see {self.log}")

    @contextmanager
    def running(self):
        try:
            self.start()
            yield
        finally:
            self.credentials.unlink(missing_ok=True)
            if hasattr(self, "node"):
                if self.node.poll() is None:
                    self.stop()
                else:
                    self.node.stdin.close()
                    self.node.stdout.close()
                    require(self.node.returncode == 0, f"server failed, see {self.log}")

    def api(self, method, path, body=None):
        headers = {"X-API-Key": self.key, "Content-Type": "application/json"}
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(self.url + path, data, headers, method=method)
        try:
            with self.http.open(req, timeout=300) as response:
                raw = response.read()
                return json.loads(raw) if raw else None
        except urllib.error.HTTPError as err:
            if method == "DELETE" and err.code == 404:
                return
            raise RuntimeError(f"{method} {path} returned HTTP {err.code}") from err

    def exec(self, sid, command):
        return subprocess.run([self.args.bin / "aenv", "exec", sid, "--", "sh", "-ec", command],
                              env=dict(os.environ, XDG_CONFIG_HOME=str(self.root)),
                              stdout=subprocess.PIPE, text=True, timeout=180, check=True).stdout.strip()

    def probe(self, sid, write=False):
        sig = "USR2" if write else "USR1"
        answer = self.exec(sid, f"""cd /root/probe
rm -f reply
kill -{sig} "$(cat pid)"
for i in $(seq 1 3000); do
    if test -s reply; then cat reply; rm reply; exit 0; fi
    sleep 0.02
done
exit 1""")
        state = answer.split()
        require(len(state) == 3 and len(state[0]) == 32 and len(state[2]) == 64,
                f"invalid process or disk state in {sid}")
        return state

    def verify_restore(self, sid, since=0):
        if self.backend == "container":
            ready = [f for f in fields(self.log, since)
                     if f.get("message") == "container ready"
                     and f.get("container") == f"aenv-{sid}" and f.get("restored")]
            require(ready and ready[-1]["shared_pages"] == (self.profile == "shared"),
                    f"missing restore evidence or unexpected CRIU fallback for {sid}")

    def check_template(self):
        """Build and launch a real template once before taking measurements."""
        item = self.api("POST", "/v3/templates", {"name": "probe-" + secrets.token_hex(6),
                                                  "cpuCount": 1, "memoryMB": 512})
        template = item["templateID"]
        with ExitStack() as cleanup:
            cleanup.callback(self.api, "DELETE", "/templates/" + template)
            build = f"/templates/{template}/builds/{item['buildID']}"
            self.api("POST", "/v2" + build, {
                "fromImage": self.args.image,
                "steps": [{"type": "RUN", "args": ["echo built > /root/built"]}],
                "startCmd": "sleep infinity",
            })
            for _ in range(300):
                status = self.api("GET", build + "/status")["status"]
                if status == "ready":
                    break
                require(status != "error", "template build failed")
                time.sleep(1)
            else:
                raise TimeoutError("template build timed out")
            require(self.api("GET", "/templates/" + template)["backend"] == self.backend,
                    "wrong template backend")
            sid = self.api("POST", "/sandboxes", {"templateID": template, "timeout": 120})["sandboxID"]
            cleanup.callback(self.api, "DELETE", "/sandboxes/" + sid)
            require(self.exec(sid, "cat /root/built") == "built", "missing build step output")
            self.exec(sid, "grep -aqx sleep /proc/[0-9]*/comm")
            self.verify_restore(sid)

    def round(self, restart=False):
        metrics = {}
        live, snapshots, volumes, tokens = set(), [], set(), set()
        seen = set()
        args = self.args

        def register(box):
            sid = box["sandboxID"]
            require(sid not in seen, "reused sandbox ID")
            seen.add(sid)
            live.add(sid)
            require(box["backend"] == self.backend, "wrong backend")
            if args.tools_url:
                token = box.get("envdAccessToken")
                require(token and token not in tokens, "missing or reused envd token")
                tokens.add(token)
            return sid

        def remove(sid):
            try:
                mounts = self.api("GET", "/sandboxes/" + sid)["volumeMounts"]
                volumes.update(m["name"] for m in mounts)
            finally:
                self.api("DELETE", "/sandboxes/" + sid)
                live.remove(sid)

        def snapshot(sid, name):
            offset = self.log.stat().st_size
            start = time.monotonic_ns()
            result = self.api("POST", f"/sandboxes/{sid}/snapshots", {"name": secrets.token_hex(8)})
            metrics[name + "_api_ms"] = elapsed(start)
            snapshots.append(result["snapshotID"])
            if self.backend == "container":
                events = [f for f in fields(self.log, offset) if f.get("container") == "aenv-" + sid
                          and f.get("message") == "container captured for a snapshot"]
                require(events, "missing container capture timings")
                metrics[name + "_frozen_ms"] = events[-1]["frozen_ms"]
                archive = "chain layered" if self.profile == "shared" else "archived"
                dumps = [f for f in fields(self.log, offset) if f.get("container") == "aenv-" + sid
                         and f.get("message") == "container snapshot dump " + archive]
                require(dumps, "missing dump archive evidence")
                dump = dumps[-1]
                metrics[name + "_pack_ms"] = dump["pack_ms"]
                if self.profile == "shared":
                    if name == "recapture":
                        require(events[-1]["shared_parent"] and dump["levels"] > 1,
                                "recapture did not use an incremental dump chain")
                    metrics[name + "_packed_bytes"] = dump["packed_bytes"]
                    metrics[name + "_chain_bytes"] = dump["chain_bytes"]
                else:
                    metrics[name + "_packed_bytes"] = dump["archive_bytes"]
            return snapshots[-1]

        register_lock = Lock()

        def launch(template):
            start = time.monotonic_ns()
            box = self.api("POST", "/sandboxes", {"templateID": template, "timeout": 900,
                                                   "secure": bool(args.tools_url)})
            api_time = elapsed(start)
            with register_lock:
                sid = register(box)
            self.exec(sid, args.command)
            return sid, api_time, elapsed(start)

        def cleanup():
            # Only resources of this fresh node. A partial fork can return
            # successes and errors together, so release successes as well.
            with ExitStack() as stack:
                stack.callback(delete_volumes)
                for snap in snapshots:
                    stack.callback(self.api, "DELETE", "/snapshots/" + snap)
                for sid in live:
                    stack.callback(remove, sid)

        def delete_volumes():
            with ExitStack() as stack:
                for name in volumes:
                    stack.callback(self.api, "DELETE", "/volumes/" + name)

        with ExitStack() as stack:
            stack.callback(cleanup)
            volume = "probe-" + secrets.token_hex(6)
            self.api("POST", "/volumes", {"name": volume, "sizeMB": 256})
            volumes.add(volume)
            src = register(self.api("POST", "/sandboxes-cold", {
                "image": args.image, "backend": self.backend, "timeout": 900,
                "cpuCount": 2, "memoryMB": args.mib + 768, "secure": bool(args.tools_url),
                "volumeMounts": [{"name": volume, "path": "/data"}]}))
            program = shlex.quote((HERE / "guest.py").read_text())
            self.exec(src, f"""mkdir /root/probe
nohup python3 -c {program} /root/probe /data {args.mib} </dev/null >/root/probe/log 2>&1 &
for i in $(seq 1 1200); do test -s /root/probe/pid && exit 0; sleep 0.1; done
exit 1""")
            base = self.probe(src)
            require(base[1] == "0", "bad initial generation")
            original = snapshot(src, "capture")
            changed = self.probe(src, write=True)
            require(changed[0] == base[0] and changed[1] == "1" and changed[2] != base[2],
                    "source did not continue independently after capture")
            remove(src)
            self.api("DELETE", "/volumes/" + volume)
            volumes.discard(volume)

            with ThreadPoolExecutor(max_workers=args.count) as pool:
                start = time.monotonic_ns()
                launches = list(pool.map(launch, [original] * args.count))
                metrics["launch_all_commands_ms"] = elapsed(start)
                ids = [sid for sid, _, _ in launches]
                metrics["launch_api_ms"] = [api for _, api, _ in launches]
                metrics["launch_to_command_ms"] = [cmd for _, _, cmd in launches]
                require(all(state == base for state in pool.map(self.probe, ids)), "snapshot mismatch")
                metrics["launch_all_verified_ms"] = elapsed(start)
                for sid in ids:
                    self.verify_restore(sid)
                self.node.stdin.write(json.dumps(ids) + "\n")
                self.node.stdin.flush()
                pss = self.node.stdout.readline()
                require(pss and float(pss) > 0, f"missing memory evidence, see {self.log}")
                metrics["launch_total_pss_mib"] = float(pss)

                parent = ids[0]
                require(self.probe(parent, write=True) == changed, "unexpected memory after write")
                for sid in ids[1:]:
                    require(self.probe(sid) == base, "write leaked to snapshot sibling")
                    remove(sid)
                delta = snapshot(parent, "recapture")
                restored, api_ms, cmd_ms = launch(delta)
                metrics["recapture_launch_api_ms"] = api_ms
                metrics["recapture_launch_to_command_ms"] = cmd_ms
                require(self.probe(restored) == changed, "recapture lost changes")
                self.verify_restore(restored)
                remove(restored)

                start = time.monotonic_ns()
                self.api("POST", f"/sandboxes/{parent}/pause")
                metrics["pause_api_ms"] = elapsed(start)
                if restart:
                    self.stop()
                    self.start()
                require(self.api("GET", "/sandboxes/" + parent)["state"] == "paused", "lost pause")
                before_resume = self.log.stat().st_size
                start = time.monotonic_ns()
                resumed = self.api("POST", f"/sandboxes/{parent}/resume", {"timeout": 900})
                metrics["resume_api_ms"] = elapsed(start)
                require(resumed["sandboxID"] == parent, "resume changed sandbox ID")
                self.exec(parent, args.command)
                metrics["resume_to_command_ms"] = elapsed(start)
                require(self.probe(parent) == changed, "resume lost process or disk state")
                self.verify_restore(parent, before_resume)

                start = time.monotonic_ns()
                outcomes = self.api("POST", f"/sandboxes/{parent}/fork",
                                    {"mode": "full", "count": args.count})
                metrics["fork_api_ms"] = elapsed(start)
                successes = [o["sandbox"] for o in outcomes if o.get("sandbox")]
                # Track every allocated child even if validation of one fails.
                live.update(box["sandboxID"] for box in successes)
                children = [register(box) for box in successes]
                require(len(outcomes) == len(children) == args.count, "partial fork")
                list(pool.map(lambda sid: self.exec(sid, args.command), children))
                metrics["fork_all_commands_ms"] = elapsed(start)
                require(all(state == changed for state in pool.map(self.probe, children)), "fork mismatch")
                metrics["fork_all_verified_ms"] = elapsed(start)
                for child in children:
                    self.verify_restore(child)
                next_state = [base[0], "2", base[2]]
                require(self.probe(children[0], write=True) == next_state, "child write failed")
                for sid in [parent, *children[1:]]:
                    require(self.probe(sid) == changed, "child write leaked")
                for sid in [parent, *children]:
                    remove(sid)
        return metrics


def summarize(rounds):
    result = {}
    for key in rounds[0]:
        values = []
        for row in rounds:
            v = row[key]
            values.extend(v if isinstance(v, list) else [v])
        values.sort()
        result[key] = {"n": len(values), "p50": median(values),
                       "p95": values[math.ceil(0.95 * len(values)) - 1]}
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", choices=(*PROFILES, "all"), default="all")
    parser.add_argument("--bin", type=Path, default=REPO / "target/release")
    parser.add_argument("--criu", type=Path, help="patched binary for shared restores")
    parser.add_argument("--tools-url", help="OverlayBD tools OCI reference with token rotation")
    parser.add_argument("--tools-version", help="release tag to use with --tools-url")
    parser.add_argument("--sudo", action="store_true", help="use sudo -n for the test node only")
    parser.add_argument("--image", default="docker.io/library/python:3.12-slim")
    parser.add_argument("--command", default="true", help="first read-only command after restore")
    parser.add_argument("--mib", type=int, default=1024)
    parser.add_argument("--count", type=int, default=4)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--port", type=int, default=18000)
    parser.add_argument("--out", type=Path, required=True, help="new directory on a test filesystem")
    args = parser.parse_args()
    profiles = PROFILES if args.profile == "all" else [args.profile]
    if not (1 <= args.count <= 100 and args.rounds >= 1 and args.mib > 0 and 0 < args.port < 65536):
        parser.error("expected 1..100 children, positive rounds and MiB, and a valid port")
    if "shared" in profiles and not args.criu:
        parser.error("shared requires --criu /absolute/path/to/patched/criu")
    if bool(args.tools_url) != bool(args.tools_version):
        parser.error("--tools-url and --tools-version must be used together")
    for name in ("bin", "criu", "out"):
        if getattr(args, name):
            setattr(args, name, getattr(args, name).resolve())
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
    args.out.mkdir(mode=0o700)
    manifest = {"kernel": platform.release(), "machine": platform.machine(),
                "cpus": os.cpu_count(), "image": args.image, "mib": args.mib, "count": args.count,
                "command": args.command, "rounds": args.rounds, "profiles": profiles,
                "sha256": {path.name: sha256(path) for path in binaries},
                "tools_version": args.tools_version, "tools_url": args.tools_url}
    (args.out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    for profile in profiles:
        directory = args.out / profile
        directory.mkdir(mode=0o700)
        trial = Trial(profile, directory, args)
        samples = []
        with trial.running(), (directory / "samples.jsonl").open("x") as out:
            trial.check_template()
            for i in range(args.rounds + 1):
                row = {"profile": profile, "round": i, "warmup": i == 0, "ok": False}
                try:
                    data = trial.round(restart=i == 0)
                    row.update(ok=True, metrics=data)
                    if i:
                        samples.append(data)
                finally:
                    print(json.dumps(row), file=out, flush=True)
                    print(profile, i, "passed" if row["ok"] else "FAILED", flush=True)
        summary = summarize(samples)
        (directory / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
        print(profile, json.dumps(summary))


if __name__ == "__main__":
    main()
