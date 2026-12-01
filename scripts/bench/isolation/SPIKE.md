# Phase 1.0 spike: per-sandbox user namespace (2026-11-30, yzd_106)

Driver: `userns-spike.sh` (root in yzd-aenv-ct-dev; busybox rootfs, counter loop + 2.6 MB heap).
Scratch dirs `/state/userns-spike.*` were removed afterwards; no mounts left.

## Results

| Case | runc 1.1.15 | crun |
|---|---|---|
| run: userns + idmapped root (`mount -o X-mount.idmap`) | OK: init host uid = base, files land uid 0 on disk, /sys is sysfs | OK |
| checkpoint | OK | needs explicit spec binds for /dev/{null,zero,full,random,urandom,tty}, else "doesn't have a proper root mount" |
| restore, netns given by path (host- or userns-owned) | FAIL: CRIU creates the userns from the image, then `setns` into the external netns → EPERM | same |
| restore with `join-ns user` (runc passes it for a userns path) | FAIL: root task is already in a new userns | same |
| patched join-ns (root task stays in parent userns, joins late) | FAIL further on: timens offsets, private /proc mount need privileges after the join; abandoned | – |
| restore, runc-created netns (no path), same range | OK; runc checkpoints that netns as empty (veth not dumped), restore gets lo only | FAIL: mount-v2 bind remount EPERM (crun binds devices itself) |
| restore into another range, image map rewritten | OK | – |
| restore into another range, CRIU `userns-base` option (patch 0002) | OK: `uid_map: 0 268435456 65536 -> lower 268500992` | – |
| restore with share-pages into another range | OK, pages-*.img mapped | – |
| new files after restore | uid 0 on disk (idmap preserved) | – |

## Decision: design A, runc only
- runc creates the user namespace (uidMappings/gidMappings, no path) and the network namespace (no path).
- The server attaches the veth after the container's init exists: `/proc/<pid>/ns/net` → `work_dir/netns`, then `attach_guest`. Restores: after `runc restore` reports running.
- rootfs, tools and drive bind sources are idmapped clones made with a throwaway helper userns that has the same mapping.
- Restores rebase the dumped mapping with the patched CRIU's `userns-base` (images/criu/patches/0002), so every sandbox, fork child and cross-node launch gets its own host-id range.
- crun: not supported with user namespaces yet (device binds + mount-v2 remount EPERM); `user_namespace` applies to runc only.
- Rejected: CRIU patch to honour `join-ns user` (too many privileged steps after the join).
