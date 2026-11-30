# Patched CRIU for shared-pages restore (prototype)

`patches/0001-restore-share-pages.patch` adds to CRIU 4.1.1 (each option
also works in a CRIU config file):

- `--share-pages`: a restore maps the private memory it would copy
  `MAP_PRIVATE` from the dump's page images. Restores of one dump then share
  its page cache, and a page is copied only when a process writes it.
- `--share-pages-guard`: with `--share-pages`, `madvise(MADV_DONTNEED)` on
  mapped memory fails with `EINVAL` (see below).
- `--share-pages-min-vma <pages>`: with `--share-pages`, only VMAs of at
  least this many pages are mapped.
- `--share-images-root <dir>`: a dump writes memory mapped from page images
  under `dir` as anonymous memory, building on its parent (see below).
- `--share-stamp <file>`: a restore records which processes it made and
  against which dump their soft-dirty bits are reset; a dump uses that to
  write only what those processes changed (see below).

Without them, CRIU behaves as before.

The container backend uses it when `container.shared_pages = true` and
`container.criu_path` names the patched binary (see the configuration
reference).

`patches/0002-restore-userns-base.patch` adds `--userns-base <id>`: a
restore of processes that ran in a user namespace maps that namespace's
lowest dumped parent id to `id`, keeping every extent's offset from it.
Without it CRIU writes the dumped mapping back as it was, so a dump could
only be restored into the host-id range it was taken in. The container
backend passes it for every restore of a sandbox that ran in a user
namespace (`container.user_namespace`), so each restore gets the range of
its own network slot.

## What it maps

Runs shorter than 64 pages, `MAP_GROWSDOWN`, hugetlb, AIO-ring and shadow-stack VMAs are always read.

- **Restorer path (VMAs restored by the restorer: dumps without a parent):** every page run CRIU would `preadv` is split at VMA boundaries. CRIU merges contiguous pages into one iov even across VMAs. Each piece of 64 pages or more is mapped over the VMA the restorer has already placed at its final address, with that VMA's protection plus write; the restorer's last pass drops write where the VMA had none. The rest is read with `pread`.
- **Premapped path (dumps with a pre-dump parent, or VMAs inherited by children):** each chunk the restore reads that is one contiguous range of one image (following the parent chain) is mapped over the premapped area. A chunk is a pagemap entry clipped to its VMA, so a hole or a page dirtied after the pre-dump only costs the chunk it is in. The mapping uses `prot | PROT_WRITE`, as CRIU premaps.
  - The VMA is then several kernel VMAs (anonymous gaps and mapped runs), marked `VMA_SHARE_SPLIT`. The runs are passed to the restorer, which moves such a VMA piece by piece through a temporary area instead of with one `mremap`.
  - This happens only in tasks with no children to restore. A child that inherits a premapped VMA drops the pages it lacked with `MADV_DONTNEED`, and on a file mapping that would read the parent's data back instead of zeros.

## Dumping a restored process again (`--share-images-root`)

A process restored with `--share-pages` has private file mappings of the
dump's images, which the container cannot even see. With
`--share-images-root`, a dump treats each private mapping of a `pages-*.img`
under that directory as the anonymous memory it was:

- The VMA is dumped as `MAP_PRIVATE | MAP_ANONYMOUS`, with no file.
- A page copied on write (present, not a file page) or swapped is written.
- Any other page still reads the image's data. It is left as a hole in the
  parent (`--prev-images-dir`) only if the parent's pagemap for that process
  resolves the address to the same image file (by inode or path) at the same
  offset. Otherwise it is dumped. That covers a process forked after the
  restore, a reused pid, and a parent that is another dump.
- Without a stamp (below), soft-dirty is not trusted: a restore keys the
  parent's pages by pid alone. Other memory is then dumped in full.

### The restore stamp (`--share-stamp`)

Every dump with `--share-images-root` is named by a `share-id` file in its
directory, written by CRIU after a dump that leaves the tasks running, or by
the server for any dump it keeps. Hard links and archives keep it.

- **Restore:** after the tasks are caught and before they resume, a restore
  with `--share-stamp` resets every task's soft-dirty bits. It then writes
  the stamp: the restored dump's `share-id`, and each task's host pid, pid
  and start time.
- **Dump:** a dump whose parent has the stamp's `share-id` trusts soft-dirty
  for each task whose host pid, pid and start time match a stamp line. A
  process forked after the restore, or one that took a restored task's pid,
  never matches, so it is dumped as before. For a trusted task, a page not
  soft-dirty becomes a hole in the parent (CRIU still checks the parent has
  it). That covers copied memory and copied-on-write pages too.
- **After a dump that leaves the tasks running,** CRIU has reset their bits
  against that dump. It rewrites the stamp with the new dump's `share-id`.
  Every stamped dump removes the stamp first, so a failed one never leaves a
  stale stamp behind.

A dump thus holds only what changed since the restore, or since the last
dump that left the tasks running.

A dump then holds only the pages written since the restore. A restore of it
maps the pages that remain in the parent chain from the parent's images, so
dumps chain: a sandbox can be paused, forked and snapshotted, each time
building on the dump it was restored from.

## `MADV_DONTNEED` (`--share-pages-guard`)

On a private file mapping, `MADV_DONTNEED` drops the pages, and they read
the file again, not zeros as on anonymous memory. A program that frees
memory that way and counts on zeros afterwards (jemalloc's forced purge, some
GCs) would see the dump's data.

With `--share-pages-guard`, the restorer installs a seccomp filter on every
thread of each task with mapped memory, before the dumped filters are
restored. It makes `madvise` with `MADV_DONTNEED` or `MADV_DONTNEED_LOCKED`
fail with `EINVAL` when the address falls in one of the task's runs mapped
from the images. Memory read into the same VMA between runs is private and
zeroes as usual. Touching runs are merged.

Past 360 ranges, the closest runs are merged too, covering the private pages
between them. The restore log counts those pages. Refusing on them keeps
memory, which is the safe side.

The program sees the advice refused, and its memory stays as it was:

- jemalloc treats the extent as not purged;
- glibc and the Go runtime ignore the result.

`MADV_FREE` and `MADV_REMOVE` already fail on private file mappings.

Limits:

- A call that starts before a mapped run and runs into it is not caught.
- A task in seccomp strict mode gets no guard.
- The filter is x86-64 only.

The filter starts with a mark (`ja 0; ld #0x41454e56`). A dump leaves marked
filters out, so they don't pile up: each restore installs its own.

`scripts/tests/container-backend-sharedpages/uffd-compare.sh` compares these
modes with CRIU's userfaultfd restore (`--lazy-pages`), which gets
`MADV_DONTNEED` right by copying every page.

## Other semantics that change

- `/proc/<pid>/maps` shows the image file for shared regions.
- A process with a seccomp filter shows one more (`Seccomp_filters` in
  `/proc/<pid>/status`).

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

  It also runs a PID namespace through five generations of dump and
  `--share-pages` restore with `--share-images-root` and `--share-stamp`. It
  checks:
  - what each dump holds, copied memory included;
  - two dumps in a row that leave the tasks running;
  - a process forked after a restore, and one that takes a restored task's
    pid;
  - every page's contents;
  - the guard, including memory read between mapped runs.
- `sharedpages.sh` in the same directory runs it through the server.
