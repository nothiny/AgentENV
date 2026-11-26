# Patched CRIU for shared-pages restore (prototype)

`patches/0001-restore-share-pages.patch` adds `--share-pages` (also
`share-pages` in a CRIU config file) to CRIU 4.1.1. With it, a restore maps
the private memory it would copy `MAP_PRIVATE` from the dump's page images.
Restores of one dump then share its page cache, and a page is copied only
when a process writes it. Without the option, CRIU behaves as before.

The container backend uses it when `container.shared_pages = true` and
`container.criu_path` names the patched binary (see the configuration
reference).

## What it maps

- **Restorer path (dumps without a parent):** each run of at least 64 pages
  that CRIU would `preadv` into a VMA the restorer has already mapped at its
  final address is mapped over it instead, with that VMA's protection plus
  write. The restorer's last pass drops write where the VMA had none. Shorter
  runs, `MAP_GROWSDOWN` and hugetlb VMAs are still read.
- **Premapped path (dumps with a pre-dump parent, or VMAs inherited by
  children):** a premapped private VMA whose every page is one contiguous run
  of one image, following the parent chain, is mapped whole. It stays one VMA
  for the restorer to move, with `prot | PROT_WRITE` as CRIU premaps it. This
  happens only in tasks with no children to restore. A child that inherits a
  premapped VMA drops the pages it lacked with `MADV_DONTNEED`, and on a file
  mapping that would read the parent's data back instead of zeros.

## Semantics that change

- After `MADV_DONTNEED`, a shared mapping reads the dump's data again, not
  zeros. glibc malloc and the Go runtime don't depend on zeros there; jemalloc's
  forced purge does.
- `/proc/<pid>/maps` shows the image file for shared regions.
- A process restored this way can't be dumped again on its own: its dump would
  name the node's cached image files. The server refuses snapshot, fork and
  pause of such sandboxes.

## Build

```bash
images/criu/build.sh /var/tmp/i_yinzida/aenv-ct/state/criu-shared
```

This clones CRIU `v4.1.1`, applies the patches and builds in a throwaway
`debian:trixie` container. It leaves `OUT/criu`, which links against the same
Debian trixie libraries as the packaged `criu`, so it runs in the dev
container, not on the host. `CRIU_VERSION` and `CRIU_BUILD_IMAGE` override the
version and the build image.

## Test

- `scripts/tests/container-backend-sharedpages/criu.sh` exercises the binary
  alone. It covers a child whose inherited mapping differs from its parent's,
  and a read-write-execute mapping, each with a plain and a pre-dump parent.
- `sharedpages.sh` in the same directory runs it through the server.
