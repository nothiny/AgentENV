"""One AgentENV server for a benchmark round, and its API.

Runs /target/debug/server on 127.0.0.1:18000 with a profile's config. It
expects the private state run.sh sets up (AENV_HOME_PATH, AENV_RUNTIME_PATH,
XDG_CONFIG_HOME); every sandbox it creates is deleted when it stops.
"""

import http.client
import json
import os
import signal
import subprocess
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

PORT = 18000
API = f"http://127.0.0.1:{PORT}"
SERVER = os.environ.get("BENCH_SERVER", "/target/debug/server")
CLI = os.environ.get("BENCH_CLI", "/target/debug/aenv")
SECRET_KEYS = {"envdAccessToken", "trafficAccessToken"}


class ApiError(RuntimeError):
    def __init__(self, what, result):
        super().__init__(f"{what}: HTTP {result['status']} {str(result['body'])[:300]}")
        self.result = result


def redact(value):
    if isinstance(value, dict):
        return {k: redact(v) for k, v in value.items() if k not in SECRET_KEYS}
    if isinstance(value, list):
        return [redact(v) for v in value]
    return value


class Server:
    def __init__(self, profile, directory, overrides=None, log_filter=None):
        self.profile = profile
        self.dir = Path(directory)
        self.overrides = overrides or {}
        self.log_filter = log_filter or (
            "agentenv=info,agentenv::sandbox::envd=info,envd=info,uvm_ublk=info")
        self.key = ""
        self.process = None
        self.log_path = self.dir / "server.log"
        self.ids = set()
        self.snapshots = set()
        self._lock = threading.Lock()

    # -- lifecycle -------------------------------------------------------------

    def __enter__(self):
        if self.request("GET", "/health", timeout=1)["status"] != 0:
            raise RuntimeError(f"port {PORT} already has a listener")
        self.dir.mkdir(parents=True, exist_ok=True)
        config = self.dir / "server.toml"
        config.write_text(self.profile.server_toml(self.overrides))
        env = dict(os.environ, API_ADDR=f"127.0.0.1:{PORT}", AENV_CONFIG_PATH=str(config),
                   AENV_LOG_FORMAT="json", RUST_LOG=self.log_filter)
        log = self.log_path.open("a")
        self.process = subprocess.Popen([SERVER], env=env, stdout=log, stderr=subprocess.STDOUT,
                                        start_new_session=True)
        log.close()
        try:
            deadline = time.monotonic() + 240
            while time.monotonic() < deadline:
                if self.process.poll() is not None:
                    raise RuntimeError(f"server exited with {self.process.returncode}; see {self.log_path}")
                if self.request("GET", "/health", timeout=2)["status"] in (200, 204):
                    break
                time.sleep(0.25)
            else:
                raise RuntimeError("server did not become healthy")
            self.key = (Path(os.environ["AENV_HOME_PATH"]) / "secrets/api-key").read_text().strip()
            cred = Path(os.environ["XDG_CONFIG_HOME"]) / "aenv/credentials"
            cred.parent.mkdir(parents=True, exist_ok=True)
            cred.touch(mode=0o600)
            cred.write_text(f'url = "{API}"\napi_key = {json.dumps(self.key)}\n')
            return self
        except BaseException:
            self.stop()
            raise

    def __exit__(self, *_exc):
        self.stop()

    def stop(self, cleanup=True):
        try:
            if cleanup and self.process is not None and self.process.poll() is None:
                for sandbox_id in sorted(self.ids):
                    self.request("DELETE", f"/sandboxes/{sandbox_id}", timeout=60)
                for snapshot_id in sorted(self.snapshots):
                    self.request("DELETE", f"/snapshots/{snapshot_id}", timeout=60)
                self.ids.clear()
                self.snapshots.clear()
        finally:
            if self.process is not None and self.process.poll() is None:
                self.process.terminate()
                try:
                    self.process.wait(timeout=120)
                except subprocess.TimeoutExpired:
                    if os.environ.get("BENCH_WORK_ROOT"):
                        self.process.kill()
                    else:
                        os.killpg(self.process.pid, signal.SIGKILL)
                    self.process.wait()
            self.process = None

    def restart(self):
        """Stops the server keeping its sandboxes' records, and starts it again."""
        self.stop(cleanup=False)
        self.__enter__()

    @property
    def pid(self):
        return self.process.pid if self.process else None

    # -- HTTP --------------------------------------------------------------------

    def request(self, method, path, body=None, timeout=600):
        req = urllib.request.Request(
            API + path, method=method, data=None if body is None else json.dumps(body).encode(),
            headers={"X-API-Key": self.key, "Content-Type": "application/json"})
        start = time.monotonic_ns()
        epoch = time.time_ns()
        try:
            try:
                resp = urllib.request.urlopen(req, timeout=timeout)
            except urllib.error.HTTPError as err:
                resp = err
            with resp:
                status, raw = resp.code, resp.read().decode(errors="replace")
        except (OSError, http.client.HTTPException) as err:
            status, raw = 0, str(err)
        ms = (time.monotonic_ns() - start) / 1e6
        try:
            body_out = json.loads(raw) if raw else None
        except ValueError:
            body_out = raw
        return {"status": status, "ms": ms, "start_ns": epoch, "body": redact(body_out)}

    def _expect(self, what, result, *ok):
        if result["status"] not in ok:
            raise ApiError(what, result)
        return result

    # -- sandboxes ---------------------------------------------------------------

    def create(self, image, cpu=2, memory_mb=1024, timeout=3600, check=True, **extra):
        body = {"image": image, "backend": self.profile.backend, "cpuCount": cpu,
                "memoryMB": memory_mb, "timeout": timeout, "autoPause": False, **extra}
        result = self.request("POST", "/sandboxes-cold", body)
        if result["status"] == 201:
            with self._lock:
                self.ids.add(result["body"]["sandboxID"])
        elif check:
            raise ApiError("create", result)
        return result

    def launch(self, template_id, timeout=3600, check=True, **extra):
        body = {"templateID": template_id, "timeout": timeout, "autoPause": False, **extra}
        result = self.request("POST", "/sandboxes", body)
        if result["status"] == 201:
            with self._lock:
                self.ids.add(result["body"]["sandboxID"])
        elif check:
            raise ApiError("launch", result)
        return result

    def fork(self, sandbox_id, count, check=True):
        result = self.request("POST", f"/sandboxes/{sandbox_id}/fork",
                              {"count": count, "mode": "full"})
        kids = []
        if result["status"] in (200, 201) and isinstance(result["body"], list):
            for entry in result["body"]:
                sandbox = entry.get("sandbox") if isinstance(entry, dict) else None
                if sandbox and sandbox.get("sandboxID"):
                    kids.append(sandbox["sandboxID"])
        with self._lock:
            self.ids.update(kids)
        result["kids"] = kids
        if check and len(kids) != count:
            raise ApiError(f"fork ({len(kids)} of {count})", result)
        return result

    def snapshot(self, sandbox_id, name=None, check=True):
        result = self.request("POST", f"/sandboxes/{sandbox_id}/snapshots",
                              {"name": name or f"bench-{time.time_ns()}"})
        if result["status"] == 201:
            with self._lock:
                self.snapshots.add(result["body"]["snapshotID"])
        elif check:
            raise ApiError("snapshot", result)
        return result

    def pause(self, sandbox_id, check=True):
        result = self.request("POST", f"/sandboxes/{sandbox_id}/pause")
        if check and result["status"] // 100 != 2:
            raise ApiError("pause", result)
        return result

    def resume(self, sandbox_id, timeout=3600, check=True):
        result = self.request("POST", f"/sandboxes/{sandbox_id}/resume", {"timeout": timeout})
        if check and result["status"] // 100 != 2:
            raise ApiError("resume", result)
        return result

    def delete(self, sandbox_id):
        result = self.request("DELETE", f"/sandboxes/{sandbox_id}")
        if result["status"] in (204, 404):
            with self._lock:
                self.ids.discard(sandbox_id)
        return result

    def delete_snapshot(self, snapshot_id):
        result = self.request("DELETE", f"/snapshots/{snapshot_id}")
        if result["status"] in (200, 204, 404):
            with self._lock:
                self.snapshots.discard(snapshot_id)
        return result

    def metrics(self):
        result = self.request("GET", "/metrics", timeout=30)
        return result["body"] if result["status"] == 200 else ""

    # -- inside a sandbox (through the CLI) --------------------------------------

    def exec(self, sandbox_id, command, timeout=600, user=None):
        """Runs `sh -c command` in the sandbox (as envd's default user, root);
        returns code, ms, stdout, stderr. `user` is accepted for symmetry with
        upload; the CLI's exec has no user option."""
        args = [CLI, "exec", sandbox_id, "--", "sh", "-c", command]
        start = time.monotonic_ns()
        try:
            done = subprocess.run(args, timeout=timeout, capture_output=True, text=True,
                                  errors="replace")
            code, out, err = done.returncode, done.stdout, done.stderr
        except subprocess.TimeoutExpired as exc:
            code, out, err = 124, exc.stdout or "", f"timed out after {timeout}s"
            if isinstance(out, bytes):
                out = out.decode(errors="replace")
        return {"code": code, "ms": (time.monotonic_ns() - start) / 1e6,
                "stdout": out, "stderr": err}

    def upload(self, sandbox_id, local, remote, user="root"):
        done = subprocess.run([CLI, "upload", "--user", user, sandbox_id, str(local), remote],
                              capture_output=True, text=True, timeout=600)
        if done.returncode != 0:
            raise RuntimeError(f"upload {local} -> {remote}: {done.stderr.strip()[:300]}")

    # -- the server log ----------------------------------------------------------

    def log_events(self, since=0):
        """JSON log events from byte offset `since`; returns (events, new offset)."""
        events = []
        with self.log_path.open("rb") as log:
            log.seek(since)
            data = log.read()
        end = since + len(data)
        for line in data.splitlines():
            try:
                events.append(json.loads(line))
            except ValueError:
                continue
        return events, end

    def log_offset(self):
        return self.log_path.stat().st_size if self.log_path.exists() else 0


def event_fields(event):
    """The fields of a log event, with the message under "message" and span fields."""
    fields = dict(event.get("fields", {}))
    for span in event.get("spans", []) or []:
        for key, value in span.items():
            fields.setdefault(key, value)
    span = event.get("span") or {}
    for key, value in span.items():
        fields.setdefault(key, value)
    return fields


def find_events(events, message, **match):
    out = []
    for event in events:
        fields = event_fields(event)
        if message not in str(fields.get("message", "")):
            continue
        if all(str(v) in str(fields.get(k, "")) for k, v in match.items()):
            out.append(fields)
    return out
