# Docker workload backend

AgentENV can run its server as a container, including when it runs Firecracker
workloads. The Docker workload backend uses a local Linux Docker Engine to
run the workload itself. The existing [Docker service deployment](docker.md)
and [Compose deployment](docker-compose.md) describe service packaging.

## Capabilities

| Operation | Firecracker | Docker |
| --- | --- | --- |
| Cold start | Default when the request omits `backend` | Set `"backend": "docker"` and use an approved envd image digest |
| Command, file, service proxy | Supported | Supported via envd and the isolated bridge |
| Checkpoint pause and resume | Releases VM resources and restores from persisted state | HTTP 501 |
| Freeze and unfreeze | HTTP 501 | Keeps the same container, processes, expiration deadline, and resource reservation |
| Committed snapshots, templates, fork, managed volumes | Supported | HTTP 501 for snapshot and fork. Template launches and attached or managed drives require Firecracker |
| Network policy | Firecracker network policy | Deny external traffic, with fixed network configuration |
| Resource accounting | VM resource allocation and guest metrics | Engine CPU, memory, PID and log limits. Disk quota and disk usage metrics are unavailable |

Use `runtimeState` to distinguish `frozen` from checkpoint `paused`. The
legacy `state` reports `paused` for a frozen runtime. Docker expiry deletes
the container, including when frozen. Freeze and unfreeze are idempotent.

## Deploy and verify

Run the service and a dedicated rootful Engine in a Linux host or VM with
cgroup v2, seccomp, and Docker's bridge firewall enabled. Give only the
AgentENV service account access to the Engine socket. Use a unique, stable
`[docker].owner` for the node state directory and Engine. See the
[configuration reference](../configuration/reference.md#docker) and
[isolated bridge setup](../internals/multi-backend-todo.md#m4-专用-engine-复验).
Keep the bridge address and ingress rules in place across restarts. Bind any
test registry to the host loopback interface.

Build the envd image from `images/docker-sandbox/Dockerfile`, push it to an
operator-controlled registry, and allow the returned repository digest.
For a Docker-only node:

```toml
enabled_sandbox_backends = ["docker"]

[docker]
owner = "docker-node-01"
socket = "/run/agentenv-engine.sock"
network = "agentenv-isolated"
allowed_images = ["registry.example/envd@sha256:<digest>"]
```

Start AgentENV with `server --config ./agentenv.toml`. Send an authenticated
`POST /sandboxes-cold` with the allowed digest, `"backend": "docker"`, and
`"allowInternetAccess": false`. Use the returned sandbox ID with
`POST /sandboxes/{sandboxID}/freeze`, `POST /sandboxes/{sandboxID}/unfreeze`
and `DELETE /sandboxes/{sandboxID}`. A Docker-only node returns 503 for
a default Firecracker creation request.

In a cluster, upgrade Scheduler and Gateway before enabling Docker on
nodes. Enable scheduler reporting and verify the node advertises Docker
in `GET /nodes`. Mixed nodes still need Firecracker's device and network
setup. Use this backend for controlled workloads on dedicated infrastructure.

## Recovery and rollback

- Docker writes resident record version 1. It records the runtime identity
  and its lifecycle state. A normal AgentENV shutdown freezes the original
  container, and startup reconnects to that same container and process.
- Engine interruption may preserve the original process with live restore.
  AgentENV reconciles against Engine identity, container ID, and process start
  time. A lost process cannot be recovered from a resident record. The
  writable container filesystem and process state are tied to that container.
- Firecracker uses checkpoint envelope version 2 and reads legacy version 1.
  Published Firecracker snapshot manifests retain format version 1.
- Drain by disabling new placements on the node and letting Docker work
  finish, expire, or be deleted. Verify no owned Docker containers or
  resident records remain before disabling Docker or downgrading the server.
  Stop the server before backing up the state directory. For a downgrade,
  verify checkpoint compatibility against the exact target binary and retain
  the backup. Keep persisted artifacts and their repository available.
- If the Engine is unreachable during recovery, restore access to the original
  socket and restart AgentENV. Keep the owner label and state directory
  unchanged during recovery. An expired or deleted Docker container needs a
  new creation request.

## Test environments

Rust and Go unit tests can run in a build container with their normal
dependencies. Run the Docker backend contract on a disposable Linux VM with
its own Engine, bridge, and test state. The CI job follows this layout. Use
`make test-docker-backend` with the
[test Engine environment variables](../internals/multi-backend-todo.md#m4-专用-engine-复验).

Firecracker integration can run in a Linux test container when the host
exposes working `/dev/kvm` and ublk devices and supports the required
network namespaces and capabilities. The test user needs permission to
create a VM through KVM. Use `make test-e2e-compose` for the
[containerized service smoke tests](docker-compose.md) and
`make test-agent-integration` for the Rust integration suite.
