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

`patches/0003-config-network-lock-rpc.patch` fixes a crash in CRIU 4.1.1:
over RPC (`criu swrk`, as runc and crun run CRIU) options from a config
file are parsed with no `argv`, and a `network-lock` line made the check
that warns it is ignored on restore read `argv[optind]`. Every dump and
restore then died with SIGSEGV (runc reports `read unixpacket: EOF`). It
also adds `criu check --feature network_lock_rpc_config`, which succeeds
on a CRIU with the fix. The container backend writes `network-lock skip`
into every bundle's CRIU options (`container.criu_network_lock`) only when
that check passes.

`patches/0004-share-pages-map-chain-root.patch` changes how a restore maps a
dump with parents (the premapped path below): each run the chain's root dump
holds as one range is mapped from the root's image, and only the pages a
later dump of the chain holds are read over it, so each is copied on write.
Without it, a run was mapped only if one image held all of it. A sandbox
paused many times, writing a few pages each time, has a dirty page every few
dozen pages by the fourth pause. Nearly every run then fell below the
mapping threshold and was read: about 75% of 1 GiB per resume, about 110 ms
more per pause. With it, a resume copies what the chain wrote.
Without patch 0009, a root on FUSE (a level the server fetches lazily) is not mapped that way:
the copy-on-write of each page read over it would first fetch the page it
replaces. There only ranges one image holds are mapped, as before.
In `shared_pages_discard = "reread"` mode, `MADV_DONTNEED` on such a page
reads the root's older copy back (the guard refuses it by default).
`--no-share-root-map` (`no-share-root-map` in a config file) turns the
mapping from the root off: a restore maps only ranges one image holds, as
before the patch. It is there to measure what the mapping saves
(`container.shared_pages_root_map = false`).

`patches/0005-merge-images.patch` adds `criu merge-images -D DIR`. DIR holds
only a `parent` link to a dump. It writes the same dump into DIR with no
parents:
- each pagemap has the newest copy of every page from the chain;
- the other images, `share-id` included, are hard linked;
- the link is removed last.

`criu check --feature merge_images` tells a CRIU that has it. The container
backend uses it to merge a running sandbox's chain in the background
(`container.dump_flatten_depth`).
With `--keep-root`, a run of pages whose newest copy is the chain root's
is written as an in-parent entry instead, and the caller links DIR/parent
to that root: the merge copies only what the levels above the root wrote,
and sandboxes restored from the root keep sharing its pages
(`merge_images_keep_root`; `container.dump_flatten_keep_root_max_pct`).

`patches/0006-share-pages-guard-merge-smallest-gaps.patch`: the guard's
ranges are collected, sorted and joined across the smallest gaps first when
there are more than it holds (360), instead of merging each new run into
the closest range whatever the gap.

`patches/0007-share-pages-fill-small-holes.patch` adds
`--share-fill-holes <pages>` (default 8, 0 off): with `--share-images-root`,
a dump without a parent writes a hole of up to that many pages between
dumped pages of a private anonymous VMA as zeros, so allocators that leave
a few pages of each block untouched (size classes) still give runs long
enough to map.

`patches/0008-share-pages-join-anonymous-vmas.patch`: a restore with
`--share-pages` joins adjacent private anonymous VMAs alike in every
respect (in a task without children, outside copy-on-write pairs), so runs
cross the boundaries an earlier restore's mappings left; a runtime that
replaces refused `MADV_DONTNEED` ranges with `mmap(MAP_FIXED)`, as Go does,
otherwise splits its heap into pieces too small to map.

`patches/0009-share-pages-lazy-root-map.patch`: a chain root on FUSE (a
lazily fetched level) is mapped too (`--no-share-lazy-root-map` turns it
off); each run of pages a later dump holds is read into anonymous memory
punched over the root's mapping, so the restore fetches none of the root.

`patches/0010-share-pages-sort-runs.patch`: `share_map_range` keeps each
task's `share_runs` sorted by address and `share_run_cut` cuts arbitrary
overlaps across them, so out-of-order parent ranges or punched holes never
leave unsorted runs for the restorer's split-VMA `mremap` loop.

`patches/0011-share-pages-guard-syscall-first.patch` checks the syscall
number first so only the madvise path needs the architecture check.

`patches/0012-share-pages-map-upper-runs.patch`: over a chain root mapped
by 0004, a run of at least `--share-upper-map-min-pages` (default 64)
pages whose newest copy a later dump holds is mapped `MAP_PRIVATE` from
that dump's image too, with `--share-upper-map` (off by default), instead
of read over the root's pages, each of which is a copy-on-write fault.
This is what a merge that keeps the root (`merge-images --keep-root`)
leaves to copy at every restore. The root's run is cut around it, so the
restorer moves the pieces and the guard covers both. Shorter runs are
still read: each mapped run splits the root's VMA in three, and past 4096
in a task the rest are read too. Neither a lazily fetched root nor an
image on FUSE is mapped this way. Every restore with `--share-pages` also
logs one warning-level line, so it is there at `-v2` without the per-read
lines: `share-pages: pid P priv content N us: mapped …, overlaid … in runs
1:…/… 2-15:…/… 16-63:…/… 64+:…/… (runs/pages), upper mapped … in … runs,
read …`, the time spent restoring private memory and how long the runs
read over the root were.

`patches/0013-batch-resolved-page-extents.patch` lets the restore queue a
read directly on the local image it found when resolving a run over the
mapped root. This avoids walking the parent chain twice. Lazy roots keep
the existing read path.

Both kinds of `merge-images` now collect up to 256 present pages in the
existing buffer before writing them in output order. Consecutive reads from
one layer can share a `preadv` even when other layers supply the intervening
pages. With `--keep-root`, pages left in the root still take no buffer space.
An unexpected EOF fails the merge and leaves its parent link in place.
Merging rejects `--auto-dedup` because it can punch holes in input images
that other sandboxes still use.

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
fail with `EINVAL` when the requested range overlaps a run mapped from an
image. This includes pages copied over a mapped root. Anonymous gaps between
runs still zero as usual. Touching runs are merged.

Past 360 ranges, the closest runs are merged too, covering the private pages
between them. The restore log counts those pages. Refusing on them keeps
memory, which is the safe side.

The program sees the advice refused, and its memory stays as it was:

- jemalloc treats the extent as not purged;
- glibc and the Go runtime ignore the result.

`MADV_FREE` and `MADV_REMOVE` already fail on private file mappings.

Limits:

- For lengths of 4 GiB or more the guard conservatively checks every run
  after the start address.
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
images/criu/build.sh /var/tmp/aenv-criu-shared
```

This clones CRIU `v4.1.1`, applies the patches and builds in a throwaway
`debian:trixie` container. It leaves `OUT/criu`, which links against the same
Debian trixie libraries as the packaged `criu`, so it runs in the dev
container, not on the host. `CRIU_VERSION` and `CRIU_BUILD_IMAGE` override the
version and the build image.

Linux 6.16 and later return `EOPNOTSUPP` for `SO_PASSCRED` and `SO_PASSSEC`
on socket families that do not support these options. CRIU 4.1.1 can fail
the dump as a result. For CRIU 4.1.1, build with the
[upstream socket option fix](https://github.com/checkpoint-restore/criu/commit/4b73985955ecc01604d8ed1247605a5875042e4c)
by setting `CRIU_LINUX_616_COMPAT=1`:

```bash
CRIU_LINUX_616_COMPAT=1 images/criu/build.sh /state/criu-linux-616
```

Point `container.criu_path` at the resulting binary, or pass it via `--criu`
to [the three-profile benchmark](../../scripts/benchmark/oci/README.md).
Keep the compatibility build in its own output directory so the original
binary stays available for baseline runs.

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
  - the guard with root mapping on and off, including pages read over the root.
- Run `python3 scripts/tests/container-backend-sharedpages/criu-merge.py`
  with the same `SHARED_CRIU` and capabilities to check both merge modes
  on synthetic images. It verifies page contents and ordering across batches,
  short reads, truncated inputs and rejection of `--auto-dedup`.
- `sharedpages.sh` in the same directory runs it through the server.
