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

Runs shorter than 64 pages, `MAP_GROWSDOWN`, hugetlb, AIO-ring and shadow-stack VMAs are always read.

- **Restorer path (VMAs restored by the restorer: dumps without a parent):** every page run CRIU would `preadv` is split at VMA boundaries. CRIU merges contiguous pages into one iov even across VMAs. Each piece of 64 pages or more is mapped over the VMA the restorer has already placed at its final address, with that VMA's protection plus write; the restorer's last pass drops write where the VMA had none. The rest is read with `pread`.
- **Premapped path (dumps with a pre-dump parent, or VMAs inherited by children):** each chunk the restore reads that is one contiguous range of one image (following the parent chain) is mapped over the premapped area. A chunk is a pagemap entry clipped to its VMA, so a hole or a page dirtied after the pre-dump only costs the chunk it is in. The mapping uses `prot | PROT_WRITE`, as CRIU premaps.
  - The VMA is then several kernel VMAs (anonymous gaps and mapped runs), marked `VMA_SHARE_SPLIT`. The runs are passed to the restorer, which moves such a VMA piece by piece through a temporary area instead of with one `mremap`.
  - This happens only in tasks with no children to restore. A child that inherits a premapped VMA drops the pages it lacked with `MADV_DONTNEED`, and on a file mapping that would read the parent's data back instead of zeros.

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
  alone, each case with a plain dump and with a pre-dump parent:
  - a child whose inherited mapping differs from its parent's;
  - a read-write-execute mapping;
  - two adjacent VMAs;
  - a VMA with holes and pages dirtied after the pre-dump.
- `sharedpages.sh` in the same directory runs it through the server.
