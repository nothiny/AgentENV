# Snapshot lifecycle comparison

Use the same AgentENV checkout, host, guest image and workload for all three
runs. This exercises the public sandbox API on a single local POSIX node.
The Firecracker baseline includes this branch's coordinated full fork with
volumes. Record the commit when sharing results.

| Profile | Runtime | Memory restore and storage |
| --- | --- | --- |
| `firecracker` | Firecracker with KVM | AgentENV's default VM snapshot path |
| `copy` | runc and stock CRIU on the node PATH | Copy memory, self-contained dump |
| `shared` | runc and the CRIU supplied by `--criu` | Private mappings of page images, incremental dump chain |

Both runc profiles use a rootful runtime, iptables network locking and
`restore_pid_file = true`. The primary comparison keeps optional hot-set
remapping, upper-layer mapping and lazy cross-node fetching off.

## Run

Use a **dedicated, disposable Linux test host**. The server manages host
networking, mounts, cgroups and ublk devices. Stop other AgentENV servers.
Use only a trusted checkout, binaries, images and output parent directory.
Review `node.py` before using sudo. The driver and tests run as your user.
The helper starts a privileged server, inspects sandbox processes and
requests graceful shutdown when the driver closes its pipe.

- Python 3.10+ with the standard library, Docker for building CRIU, and
  the normal AgentENV build and host prerequisites.
- KVM for Firecracker, ublk, cgroup v2, network namespaces, a filesystem
  with room for multiple copies of the workload, and enough free RAM for
  the source plus all children. Use a short output path for Unix sockets.
- For containers, install runc and stock CRIU on the privileged PATH.
  Check the host supports `criu check`, including checkpoint/restore
  privileges and `CAP_SYS_TIME` for rootful time namespace restoration.
  Match the stock version to the patched build (4.1.1) where possible.
  The patched binary requires Debian trixie compatible libraries.
  See [CRIU build notes](../../../images/criu/README.md) for the optional
  Linux 6.16 socket fix. Record any compatibility patches for both runs.
- The node must be able to download dependencies and pull the guest image.
  Use a pinned image digest with Python 3, a POSIX shell, GNU coreutils and
  grep when publishing results.

From the repository root, use a fresh build directory and a fresh output
directory for each invocation.

```sh
python3 -m unittest discover -s scripts/benchmark/oci -v
cargo build --locked --release -p agentenv --bin server -p aenv --bin aenv \
    -p uvm-ublk-daemon --bin uvm-ublk-daemon
build=$(mktemp -d /var/tmp/aenv-criu.XXXXXXXX)
images/criu/build.sh "$build"
sudo -v
python3 scripts/benchmark/oci/run.py --sudo --criu "$build/criu" \
    --bin "${CARGO_TARGET_DIR:-target}/release" \
    --mib 1024 --count 4 --rounds 5 --out /var/tmp/ae-01
```

Use `--profile firecracker`, `--profile copy` or `--profile shared` to
isolate a failure. Only shared needs `--criu`. The driver uses `sudo -n`
for each node start, including the warmup restart. Ensure the authorization
lasts for the run. The API binds to loopback on `--port` (default 18000).
Every profile gets its own credentials, runtime, dependencies and state.
Output directories persist, including root-owned files and sensitive logs.
Share reviewed metrics only.

By default the workload uses `docker.io/library/python:3.12-slim` and
`secure=false`. To also require distinct envd tokens for each newly
created sandbox, pass an OverlayBD tools image supporting token rotation,
for example `--tools-version 0.1.2-dev.3 --tools-url 'ocidir:///state/tools-oci:{version}'`
after importing that image on the node. Use the same tools for every profile.

## What must pass

1. Build and launch a template. Check its backend, RUN output and running
   start command. This check runs once before the warmup.
2. In a cold sandbox with an exclusive volume, start a resident Python
   process. It holds a random nonce and a private anonymous working set
   (`--mib`). A signal returns the nonce, generation and SHA-256 of all
   bytes, provided the rootfs and volume markers match the generation.
3. Capture, mutate one byte in every hundredth 4 KiB page on the still
   running source, then delete the source and its volume. Launch
   `--count` copies concurrently. Each must have a new ID and reproduce the
   original process state through the saved PID.
4. Check total process PSS after reading all data. Shared launches must
   map a common CRIU page image by device and inode. Check restore logs
   for fallback. Write in one instance, check siblings, then capture again
   and restore the modified generation. Shared recapture must use a parent
   and produce multiple dump levels.
5. Pause and resume the same ID. The warmup also restarts the server
   between pause and resume. Full-fork the resumed sandbox, verify each
   child, mutate one child, then check the parent and siblings.

These checks cover the tested workload. They do not establish equivalent
security isolation, support for live TCP connections, or compatibility
with every process or memory allocator. See the [backend limitations](../../../docs/src/concepts/sandboxes/container-backend.md).
For a separate concurrent-write stress test, see
[full fork consistency](../../tests/container-backend-fullfork/consistency.sh).

## Reading the results

`manifest.json` records the workload, host and executable hashes.
Each profile has `server.toml`, `server.log` (including runc and CRIU
versions and hashes for containers), `samples.jsonl` and `summary.json`.
Round zero is excluded. Failure aborts the run and prevents a summary for
that profile. A failed measured or warmup round has `ok=false`.

| Metric | Scope |
| --- | --- |
| `capture_api_ms`, `recapture_api_ms` | HTTP request through completed publication for the original and modified working sets |
| `launch_api_ms`, `launch_to_command_ms` | Per launch, from request to response or through the first successful `aenv exec`, including CLI overhead |
| `recapture_launch_*_ms` | Single launch from the modified snapshot |
| `launch_all_commands_ms`, `launch_all_verified_ms` | Batch wall time through all commands, then through full memory and marker checks |
| `launch_total_pss_mib` | Sum of Linux PSS across launched Firecracker processes or container cgroups after verification. Excludes server, ublk daemon and unaccounted page cache |
| `pause_api_ms`, `resume_api_ms`, `resume_to_command_ms` | Same-ID pause and resume, with a separate command-ready measurement |
| `fork_api_ms`, `fork_all_commands_ms`, `fork_all_verified_ms` | One full fork request, then through child commands and through verification |
| `*_frozen_ms`, `*_pack_ms`, `*_packed_bytes`, `*_chain_bytes` | Container diagnostics from server logs. Newly packed process dump bytes exclude rootfs and volumes. Chain size includes referenced levels |

Use a read-only `--command` (default `true`). Compare command-ready time
with verified time to expose deferred page faults. For a first comparison,
repeat with counts 1, 4 and 16, adjusting to host capacity. Count 1 skips
sibling checks. Report failures, sample count, median and nearest-rank p95.
Individual launches are pooled across rounds. Batch metrics contribute one
sample per round. At five rounds p95 is the largest batch observation.
Use more rounds for tail claims, vary profile order between runs and report
host CPU, RAM, disk, kernel and image digest. These are local restores with
warm caches. They do not measure a fresh node fetching from remote storage.

## Multi-process and real-agent workload suite

To evaluate CRIU scaling across process count, threads, VMAs, open FDs, and
real agent process trees (shell + LSP + pytest workers, Jupyter + ipykernel,
and headless Chromium), build the pinned local OCI workload images and run
`suite.py`:

```sh
python3 -m unittest discover -s scripts/benchmark/oci -v
scripts/benchmark/oci/images/build.sh /var/tmp/aenv-bench-images
python3 scripts/benchmark/oci/suite.py \
    --sudo \
    --bin "${CARGO_TARGET_DIR:-target}/release" \
    --criu "$build/criu" \
    --image-dir /var/tmp/aenv-bench-images \
    --workloads T1-single,T2-medium,T3-large,T4-extreme,W1-coding,W2-jupyter,W3-chromium \
    --profiles firecracker,copy,shared \
    --tree-mib 512 --count 4 --rounds 3 \
    --chromium-extra-flags="--js-flags=--no-memory-protection-keys" \
    --out /var/tmp/ae-mp
```

Workloads:

- `T1-single`..`T4-extreme` (4 GiB RAM / 4 vCPU, 512 MiB total anonymous data):
  controlled scaling sweep across 1, 16, 64, and 128 Python processes with
  guard-separated distinct VMAs, barrier-verified threads, pipes, epoll FDs,
  and open sentinel files.
- `W1-coding` (4 GiB RAM / 4 vCPU): persistent `bash`, live `pylsp` language
  server verified via LSP `hover`/`didChange`, and 8 persistent Python/pytest
  workers.
- `W2-jupyter` (4 GiB RAM / 4 vCPU): `jupyter-server` + live `ipykernel` (ZMQ,
  256 MiB NumPy array) + 4 helper workers, verified over fresh WebSocket
  connections executing new cells without re-running initialization.
- `W3-chromium` (8 GiB RAM / 4 vCPU): headless Chromium with 6 active tabs
  (16 MiB `Uint8Array` + live timer each), verified over fresh CDP connections.
  On hosts with Intel PKU, pass `--chromium-extra-flags="--js-flags=--no-memory-protection-keys"`
  because CRIU 4.1.1 does not preserve VMA protection keys across restore.

`report.py <out>/results.json` renders the Markdown summary tables.
