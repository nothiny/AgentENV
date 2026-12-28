# Container Backend

A node runs sandboxes on Firecracker microVMs, on OCI containers, or on both
(`enabled_backends`). A container sandbox uses the same OverlayBD rootfs,
tools drive, envd, network slot and volumes as a microVM, under an OCI
runtime (`runc` or `crun`; `runsc` without checkpoint support). Create one
with `"backend": "container"` on `POST /sandboxes-cold`; requests that name
no backend use Firecracker.

## Capabilities

| | Firecracker | Container |
|---|---|---|
| Cold start, exec, files, proxy, egress rules, volumes, attached drives | yes | yes |
| Publish the rootfs as an image (`POST /sandboxes/{id}/images`) | yes | yes |
| Filesystem fork | yes | yes |
| Pause and resume, full fork, memory snapshots and launches from them | yes | with CRIU (`runc`/`crun`) |
| Template builds with steps | yes | yes, with CRIU |
| Dockerfile (BuildKit) and image-only builds | yes | no (Firecracker builders) |
| `extraBootArgs`, `customExtensionParams` | yes | no (VM and MMDS features) |

A container node that cannot checkpoint (no CRIU, or `runsc`) deletes
container sandboxes on timeout instead of pausing them, and refuses fork,
snapshot and template builds with `400`. On Linux 6.16 and newer kernels,
CRIU 4.3 or later is required to dump containers with open sockets (set
`container.criu_path` to a binary built by `images/criu/build.sh` when the
packaged CRIU is older).

## Snapshots do not cross backends

A memory snapshot holds its backend's state: a Firecracker snapshot a VM's
memory, a container snapshot CRIU's process dump. A template or snapshot
launches only on a node that runs the backend that captured it, and a
container snapshot only under the same OCI runtime. A node without that
backend answers `400` with reason `backend_not_enabled`, before fetching
anything. The filesystem-only form that moves between backends is an image
(`POST /sandboxes/{id}/images`, then `"image": "aenv/<name>"` on a cold create).

In a multi-node cluster the template records its backend (`backend` on
`GET /templates/{id}` and `GET /snapshots/{id}`), and the gateway routes each
launch to a node that runs it.

## Startup and capture

The backend prepares storage and networking concurrently. On container-only
nodes, the slot's `tap0` is created directly as one end of the container's
veth pair. On mixed nodes, slots start with a Firecracker TAP and a container
replaces it with the veth. Both paths use the same forwarding and egress rules.

Containers using the same tools device share one read-only host mount.
Each user namespace still has its own idmapped clone. The node keeps one
idle tools device mounted for reuse and unmounts it on eviction or shutdown.

When a frozen rootfs has no writes, discards or size changes relative to its
lower layers, capture reuses those layers without sealing an empty upper.
The live upper remains writable after thaw. Filesystem metadata updates
count as writes, so even an idle ext4 filesystem can require a new layer.
Extra drives, volumes and Firecracker keep their existing snapshot behavior.

A live snapshot or full fork can pre-copy memory to shorten the time the
source is frozen. A persistent pause stops the source after capture, so it
skips this extra pass. It still uses a shared parent when one is available.

Full fork children share the node's restore limit with snapshot launches and
resumes. Each completed child makes room for another, and results retain the
request order even when a child fails.

## What a restore does not keep

Pause and resume, full fork and launches from a container snapshot restore
the processes with CRIU:

- **TCP connections come back closed.** Established connections are saved
  so the dump succeeds, and are closed on restore; a process sees a reset on
  its next use and has to reconnect. Listening sockets are restored.
- **A server crash during a resume loses the checkpoint.** A sandbox whose
  resume was in progress when the server died is removed at the next start,
  with its dump (as on Firecracker). A resume that fails normally leaves the
  sandbox paused and can be retried.
- Each fork child and each launch gets its own identity: sandbox ID, access
  token (handed to the restored envd), network slot, cgroup, rootfs upper and
  volume copies.

## Isolation

Container sandboxes share the host kernel, which is weaker isolation than a
microVM: a kernel bug reachable from the sandbox reaches the host. Run
untrusted code on Firecracker, or on container nodes only within one trust
domain. Requests can say which they need with `isolation`: `vm` (Firecracker)
or `container`; with `backend` omitted it picks the backend, and a template
captured on the other backend is refused (`isolation_conflict`). A node with
`container.trusted_label` runs container sandboxes only for sandboxes whose
metadata sets that key to `true` (`container_not_admitted` otherwise), so
untrusted callers cannot land on the shared kernel.

Within that, each sandbox gets:

- Its own pid, ipc, uts, mount, cgroup and network namespaces, and cgroup
  limits on memory, CPU and processes.
- Docker's default capabilities without `CAP_NET_RAW`, `CAP_MKNOD` and
  `CAP_SETFCAP`, and `no_new_privs`.
- A seccomp filter that refuses mounting, namespace creation, kernel
  modules, `bpf`, `keyctl`, `userfaultfd` and the like (EPERM), io_uring
  (ENOSYS, so runtimes fall back to plain syscalls), and every socket family
  but unix, IPv4, IPv6, netlink and packet (EAFNOSUPPORT).
- With `container.user_namespace = true` (runc): its own user namespace.
  Root inside is an unprivileged host id from a range of 65536 that no other
  sandbox on the node holds (by network slot, from `container.userns_base`),
  so a process that escapes the container's namespaces holds no privilege on
  the host. The rootfs, tools and drives are idmapped mounts: what the
  sandbox writes as root is stored as uid 0, so images, layers and volumes
  are the same with or without it. Restores keep the mode of their dump and
  map it onto the new sandbox's own range, which takes the patched CRIU's
  `userns-base` (`images/criu`). Without a user namespace, CRIU sets a
  restored container's time-namespace offsets itself, which takes
  `CAP_SYS_TIME`: a server in a container without it (an unprivileged dev
  container) cannot restore, while restores into a user namespace can.
- With `container.apparmor_profile = "aenv-container"`: the AppArmor profile
  in `config/apparmor`, after Docker's, which denies mounts and writes to
  `/proc` and `/sys` outside the sandbox's own entries. Load it on the host
  first.
- With `container.io_*`: `io.max` limits on its rootfs and drives, and with
  `container.io_weight` its share of contended I/O.
- With `container.lxcfs_root`: LXCFS's `/proc/meminfo`, `cpuinfo`, `stat`,
  `uptime`, `loadavg`, `diskstats` and `swaps`, which show its own limits
  and use.
- With `container.dump_share_label` (e.g. `tenant`): launches of a snapshot
  share its unpacked dump, page cache and, with shared pages, memory only
  with launches whose metadata has the same value for that key, so one
  tenant cannot time another's page cache through a shared dump.

## Shared memory pages (prototype)

With `container.shared_pages = true` and a CRIU built with `images/criu/build.sh`
(`container.criu_path`), restored sandboxes map their dump's memory
copy-on-write from the node's dump cache instead of copying it. That covers
snapshot launches, full fork children and resumes. Sandboxes restored from one
dump share its pages, and a page is copied only when a sandbox writes it.
It is off by default.

Such a sandbox can be paused, fully forked and snapshotted like any other,
which allows branching several levels deep (tree search, say).

- **What each dump holds.** It names the dump the sandbox was restored from,
  or its last fork or snapshot, as its parent. It holds only the pages written
  since, including memory the restore copied. A process started after the
  restore is dumped whole. The parent's files
  are then hard-linked into the new dump, so the dump stands alone: a pause
  survives a restart, and a snapshot's archive launches on any node. The
  links take no space on the node, and every dump in the chain shares its
  page cache.
- **Chain length.** After 8 levels, a dump is a full one again.
- **The parent's own files.** A self-contained snapshot's archive carries
  them in full. A chain-referenced one does not; see below.

### Snapshot dump layouts

`container.snapshot_dump_layout` (or `dumpLayout` in a snapshot request) sets
how a snapshot stores its process dump:

- **`self-contained`** (the default): one archive of the whole dump chain per
  snapshot. The snapshot needs nothing else to launch, so it can be copied
  between repositories and launched by nodes that predate layers. Each
  snapshot stores, uploads and downloads the whole chain.
- **`chain`**: each level of the chain (one dump without its parent) is a
  content-addressed layer of the repository, stored once for every snapshot
  whose chain has it. `vm_state` then holds only an index of the layers. A
  snapshot of a sandbox restored from another snapshot stores and uploads
  only its own level: about the pages written since, plus CRIU's metadata. A
  launch fetches only the levels its node lacks. Each level is unpacked once
  per node, and every chain that has it links its files, so the launches of
  all the snapshots of one lineage on a node share their page cache. A
  sandbox launched from a chain on another node builds its own snapshots on
  that chain, so they too store only their own level. Nodes that predate
  layers refuse such a snapshot (its `vm_state` is not an archive).

Layers are kept like the repository's other shared layers: deleting a
snapshot leaves them.

### Lazy launch across nodes (prototype)

On a node that lacks some of a chain's levels, those levels are cold: by
default a launch downloads and unpacks them all before it restores. With
`container.dump_lazy_fetch = true` (uncompressed layers, a repository that
reads ranges, and `/dev/fuse`):

- the launch fetches each such level's small CRIU images, and links its page
  images to read-only files of a FUSE mount the server serves under the dump
  cache. CRIU maps them as it maps any dump, and the restore goes on;
- a read of a range that has not arrived fetches it from the repository at
  once;
- the rest arrives in the background: first the pages the snapshot's
  processes had read when it was taken (its *hot set*, which a chain
  snapshot records from the page tables of its mappings), then the
  snapshot's own level, then everything else. Hot ranges are read ahead into
  the page cache too. `dump_lazy_fetch_concurrency` bounds the reads in
  flight.

All sandboxes on the node share one page cache per level. Their own pauses,
forks and snapshots dump incrementally on these files as on any dump. A
pause, and a self-contained snapshot, wait for the levels they map and copy
their page images in, since those must outlive the server or leave the node.

### Long dump chains

Each pause, fork or snapshot of a sandbox that maps a dump adds a level to
its chain. A restore maps each run of pages from the chain's oldest dump and
reads over it only what later levels changed (`--share-root-map` in AgentENV's
CRIU fork), so a resume costs what the chain wrote, not its depth.

Once the chain has `dump_flatten_depth` levels above its root (4 by default),
the node runs `criu merge-images` in the background (AgentENV's CRIU fork). If those
levels together occupy less than `dump_flatten_keep_root_max_pct` percent
of the root (25 by default) and CRIU supports `--keep-root`, it combines
only those levels. Siblings keep sharing the root. Otherwise it rewrites
the entire chain. A full merge also runs early if at least two upper levels
together exceed the root's size. A depth setting of 0 disables both kinds.

Later dumps can use a completed merge without waiting for one in progress.
Running processes keep their original mappings. At depth 8 the next dump
is full. The node runs up to `dump_merge_concurrency` merges at once
(default 1), including at most one full merge. Raise this limit if independent
chains queue for long periods (see `waited_ms` in the merge log). The node
keeps up to `dump_merges_kept` results (default 8) for later dumps. Increasing
this count pins more files, even when the dump cache exceeds its size target.
With `dump_share_label`, the node deduplicates background jobs and reuses
their results only within the same sharing scope.

Every dump runs with CRIU's `network-lock skip` when CRIU supports
`network_lock_rpc_config` (`criu_network_lock`, built by `images/criu/build.sh`). Restores close the TCP connections a dump saved, so
the iptables lock protects nothing, and it costs about 120 ms per dump and
again per restore.

What changes for the processes:

- **`MADV_DONTNEED` on shared memory.** On a private file mapping, dropped
  pages read the dump back, not zeros, which some allocators (jemalloc's
  forced purge) do not expect. By default (`shared_pages_discard = "fail"`)
  such calls fail with `EINVAL` and the memory stays as it is: jemalloc then
  treats it as not purged, and glibc and Go ignore the result.
  `shared_pages_discard = "reread"` lets them through. That mode is for
  measurement only: it breaks allocators that expect zeroed pages, and the
  server warns at startup. A call that starts before a shared mapping and
  runs into it is not caught.
- **Small mappings.** `shared_pages_min_vma_mb` keeps mappings smaller than
  it private (copied).
- **Processes with children.** A process with children in the dump restores
  the memory they inherited by copying.

See the [configuration reference](../../configuration/reference.md) for the
container keys (`runtime`, `restore_concurrency`, `restore_pid_file`, `dump_cache_mb`,
`pre_dump_min_mb`, `dump_compression`, `snapshot_dump_layout`, `dump_lazy_fetch`,
`dump_lazy_fetch_concurrency`, `shared_pages`,
`shared_pages_discard`, `shared_pages_min_vma_mb`, `dump_flatten_depth`,
`dump_flatten_keep_root_max_pct`, `dump_merge_concurrency`, `dump_merges_kept`,
`criu_path`, `criu_network_lock`).

## Comparing snapshot behavior

From the repository root, see `scripts/benchmark/oci/README.md` for a
three-profile comparison of Firecracker, runc with stock CRIU, and runc
with shared pages and incremental dumps. It verifies a resident process,
rootfs and managed volume across capture, launch, pause, resume and full
fork before reporting latency and memory use.
