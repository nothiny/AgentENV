#!/usr/bin/env python3
"""Measure sequential Docker lifecycle and repository checks on a disposable node."""
import argparse
import http.client
import json
import os
import secrets
import statistics
import subprocess
import tempfile
import time
from pathlib import Path


def timed(operation, *args):
    start = time.perf_counter_ns()
    result = operation(*args)
    return result, (time.perf_counter_ns() - start) / 1e6


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--socket", type=Path, required=True)
    parser.add_argument("--network", required=True)
    parser.add_argument("--image", required=True)
    parser.add_argument("--broken-image", required=True, help="Digest-pinned image without /agentenv/envd")
    parser.add_argument("--repository", type=Path, required=True, help="Tar archive with a Git revision's files at its root")
    parser.add_argument("--revision", required=True)
    parser.add_argument("--port", type=int, default=18100)
    parser.add_argument("--samples", type=int, default=10)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    socket = args.socket.resolve(strict=True)
    if socket == Path("/var/run/docker.sock").resolve() or not socket.is_socket() or os.getuid() == 0:
        parser.error("run as a non-root user with a dedicated Docker Engine socket")
    if args.samples < 1:
        parser.error("--samples must be positive")
    owner = f"measure-{secrets.token_hex(6)}"
    key = secrets.token_hex(24)

    def docker(*argv):
        return subprocess.check_output(["docker", "--host", f"unix://{socket}", *argv], text=True).strip()

    def request(method, path, expected, body=None):
        connection = http.client.HTTPConnection("127.0.0.1", args.port, timeout=90)
        try:
            connection.request(method, path, json.dumps(body) if body is not None else None,
                               {"X-API-Key": key, "Content-Type": "application/json"})
            response = connection.getresponse()
            payload = response.read()
            if response.status != expected:
                raise RuntimeError(f"{method} {path}: {response.status}: {payload[:512]!r}")
            return json.loads(payload) if payload else None
        finally:
            connection.close()

    def owned():
        return docker("ps", "-aq", "--filter", f"label=io.agentenv.owner={owner}").splitlines()

    def cgroup_memory(container):
        pid = int(docker("inspect", "-f", "{{.State.Pid}}", container))
        membership = next(line[3:] for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines()
                          if line.startswith("0::"))
        return int((Path("/sys/fs/cgroup") / membership.lstrip("/") / "memory.current").read_text())

    def create(image, expected=201):
        return request("POST", "/sandboxes-cold", expected, {
            "backend": "docker", "image": image, "allowInternetAccess": False,
            "autoPause": False, "secure": True, "timeout": 180, "cpuCount": 1, "memoryMB": 128,
        })

    with tempfile.TemporaryDirectory(prefix="aenv-docker-measure-") as tmp:
        state = Path(tmp)
        cli_config = state / "config"
        (cli_config / "aenv").mkdir(parents=True)
        credentials = cli_config / "aenv/credentials"
        credentials.write_text(f'url = "http://127.0.0.1:{args.port}"\napi_key = "{key}"\n')
        credentials.chmod(0o600)
        env = {**os.environ, "XDG_CONFIG_HOME": str(cli_config), "AENV_API_KEY": key,
               "API_ADDR": f"127.0.0.1:{args.port}", "AENV_HOME_PATH": str(state / "home"),
               "AENV_RUNTIME_PATH": str(state / "run"), "AENV_DEPS_PATH": str(state / "deps")}
        config = state / "aenv.toml"
        config.write_text(
            'enabled_sandbox_backends = ["docker"]\n'
            '[snapshot]\nrepository_backend = "posix_fs"\n'
            f'[docker]\nowner = "{owner}"\nsocket = {json.dumps(str(socket))}\n'
            f'network = {json.dumps(args.network)}\n'
            f'allowed_images = {json.dumps([args.image, args.broken_image])}\n'
        )
        log_path = state / "server.log"
        with log_path.open("wb") as log:
            server = subprocess.Popen([args.server.resolve(), "--config", config], env=env,
                                      stdout=log, stderr=subprocess.STDOUT)
        samples = []
        failures = []
        try:
            for _ in range(100):
                if server.poll() is not None:
                    raise RuntimeError("AgentENV server exited during startup")
                try:
                    request("GET", "/health", 204)
                    break
                except OSError:
                    time.sleep(0.1)
            else:
                raise RuntimeError("AgentENV server did not become ready")

            def cli(*argv):
                return subprocess.check_output([args.cli.resolve(), *argv], env=env, text=True, timeout=60)

            for sample in range(args.samples):
                row = {"sample": sample + 1}
                sandbox, row["create_ms"] = timed(create, args.image)
                sid = sandbox["sandboxID"]
                path = f"/sandboxes/{sid}"
                container, = owned()
                try:
                    cli("upload", sid, str(args.repository.resolve()), "/tmp/source.tar")
                    prepare = "mkdir /tmp/source && tar -xf /tmp/source.tar -C /tmp/source"
                    cli("exec", sid, "/bin/sh", "-ec", prepare)
                    workload = (
                        "cd /tmp/source; "
                        "test -f Cargo.toml; "
                        "invalid=$(find scripts -type f -name '*.sh' ! -exec bash -n {} \\; -print); "
                        "if [[ -n $invalid ]]; then printf '%s\\n' \"$invalid\" >&2; exit 1; fi; "
                        "find src services -type f \\( -name '*.rs' -o -name '*.go' \\) -print0 "
                        "| sort -z | xargs -0 sha256sum | sha256sum"
                    )
                    digest, row["execute_ms"] = timed(cli, "exec", sid, "/bin/bash", "-o", "pipefail", "-ec", workload)
                    row["workload_sha256"] = digest.split()[0]
                    row["running_memory_bytes"] = cgroup_memory(container)
                    _, row["freeze_ms"] = timed(request, "POST", path + "/freeze", 204)
                    if docker("inspect", "-f", "{{.State.Paused}}", container) != "true":
                        raise RuntimeError("Engine did not freeze the container")
                    row["frozen_memory_bytes"] = cgroup_memory(container)
                    _, row["unfreeze_ms"] = timed(request, "POST", path + "/unfreeze", 204)
                    if cli("exec", sid, "/bin/cat", "/tmp/source/rust-toolchain.toml") == "":
                        raise RuntimeError("source tree disappeared after unfreeze")
                finally:
                    _, row["delete_ms"] = timed(request, "DELETE", path, 204)
                if owned():
                    raise RuntimeError("delete returned with a container still present")
                samples.append(row)
            for _ in range(min(args.samples, 3)):
                error, elapsed = timed(create, args.broken_image, 500)
                if owned() or request("GET", "/sandboxes", 200):
                    raise RuntimeError("failed start left a container or visible sandbox")
                failures.append({"request_and_cleanup_ms": elapsed, "http_code": error["code"]})
        except Exception:
            print(log_path.read_text()[-12000:], flush=True)
            raise
        finally:
            server.terminate()
            try:
                server.wait(timeout=60)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()
            for container in owned():
                docker("rm", "-f", container)

    if len({row["workload_sha256"] for row in samples}) != 1:
        raise RuntimeError("repository workload output changed across samples")
    summary = {key: {"median": statistics.median(row[key] for row in samples),
                     "min": min(row[key] for row in samples), "max": max(row[key] for row in samples)}
               for key in samples[0] if key.endswith(("_ms", "_bytes"))}
    args.output.write_text(json.dumps({
        "repository_revision": args.revision,
        "image": args.image,
        "broken_image": args.broken_image,
        "kernel": os.uname().release,
        "architecture": os.uname().machine,
        "engine": docker("info", "--format", "{{.ServerVersion}} {{.CgroupVersion}} {{.Driver}}"),
        "resources": {"cpu": 1, "memory_mib": 128},
        "image_cache": "preloaded",
        "samples": samples,
        "failed_starts": failures,
        "summary": summary,
    }, indent=2) + "\n")


if __name__ == "__main__":
    main()
