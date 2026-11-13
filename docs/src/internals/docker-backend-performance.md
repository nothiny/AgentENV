# Docker backend performance

This run used Ubuntu 24.04 with kernel 6.8.0-147-generic, Docker 29.1.3,
cgroup v2, and overlayfs. The test VM ran under QEMU TCG with 4 virtual
CPUs and 4 GiB of memory. The server and CLI were debug builds from the
Docker backend development tree. Each workload requested 1 CPU and 128 MiB.
Firecracker dependency provisioning also ran on the VM during this session,
so some measurements may include contention from package setup.

The image was built from the repository's Dockerfile and loaded into the
test Engine before timing. Ten sequential samples each created a fresh
container and uploaded the AgentENV tree at `05323abe`. The timed workload
checked shell script syntax and hashed the Rust and Go source files. Upload
and archive extraction ran before the timed command. The command time
includes the CLI and envd protocol. The lifecycle times include the
AgentENV HTTP request and readiness or teardown work as applicable.
The runner was subsequently updated to propagate shell syntax failures to
the caller. A separate smoke run of the updated runner produced the same
source digest as the ten samples.

| Measurement | Median | Min | Max |
| --- | ---: | ---: | ---: |
| Cold start, image preloaded | 5.79 s | 4.30 s | 11.58 s |
| Repository check | 7.84 s | 6.86 s | 8.82 s |
| Freeze | 881 ms | 423 ms | 2,185 ms |
| Unfreeze | 501 ms | 382 ms | 1,639 ms |
| Delete | 2.96 s | 2.11 s | 4.50 s |
| Running cgroup memory after command | 32.63 MiB | 32.29 MiB | 33.48 MiB |
| Frozen cgroup memory | 32.64 MiB | 32.30 MiB | 33.50 MiB |
| Failed start and cleanup | 8.14 s | 6.31 s | 8.45 s |

The failure series used a digest-pinned Debian image without envd. All
three requests returned HTTP 500. The test found zero remaining owned
containers or visible sandboxes after each response. Failure duration depends
on whether the Engine reports process exit before the readiness timeout.
The pilot run encountered the longer timeout path at 34.1 s. The table
describes one sequential run on a software-emulated host.

[Raw measurements](benchmarks/docker-backend-2026-11-13.json)

## Reproduce

Provision a disposable Engine and bridge using the
[Docker verification setup](multi-backend-todo.md#m4-专用-engine-复验).
Build AgentENV with `cargo build -p agentenv --bin server` and
`cargo build -p aenv`. Provide two pinned, preloaded images from the test
registry. The first uses the envd Dockerfile and the second lacks envd.

```sh
revision=05323abea960ab9348208d774c320d3782651544
git archive "$revision" > /tmp/agentenv-source.tar
python3 scripts/tests/measure-docker-backend.py \
  --server target/debug/server --cli target/debug/aenv \
  --socket /run/aenv-docker.sock --network agentenv-isolated \
  --image "$TEST_IMAGE" --broken-image "$TEST_BROKEN_IMAGE" \
  --repository /tmp/agentenv-source.tar --revision "$revision" \
  --samples 10 --output /tmp/docker-performance.json
```

The runner starts its own AgentENV process on loopback with temporary state,
credentials, and a unique ownership label. It measures cgroup
`memory.current` on the Engine host and verifies teardown by owner label.
