//! The pages of a dump chain a sandbox's processes have read: its hot set.
//!
//! A sandbox whose memory maps its dump (`container.shared_pages`) reads a
//! page of a level's page image by faulting it in; until written, the page
//! stays the file's. So the present, file-backed pages of the mappings of
//! page images are what it has read. A snapshot records them, by layer, so
//! a node that fetches the snapshot's levels lazily fetches these first
//! ([`super::lazy`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::snapshot::HotRuns;

const PAGE: u64 = 4096;
/// pagemap: the page is present.
const PM_PRESENT: u64 = 1 << 63;
/// pagemap: the page is a file page (or shared anonymous memory).
const PM_FILE: u64 = 1 << 61;
/// Runs recorded at most; the rest arrives with the background fetch.
const MAX_RUNS: usize = 16384;
/// pagemap entries read at once.
const BATCH: u64 = 1 << 16;

/// The hot set of the processes in the cgroup `cgroup_dir` (and below),
/// over the page images under `dump_root`. `digest_of` names the layer of
/// a level directory, if it has one.
pub(super) fn collect(
    cgroup_dir: &Path,
    dump_root: &Path,
    digest_of: impl Fn(&Path) -> Option<String>,
) -> Vec<HotRuns> {
    let mut pages: BTreeMap<(String, String), BTreeSet<u64>> = BTreeMap::new();
    let mut pids = Vec::new();
    cgroup_pids(cgroup_dir, &mut pids);
    let root = std::fs::canonicalize(dump_root).unwrap_or_else(|_| dump_root.to_path_buf());
    for pid in pids {
        let Ok(maps) = std::fs::read_to_string(format!("/proc/{pid}/maps")) else {
            continue;
        };
        let Ok(pagemap) = File::open(format!("/proc/{pid}/pagemap")) else {
            continue;
        };
        for vma in maps.lines().filter_map(|line| image_vma(line, &root)) {
            let Some(digest) = vma.path.parent().and_then(&digest_of) else {
                continue;
            };
            let file = vma
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let set = pages.entry((digest, file)).or_default();
            read_present(&pagemap, &vma, vma.offset / PAGE, set);
        }
    }
    hot_runs(pages)
}

fn hot_runs(pages: BTreeMap<(String, String), BTreeSet<u64>>) -> Vec<HotRuns> {
    let mut out = Vec::new();
    let mut total = 0;
    for ((digest, file), set) in pages {
        let runs = runs_of(&set);
        if runs.is_empty() {
            continue;
        }
        let room = MAX_RUNS.saturating_sub(total);
        if room == 0 {
            break;
        }
        total += runs.len().min(room);
        out.push(HotRuns {
            digest,
            file,
            runs: runs.into_iter().take(room).collect(),
        });
    }
    out
}

/// Process-private hot pages, indexed as CRIU sees them in the sandbox's
/// PID namespace (the first child of the namespace of this procfs mount).
pub(super) type VirtualPages = BTreeMap<u32, BTreeSet<u64>>;

/// Capture the virtual identity while the processes are still frozen.
pub(super) fn collect_virtual(cgroup_dir: &Path, dump_root: &Path) -> VirtualPages {
    let mut pids = Vec::new();
    cgroup_pids(cgroup_dir, &mut pids);
    let root = std::fs::canonicalize(dump_root).unwrap_or_else(|_| dump_root.to_path_buf());
    let mut hot = VirtualPages::new();
    for pid in pids {
        let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
            continue;
        };
        let Some(virtual_pid) = status
            .lines()
            .find_map(|line| line.strip_prefix("NStgid:"))
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse().ok())
        else {
            continue;
        };
        let Ok(maps) = std::fs::read_to_string(format!("/proc/{pid}/maps")) else {
            continue;
        };
        let Ok(pagemap) = File::open(format!("/proc/{pid}/pagemap")) else {
            continue;
        };
        let pages = hot.entry(virtual_pid).or_default();
        for vma in maps.lines().filter_map(|line| image_vma(line, &root)) {
            read_present(&pagemap, &vma, vma.start / PAGE, pages);
        }
    }
    hot.retain(|_, pages| !pages.is_empty());
    hot
}

// CRIU's pagemap image has two magic words and a sequence of
// little-endian length-prefixed protobuf messages (images/pagemap.proto).
const PAGEMAP_HEADER: [u8; 8] = [0x19, 0x43, 0x56, 0x54, 0x25, 0x40, 0x08, 0x56];
const PE_PARENT: u32 = 1;
const PE_PRESENT: u32 = 4;

#[derive(prost::Message)]
struct PagemapHead {
    #[prost(uint32, required, tag = "1")]
    pages_id: u32,
}

#[derive(prost::Message)]
struct PagemapEntry {
    #[prost(uint64, required, tag = "1")]
    vaddr: u64,
    #[prost(uint32, required, tag = "2")]
    nr_pages: u32,
    #[prost(bool, optional, tag = "3")]
    in_parent: Option<bool>,
    #[prost(uint32, optional, tag = "4")]
    flags: Option<u32>,
}

fn decode_record<M: prost::Message + Default>(data: &mut &[u8]) -> anyhow::Result<M> {
    let (size, rest) = data
        .split_first_chunk::<4>()
        .context("short CRIU record header")?;
    let size = u32::from_le_bytes(*size) as usize;
    let (record, remaining) = rest.split_at_checked(size).context("short CRIU record")?;
    *data = remaining;
    Ok(M::decode(record)?)
}

/// Resolve from the snapshot's top level down. Only an explicit parent
/// entry inherits a VA. A local page claims it before any older level.
pub(super) fn remap(
    dump: &Path,
    layers: &[crate::snapshot::DumpLayerRef],
    mut hot: VirtualPages,
) -> anyhow::Result<Vec<HotRuns>> {
    let dirs = super::chain::levels(dump);
    anyhow::ensure!(
        dirs.len() == layers.len(),
        "dump chain changed during hot set recording"
    );
    let mut pages = BTreeMap::new();
    for (dir, layer) in dirs.iter().zip(layers.iter().rev()) {
        let mut inherited = VirtualPages::new();
        for (pid, hot) in hot {
            let path = dir.join(format!("pagemap-{pid}.img"));
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
            };
            let mut data = bytes
                .strip_prefix(&PAGEMAP_HEADER)
                .context("unknown CRIU pagemap header")?;
            let head: PagemapHead = decode_record(&mut data)?;
            let file = format!("pages-{}.img", head.pages_id);
            let mut file_page = 0;
            let mut next = BTreeSet::new();
            while !data.is_empty() {
                let entry: PagemapEntry = decode_record(&mut data)?;
                let first = entry.vaddr / PAGE;
                let count = u64::from(entry.nr_pages);
                let flags = entry.flags.unwrap_or(PE_PRESENT);
                let in_parent = entry.in_parent == Some(true) || flags & PE_PARENT != 0;
                if in_parent {
                    next.extend(hot.range(first..first + count).copied());
                } else if flags & PE_PRESENT != 0 {
                    let matching = hot
                        .range(first..first + count)
                        .map(|page| file_page + page - first);
                    let mut matching = matching.peekable();
                    if matching.peek().is_some() {
                        pages
                            .entry((layer.digest.clone(), file.clone()))
                            .or_insert_with(BTreeSet::new)
                            .extend(matching);
                    }
                    file_page += count;
                }
            }
            if !next.is_empty() {
                inherited.insert(pid, next);
            }
        }
        if inherited.is_empty() {
            break;
        }
        hot = inherited;
    }
    Ok(hot_runs(pages))
}

fn cgroup_pids(dir: &Path, pids: &mut Vec<u32>) {
    if let Ok(procs) = std::fs::read_to_string(dir.join("cgroup.procs")) {
        pids.extend(
            procs
                .lines()
                .filter_map(|line| line.trim().parse::<u32>().ok()),
        );
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                cgroup_pids(&entry.path(), pids);
            }
        }
    }
}

/// A private mapping of a page image.
#[derive(Debug, PartialEq, Eq)]
struct ImageVma {
    start: u64,
    end: u64,
    /// The file offset of `start`.
    offset: u64,
    path: PathBuf,
}

/// The mapping in a `/proc/<pid>/maps` line, if it is a private mapping of
/// a page image under `root`.
fn image_vma(line: &str, root: &Path) -> Option<ImageVma> {
    let mut fields = line.split_whitespace();
    let range = fields.next()?;
    let perms = fields.next()?;
    let offset = fields.next()?;
    let _dev = fields.next()?;
    let _inode = fields.next()?;
    let path: String = fields.collect::<Vec<_>>().join(" ");
    if !perms.ends_with('p') || !path.starts_with('/') || path.ends_with(" (deleted)") {
        return None;
    }
    let path = PathBuf::from(path);
    if !path.starts_with(root)
        || !path
            .file_name()
            .is_some_and(|name| super::lazy::is_page_image(&name.to_string_lossy()))
    {
        return None;
    }
    let (start, end) = range.split_once('-')?;
    Some(ImageVma {
        start: u64::from_str_radix(start, 16).ok()?,
        end: u64::from_str_radix(end, 16).ok()?,
        offset: u64::from_str_radix(offset, 16).ok()?,
        path,
    })
}

/// Adds to `set` the file pages of `vma` that are present.
fn read_present(pagemap: &File, vma: &ImageVma, base: u64, set: &mut BTreeSet<u64>) {
    let first = vma.start / PAGE;
    let count = (vma.end - vma.start) / PAGE;
    let mut done = 0;
    while done < count {
        let n = (count - done).min(BATCH);
        let mut buf = vec![0u8; (n * 8) as usize];
        if pagemap.read_exact_at(&mut buf, (first + done) * 8).is_err() {
            return;
        }
        for (i, entry) in buf.as_chunks::<8>().0.iter().enumerate() {
            let entry = u64::from_le_bytes(*entry);
            if entry & PM_PRESENT != 0 && entry & PM_FILE != 0 {
                set.insert(base + done + i as u64);
            }
        }
        done += n;
    }
}

/// `(first, count)` runs of the pages in `set`.
fn runs_of(set: &BTreeSet<u64>) -> Vec<(u64, u64)> {
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for &page in set {
        match runs.last_mut() {
            Some((first, count)) if *first + *count == page => *count += 1,
            _ => runs.push((page, 1)),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaps_hot_pages_to_the_new_root_and_the_overriding_layer() -> anyhow::Result<()> {
        fn record(image: &mut Vec<u8>, value: impl prost::Message) {
            image.extend((value.encoded_len() as u32).to_le_bytes());
            value.encode(image).unwrap();
        }
        fn image(path: &Path, id: u32, entries: &[(u64, u32, u32)]) -> anyhow::Result<()> {
            let mut image = PAGEMAP_HEADER.to_vec();
            record(&mut image, PagemapHead { pages_id: id });
            for &(page, nr_pages, flags) in entries {
                record(
                    &mut image,
                    PagemapEntry {
                        vaddr: page * PAGE,
                        nr_pages,
                        flags: Some(flags),
                        in_parent: None,
                    },
                );
            }
            std::fs::write(path.join("pagemap-12.img"), image)?;
            Ok(())
        }

        let dir = tempfile::tempdir()?;
        let root = dir.path().join("parent");
        std::fs::create_dir(&root)?;
        image(&root, 98, &[(1, 3, PE_PRESENT), (10, 4, PE_PRESENT)])?;
        image(
            dir.path(),
            7,
            &[(10, 1, PE_PARENT), (11, 2, PE_PRESENT), (13, 1, PE_PARENT)],
        )?;
        let layers = [
            crate::snapshot::DumpLayerRef {
                digest: "new-root".into(),
                ..Default::default()
            },
            crate::snapshot::DumpLayerRef {
                digest: "top".into(),
                ..Default::default()
            },
        ];
        let hot = BTreeMap::from([(12, BTreeSet::from([1, 10, 11, 13]))]);
        let runs = remap(dir.path(), &layers, hot)?;
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].digest, "new-root");
        assert_eq!(runs[0].file, "pages-98.img");
        assert_eq!(runs[0].runs, [(3, 1), (6, 1)]);
        assert_eq!(runs[1].digest, "top");
        assert_eq!(runs[1].file, "pages-7.img");
        assert_eq!(runs[1].runs, [(0, 1)]);
        Ok(())
    }

    #[test]
    fn only_private_mappings_of_page_images_under_the_root_count() {
        let root = Path::new("/state/dumps");
        let vma = image_vma(
            "7f0000000000-7f0000004000 r--p 00002000 00:2f 1234   /state/dumps/chain-a/.parent/pages-3.img",
            root,
        );
        assert_eq!(
            vma,
            Some(ImageVma {
                start: 0x7f0000000000,
                end: 0x7f0000004000,
                offset: 0x2000,
                path: "/state/dumps/chain-a/.parent/pages-3.img".into(),
            })
        );
        for line in [
            "7f0000000000-7f0000004000 r--s 00000000 00:2f 1 /state/dumps/a/pages-1.img",
            "7f0000000000-7f0000004000 r--p 00000000 00:2f 1 /state/dumps/a/core-1.img",
            "7f0000000000-7f0000004000 r--p 00000000 00:2f 1 /usr/lib/pages-1.img",
            "7f0000000000-7f0000004000 r--p 00000000 00:2f 1 /state/dumps/a/pages-1.img (deleted)",
            "7f0000000000-7f0000004000 rw-p 00000000 00:00 0 ",
        ] {
            assert_eq!(image_vma(line, root), None, "{line}");
        }
    }

    #[test]
    fn pages_make_runs() {
        let set: BTreeSet<u64> = [1, 2, 3, 7, 9, 10].into_iter().collect();
        assert_eq!(runs_of(&set), [(1, 3), (7, 1), (9, 2)]);
    }

    #[test]
    fn a_process_that_read_a_mapped_image_has_those_pages_hot() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let level = temp.path().join("level");
        std::fs::create_dir_all(&level)?;
        let image = level.join("pages-1.img");
        std::fs::write(&image, vec![5u8; 16 * PAGE as usize])?;
        let file = File::open(&image)?;
        // SAFETY: a private read-only mapping of a file this test owns.
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                (16 * PAGE) as usize,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                std::os::fd::AsRawFd::as_raw_fd(&file),
                0,
            )
        };
        assert_ne!(map, libc::MAP_FAILED);
        // Read pages 2 and 3 only.
        let bytes = map as *const u8;
        // SAFETY: inside the mapping.
        unsafe {
            std::ptr::read_volatile(bytes.add(2 * PAGE as usize));
            std::ptr::read_volatile(bytes.add(3 * PAGE as usize));
        }
        let maps = std::fs::read_to_string("/proc/self/maps")?;
        let root = std::fs::canonicalize(temp.path())?;
        let vma = maps
            .lines()
            .find_map(|line| image_vma(line, &root))
            .expect("the mapping");
        let mut set = BTreeSet::new();
        read_present(
            &File::open("/proc/self/pagemap")?,
            &vma,
            vma.offset / PAGE,
            &mut set,
        );
        // SAFETY: the mapping made above.
        unsafe { libc::munmap(map, (16 * PAGE) as usize) };
        assert!(set.contains(&2) && set.contains(&3), "{set:?}");
        Ok(())
    }
}
