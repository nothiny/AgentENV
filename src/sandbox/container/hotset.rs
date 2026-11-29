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
            read_present(&pagemap, &vma, set);
        }
    }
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
    if !perms.ends_with('p') || !path.starts_with('/') {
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
fn read_present(pagemap: &File, vma: &ImageVma, set: &mut BTreeSet<u64>) {
    let first = vma.start / PAGE;
    let count = (vma.end - vma.start) / PAGE;
    let base = vma.offset / PAGE;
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
        read_present(&File::open("/proc/self/pagemap")?, &vma, &mut set);
        // SAFETY: the mapping made above.
        unsafe { libc::munmap(map, (16 * PAGE) as usize) };
        assert!(set.contains(&2) && set.contains(&3), "{set:?}");
        Ok(())
    }
}
