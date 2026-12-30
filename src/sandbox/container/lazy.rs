//! Dump levels fetched as they are read (`container.dump_lazy_fetch`).
//!
//! A launch of a chain-referenced snapshot on a node that lacks some of its
//! levels does not wait for them. It fetches each such level's small CRIU
//! images, and links its page images (`pages-*.img`, nearly all its bytes)
//! to read-only files of a FUSE mount the server serves. CRIU maps them as
//! it maps any dump (`--share-pages`), and the restore goes on. A read of a
//! range not here yet fetches it from the repository, at once; the rest
//! arrives in the background: first the pages the snapshot's processes had
//! read when it was taken (its hot set), then the snapshot's own level,
//! then everything else. Each fetched hot range is also read ahead through
//! its FUSE file, so it is in the page cache before the sandbox faults it.
//!
//! The kernel keeps one page cache per FUSE file, so every sandbox mapping
//! a level shares it, as with any dump. A level's bytes land in a sparse
//! file the size of its layer, with a map of the chunks that arrived. The
//! level, its files and its bytes go once no cached dump links it.
//!
//! A dump of a sandbox mapping such files names them, through the links,
//! as its parent's pages, as for any dump (images/criu/README.md); what
//! must outlive the server (a pause, a self-contained snapshot) gets the
//! files themselves instead of the links ([`LazyStore::materialize`]).

use std::collections::{BTreeMap, BinaryHeap, HashMap, VecDeque};
use std::ffi::OsStr;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use tracing::{info, warn};

use crate::snapshot::dump_layer::DumpLayerSource;
use crate::snapshot::{DumpLayerRef, HotRuns};

/// What arrives at once, and what the map of a level's bytes counts in.
const CHUNK: u64 = 1 << 20;
/// What one background job fetches at most, so several share a level.
const JOB: u64 = 8 << 20;
const PAGE: u64 = 4096;
/// Levels never change while they exist.
const TTL: Duration = Duration::from_secs(3600);
const ROOT_INO: u64 = 1;
/// Tests only: milliseconds added to every ranged read, standing in for the
/// network between nodes.
const DELAY_ENV: &str = "AENV_TEST_DUMP_RANGE_DELAY_MS";

/// What a ranged read of the (simulated) network adds; tests set it with
/// [`DELAY_ENV`].
pub(super) fn network_delay() -> Duration {
    std::env::var(DELAY_ENV)
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(Duration::ZERO, Duration::from_millis)
}

/// Whether `name` is a page image, which a lazy level serves from FUSE.
pub(super) fn is_page_image(name: &str) -> bool {
    name.starts_with("pages-")
}

/// The node's lazily fetched levels and the FUSE mount that serves them.
pub(super) struct LazyStore {
    mount: PathBuf,
    data: PathBuf,
    shared: Arc<Shared>,
    session: Mutex<Option<fuser::BackgroundSession>>,
    workers: usize,
    started: std::sync::Once,
}

struct Shared {
    tree: Mutex<Tree>,
    queue: Mutex<Queue>,
    queued: Condvar,
    demand_queue: Mutex<DemandQueue>,
    demand_queued: Condvar,
    runtime: tokio::runtime::Handle,
    delay: Duration,
    live_workers: AtomicUsize,
}

#[derive(Default)]
struct DemandQueue {
    jobs: VecDeque<DemandJob>,
    closed: bool,
}

struct DemandJob {
    level: Arc<LazyLevel>,
    from: u64,
    len: u64,
    reply: fuser::ReplyData,
}

#[derive(Default)]
struct Queue {
    jobs: BinaryHeap<Job>,
    seq: u64,
    closed: bool,
}

/// A background fetch of `[from, to)` of a level's archive; the lowest
/// priority, then the earliest, goes first.
struct Job {
    priority: u8,
    seq: u64,
    level: Weak<LazyLevel>,
    from: u64,
    to: u64,
    /// A hot range: read it ahead through this file, at this offset, too.
    warm: Option<(PathBuf, u64)>,
}

impl PartialEq for Job {
    fn eq(&self, other: &Self) -> bool {
        (self.priority, self.seq) == (other.priority, other.seq)
    }
}
impl Eq for Job {}
impl PartialOrd for Job {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Job {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // A max-heap: invert, so the lowest (priority, seq) is the top.
        (other.priority, other.seq).cmp(&(self.priority, self.seq))
    }
}

#[derive(Default)]
struct Tree {
    /// Levels by their digest's hex, while some cached dump links them.
    levels: HashMap<String, Weak<LazyLevel>>,
    /// The root's entries: a directory per level.
    root: BTreeMap<String, u64>,
    /// Each level directory's files.
    dirs: HashMap<u64, BTreeMap<String, u64>>,
    /// Each file: its level, where it is in the level's archive, its size.
    files: HashMap<u64, (Weak<LazyLevel>, u64, u64)>,
    next_ino: u64,
}

/// One level fetched as it is read.
pub(super) struct LazyLevel {
    hex: String,
    source: DumpLayerSource,
    data: File,
    data_path: PathBuf,
    /// The page images: (name, offset in the archive, size).
    files: Vec<(String, u64, u64)>,
    /// The part of the archive the page images take.
    start: u64,
    end: u64,
    chunks: Mutex<Chunks>,
    arrived: Condvar,
    demand: AtomicU64,
    prefetch: AtomicU64,
    since: Instant,
    shared: Weak<Shared>,
    dir_ino: u64,
    file_inos: Vec<u64>,
}

struct Chunks {
    present: Vec<bool>,
    busy: Vec<bool>,
    missing: usize,
}

impl LazyStore {
    pub(super) fn new(
        root: &Path,
        workers: usize,
        runtime: Option<tokio::runtime::Handle>,
    ) -> Result<Self> {
        let runtime = match runtime {
            Some(handle) => handle,
            None => {
                tokio::runtime::Handle::try_current().context("lazy dump levels need a runtime")?
            }
        };
        let delay = network_delay();
        let mount = root.join("lazy");
        Ok(Self {
            data: root.join("lazy-data"),
            shared: Arc::new(Shared {
                tree: Mutex::new(Tree {
                    next_ino: ROOT_INO + 1,
                    ..Tree::default()
                }),
                queue: Mutex::new(Queue::default()),
                queued: Condvar::new(),
                demand_queue: Mutex::new(DemandQueue::default()),
                demand_queued: Condvar::new(),
                runtime,
                delay,
                live_workers: AtomicUsize::new(0),
            }),
            mount,
            session: Mutex::new(None),
            workers: workers.max(1),
            started: std::sync::Once::new(),
        })
    }

    /// Mounts the FUSE file system and starts the background fetchers, once.
    fn start(&self) -> Result<()> {
        let mut session = self.session.lock().unwrap();
        if session.is_some() {
            return Ok(());
        }
        // One left by a server that did not unmount it.
        detach(&self.mount);
        std::fs::create_dir_all(&self.mount)
            .with_context(|| format!("create {}", self.mount.display()))?;
        std::fs::create_dir_all(&self.data)
            .with_context(|| format!("create {}", self.data.display()))?;
        let options = [
            fuser::MountOption::RO,
            fuser::MountOption::FSName("aenv-dump-levels".to_owned()),
            fuser::MountOption::AllowOther,
            fuser::MountOption::DefaultPermissions,
        ];
        let fs = Fs {
            shared: Arc::clone(&self.shared),
        };
        *session = Some(
            fuser::spawn_mount2(fs, &self.mount, &options).with_context(|| {
                format!("mount the lazy dump levels at {}", self.mount.display())
            })?,
        );
        self.start_workers();
        info!(mount = %self.mount.display(), workers = self.workers, "lazy dump levels mounted");
        Ok(())
    }

    fn start_workers(&self) {
        self.started.call_once(|| {
            for index in 0..self.workers {
                let shared = Arc::clone(&self.shared);
                shared.live_workers.fetch_add(1, Ordering::AcqRel);
                std::thread::Builder::new()
                    .name(format!("dump-fetch-{index}"))
                    .spawn(move || fetch_jobs(&shared))
                    .expect("spawn a dump fetcher");
            }
            // Dedicated OS threads for FUSE demand reads keep demand misses
            // off Tokio's blocking pool, avoiding nested `spawn_blocking`
            // starvation when `PosixFsBackend::read_blob_range` also uses
            // Tokio's blocking pool.
            let demand_workers = (self.workers.saturating_mul(2)).clamp(4, 16);
            for index in 0..demand_workers {
                let shared = Arc::clone(&self.shared);
                shared.live_workers.fetch_add(1, Ordering::AcqRel);
                std::thread::Builder::new()
                    .name(format!("dump-demand-{index}"))
                    .spawn(move || demand_jobs(&shared))
                    .expect("spawn a dump demand reader");
            }
        });
    }

    /// Where the page image `name` of level `hex` is served.
    pub(super) fn file_path(&self, hex: &str, name: &str) -> PathBuf {
        self.mount.join(hex).join(name)
    }

    /// The level of `layer`, served from now on; the one already served if
    /// another chain has it. `None` if the layer has no page images.
    /// Serves `layer`'s page images under `lazy/<name>`: launches of
    /// different share scopes get different names, files and page cache.
    pub(super) fn register(
        &self,
        layer: &DumpLayerRef,
        name: &str,
    ) -> Result<Option<Arc<LazyLevel>>> {
        let source = layer
            .lazy_source()
            .cloned()
            .context("a lazy dump level needs its source")?;
        let files: Vec<_> = layer
            .files
            .iter()
            .filter(|file| is_page_image(&file.name))
            .map(|file| (file.name.clone(), file.offset, file.size))
            .collect();
        if files.is_empty() {
            return Ok(None);
        }
        self.start()?;
        let hex = name.to_owned();
        let mut tree = self.shared.tree.lock().unwrap();
        if let Some(level) = tree.levels.get(&hex).and_then(Weak::upgrade) {
            return Ok(Some(level));
        }
        let start = files.iter().map(|f| f.1).min().unwrap_or(0);
        let end = files.iter().map(|f| f.1 + f.2).max().unwrap_or(0);
        let data_path = self.data.join(format!("{hex}.tar"));
        let data = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&data_path)
            .with_context(|| format!("create {}", data_path.display()))?;
        data.set_len(end)
            .with_context(|| format!("size {}", data_path.display()))?;
        let chunks = (end - start).div_ceil(CHUNK) as usize;
        let dir_ino = tree.next_ino;
        let file_inos: Vec<u64> = (0..files.len() as u64).map(|i| dir_ino + 1 + i).collect();
        tree.next_ino += 1 + files.len() as u64;
        let level = Arc::new(LazyLevel {
            hex: hex.clone(),
            source,
            data,
            data_path,
            files: files.clone(),
            start,
            end,
            chunks: Mutex::new(Chunks {
                present: vec![false; chunks],
                busy: vec![false; chunks],
                missing: chunks,
            }),
            arrived: Condvar::new(),
            demand: AtomicU64::new(0),
            prefetch: AtomicU64::new(0),
            since: Instant::now(),
            shared: Arc::downgrade(&self.shared),
            dir_ino,
            file_inos: file_inos.clone(),
        });
        let mut entries = BTreeMap::new();
        for ((name, offset, size), ino) in files.iter().zip(&file_inos) {
            entries.insert(name.clone(), *ino);
            tree.files
                .insert(*ino, (Arc::downgrade(&level), *offset, *size));
        }
        tree.dirs.insert(dir_ino, entries);
        tree.root.insert(hex.clone(), dir_ino);
        tree.levels.insert(hex.clone(), Arc::downgrade(&level));
        info!(
            level = %hex,
            page_images = files.len(),
            bytes = end - start,
            "lazy dump level served"
        );
        Ok(Some(level))
    }

    /// Queues the background fetch of `levels`, newly served for one chain:
    /// non-root delta levels first (`top`, then middle levels) so CRIU's
    /// synchronous restore reads do not stall behind root prefetching, then
    /// the hot ranges, then the rest (the lazily mapped root).
    pub(super) fn prefetch(
        &self,
        levels: &[(Arc<LazyLevel>, String)],
        hot: &[HotRuns],
        top_digest: &str,
        root_digest: Option<&str>,
    ) {
        let mut queue = self.shared.queue.lock().unwrap();
        let push = |queue: &mut Queue, job: Job| {
            queue.seq += 1;
            queue.jobs.push(Job {
                seq: queue.seq,
                ..job
            });
        };
        for (level, digest) in levels {
            for runs in hot.iter().filter(|runs| &runs.digest == digest) {
                let Some((_, offset, size)) =
                    level.files.iter().find(|(name, ..)| *name == runs.file)
                else {
                    continue;
                };
                let path = self.file_path(&level.hex, &runs.file);
                for (at, len) in hot_jobs(&runs.runs, *size) {
                    push(
                        &mut queue,
                        Job {
                            priority: 2,
                            seq: 0,
                            level: Arc::downgrade(level),
                            from: offset + at,
                            to: offset + at + len,
                            warm: Some((path.clone(), at)),
                        },
                    );
                }
            }
        }
        for (level, digest) in levels {
            let priority = if root_digest.is_some_and(|root| digest != root) {
                if digest == top_digest {
                    0
                } else {
                    1
                }
            } else {
                3
            };
            let mut at = level.start;
            while at < level.end {
                let to = (at + JOB).min(level.end);
                push(
                    &mut queue,
                    Job {
                        priority,
                        seq: 0,
                        level: Arc::downgrade(level),
                        from: at,
                        to,
                        warm: None,
                    },
                );
                at = to;
            }
        }
        drop(queue);
        self.shared.queued.notify_all();
    }

    /// Replaces each link under `dir` to a lazily fetched page image with
    /// the file itself, once its level has arrived: a dump that must
    /// outlive the server (a pause) or leave the node whole (a
    /// self-contained snapshot) cannot lean on this mount.
    pub(super) fn materialize(&self, dir: &Path) -> Result<usize> {
        let mount = std::fs::canonicalize(&self.mount).unwrap_or_else(|_| self.mount.clone());
        self.materialize_in(dir, &mount)
    }

    fn materialize_in(&self, dir: &Path, mount: &Path) -> Result<usize> {
        struct StagingFileGuard(Option<PathBuf>);
        impl Drop for StagingFileGuard {
            fn drop(&mut self) {
                if let Some(path) = self.0.take() {
                    let _ = std::fs::remove_file(path);
                }
            }
        }

        let mut replaced = 0;
        for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                replaced += self.materialize_in(&path, mount)?;
                continue;
            }
            if !kind.is_symlink() {
                continue;
            }
            let Ok(target) = std::fs::canonicalize(&path) else {
                bail!("{} links to nothing", path.display());
            };
            let Ok(rest) = target.strip_prefix(mount) else {
                continue;
            };
            let mut parts = rest.iter();
            let (Some(hex), Some(name)) = (parts.next(), parts.next()) else {
                bail!(
                    "{} links to {}, no lazy page image",
                    path.display(),
                    target.display()
                );
            };
            let (hex, name) = (hex.to_string_lossy(), name.to_string_lossy());
            let level = self
                .shared
                .tree
                .lock()
                .unwrap()
                .levels
                .get(hex.as_ref())
                .and_then(Weak::upgrade)
                .with_context(|| format!("lazy dump level {hex} is gone"))?;
            level.complete()?;
            let (_, offset, size) = level
                .files
                .iter()
                .find(|(file, ..)| *file == name)
                .with_context(|| format!("lazy dump level {hex} has no {name}"))?;
            let staging = path.with_extension("lazy-tmp");
            let mut staging_guard = StagingFileGuard(Some(staging.clone()));
            {
                let out = File::create(&staging)
                    .with_context(|| format!("create {}", staging.display()))?;
                let mut at = 0;
                let mut buf = vec![0u8; CHUNK as usize];
                while at < *size {
                    let len = (*size - at).min(CHUNK) as usize;
                    level.data.read_exact_at(&mut buf[..len], offset + at)?;
                    out.write_all_at(&buf[..len], at)?;
                    at += len as u64;
                }
                out.sync_data()?;
            }
            std::fs::rename(&staging, &path)
                .with_context(|| format!("replace {}", path.display()))?;
            staging_guard.0 = None;
            replaced += 1;
        }
        Ok(replaced)
    }

    /// The levels whose page images links under `dir` lead to, each once:
    /// a cached dump holding such links keeps them served while it exists.
    /// Reads the links only, not the files they lead to.
    pub(super) fn linked_levels(&self, dir: &Path) -> Result<Vec<Arc<LazyLevel>>> {
        let mount = std::fs::canonicalize(&self.mount).unwrap_or_else(|_| self.mount.clone());
        let dir =
            std::fs::canonicalize(dir).with_context(|| format!("resolve {}", dir.display()))?;
        let mut hexes = std::collections::BTreeSet::new();
        linked_hexes(&dir, &mount, &mut hexes)?;
        let tree = self.shared.tree.lock().unwrap();
        hexes
            .into_iter()
            .map(|hex| {
                tree.levels
                    .get(&hex)
                    .and_then(Weak::upgrade)
                    .with_context(|| format!("lazy dump level {hex} is gone"))
            })
            .collect()
    }
}

/// Adds to `hexes` the level of each link under `dir` (a resolved path)
/// that leads into `mount`.
fn linked_hexes(
    dir: &Path,
    mount: &Path,
    hexes: &mut std::collections::BTreeSet<String>,
) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            linked_hexes(&path, mount, hexes)?;
            continue;
        }
        if !kind.is_symlink() {
            continue;
        }
        let target =
            std::fs::read_link(&path).with_context(|| format!("read link {}", path.display()))?;
        let points = if target.is_relative() {
            super::chain::lexical(&dir.join(&target))
        } else {
            target
        };
        if let Some(hex) = points
            .strip_prefix(mount)
            .ok()
            .and_then(|rest| rest.iter().next())
        {
            hexes.insert(hex.to_string_lossy().into_owned());
        }
    }
    Ok(())
}

impl Drop for LazyStore {
    fn drop(&mut self) {
        {
            let mut queue = self.shared.queue.lock().unwrap();
            queue.closed = true;
            queue.jobs.clear();
        }
        self.shared.queued.notify_all();
        {
            let mut demand = self.shared.demand_queue.lock().unwrap();
            demand.closed = true;
            while let Some(job) = demand.jobs.pop_front() {
                job.reply.error(libc::EIO);
            }
        }
        self.shared.demand_queued.notify_all();
        // The session unmounts as it goes.
        self.session.lock().unwrap().take();
    }
}

/// Detaches a mount at `path`, if there is one.
pub(super) fn detach(path: &Path) {
    let _ = nix::mount::umount2(path, nix::mount::MntFlags::MNT_DETACH);
}

impl LazyLevel {
    /// Makes `[from, to)` of the archive present, fetching what is missing.
    fn ensure(&self, from: u64, to: u64, demand: bool) -> Result<()> {
        let (from, to) = (from.max(self.start), to.min(self.end));
        if from >= to {
            return Ok(());
        }
        let first = ((from - self.start) / CHUNK) as usize;
        let last = ((to - 1 - self.start) / CHUNK) as usize;
        let mut mine = Vec::new();
        {
            let mut chunks = self.chunks.lock().unwrap();
            for index in first..=last {
                while chunks.busy[index] && !chunks.present[index] {
                    chunks = self.arrived.wait(chunks).unwrap();
                }
                if !chunks.present[index] {
                    chunks.busy[index] = true;
                    mine.push(index);
                }
            }
        }
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for index in mine {
            match runs.last_mut() {
                Some((_, end)) if *end == index => *end += 1,
                _ => runs.push((index, index + 1)),
            }
        }
        let mut runs = runs.into_iter();
        while let Some((a, b)) = runs.next() {
            let at = self.start + a as u64 * CHUNK;
            let len = (b as u64 * CHUNK).min(self.end - self.start) - a as u64 * CHUNK;
            let fetched = self.fetch(at, len);
            let mut chunks = self.chunks.lock().unwrap();
            for index in a..b {
                chunks.busy[index] = false;
            }
            match fetched {
                Ok(()) => {
                    for index in a..b {
                        if !chunks.present[index] {
                            chunks.present[index] = true;
                            chunks.missing -= 1;
                        }
                    }
                    let counter = if demand { &self.demand } else { &self.prefetch };
                    counter.fetch_add(len, Ordering::Relaxed);
                    if chunks.missing == 0 {
                        info!(
                            level = %self.hex,
                            bytes = self.end - self.start,
                            demand_bytes = self.demand.load(Ordering::Relaxed),
                            prefetch_bytes = self.prefetch.load(Ordering::Relaxed),
                            elapsed_ms = self.since.elapsed().as_millis() as u64,
                            "lazy dump level fetched"
                        );
                    }
                    self.arrived.notify_all();
                }
                Err(err) => {
                    // Later disjoint runs were marked busy by this call,
                    // but never fetched. Release them so waiting reads retry.
                    for (start, end) in runs {
                        chunks.busy[start..end].fill(false);
                    }
                    self.arrived.notify_all();
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    fn fetch(&self, at: u64, len: u64) -> Result<()> {
        let shared = self.shared.upgrade().context("lazy dump levels are gone")?;
        if !shared.delay.is_zero() {
            std::thread::sleep(shared.delay);
        }
        let source = self.source.clone();
        let bytes = shared
            .runtime
            .block_on(async move { source.0.read(at, len).await })
            .with_context(|| format!("fetch {len} bytes at {at} of dump level {}", self.hex))?;
        anyhow::ensure!(
            bytes.len() as u64 == len,
            "dump level {} is short at {at}",
            self.hex
        );
        self.data
            .write_all_at(&bytes, at)
            .with_context(|| format!("write {}", self.data_path.display()))
    }

    /// Waits for the whole level, fetching what is left.
    fn complete(&self) -> Result<()> {
        self.ensure(self.start, self.end, false)
    }

    /// Bytes fetched so far.
    pub(super) fn fetched(&self) -> u64 {
        self.demand.load(Ordering::Relaxed) + self.prefetch.load(Ordering::Relaxed)
    }

    /// Bytes fetched for waiting reads so far.
    pub(super) fn demand(&self) -> u64 {
        self.demand.load(Ordering::Relaxed)
    }
}

impl Drop for LazyLevel {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            let mut tree = shared.tree.lock().unwrap();
            // Unless a newer level of the same layer has taken the name.
            let ours = tree
                .levels
                .get(&self.hex)
                .is_some_and(|level| level.upgrade().is_none());
            if ours {
                tree.levels.remove(&self.hex);
                tree.root.remove(&self.hex);
            }
            tree.dirs.remove(&self.dir_ino);
            for ino in &self.file_inos {
                tree.files.remove(ino);
            }
        }
        if let Err(err) = std::fs::remove_file(&self.data_path) {
            warn!(path = %self.data_path.display(), error = %err, "failed to remove a lazy dump level's bytes");
        }
        info!(level = %self.hex, "lazy dump level released");
    }
}

/// Dedicated OS worker servicing FUSE demand reads outside Tokio's blocking pool.
fn demand_jobs(shared: &Shared) {
    struct WorkerGuard<'a>(&'a AtomicUsize);
    impl Drop for WorkerGuard<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let _guard = WorkerGuard(&shared.live_workers);
    loop {
        let job = {
            let mut queue = shared.demand_queue.lock().unwrap();
            loop {
                if queue.closed {
                    return;
                }
                if let Some(job) = queue.jobs.pop_front() {
                    break job;
                }
                queue = shared.demand_queued.wait(queue).unwrap();
            }
        };
        let read = job
            .level
            .ensure(job.from, job.from + job.len, true)
            .and_then(|()| {
                let mut buf = vec![0u8; job.len as usize];
                job.level.data.read_exact_at(&mut buf, job.from)?;
                Ok(buf)
            });
        match read {
            Ok(buf) => job.reply.data(&buf),
            Err(err) => {
                warn!(
                    level = %job.level.hex,
                    error = %format_args!("{err:#}"),
                    "read of a lazy dump level failed"
                );
                job.reply.error(libc::EIO);
            }
        }
    }
}

/// A background fetcher: takes jobs, the most urgent first, until the store drops.
fn fetch_jobs(shared: &Shared) {
    struct WorkerGuard<'a>(&'a AtomicUsize);
    impl Drop for WorkerGuard<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let _guard = WorkerGuard(&shared.live_workers);
    loop {
        let job = {
            let mut queue = shared.queue.lock().unwrap();
            loop {
                if queue.closed {
                    return;
                }
                if let Some(job) = queue.jobs.pop() {
                    break job;
                }
                queue = shared.queued.wait(queue).unwrap();
            }
        };
        let Some(level) = job.level.upgrade() else {
            continue;
        };
        if let Err(err) = level.ensure(job.from, job.to, false) {
            warn!(level = %level.hex, error = %format_args!("{err:#}"), "background fetch of a dump level failed; reads fetch what they need");
            continue;
        }
        if let Some((path, at)) = job.warm {
            warm(&path, at, job.to - job.from);
        }
    }
}

/// Reads `[at, at + len)` of the FUSE file `path` ahead into its page cache.
/// The hot runs of one page image, `(page, count)`, as the byte ranges to
/// fetch first: sorted, clipped to the file's `size`, and merged where less
/// than a [`CHUNK`] apart (the store fetches whole chunks, so such a gap
/// costs at most the chunk it shares), up to [`JOB`] each. A hot set of
/// thousands of small runs becomes a few large ranged reads instead of a
/// read, and a network round trip, per run.
fn hot_jobs(runs: &[(u64, u64)], size: u64) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = runs
        .iter()
        .map(|&(page, count)| {
            let at = page.saturating_mul(PAGE).min(size);
            (at, at.saturating_add(count.saturating_mul(PAGE)).min(size))
        })
        .filter(|(from, to)| to > from)
        .collect();
    ranges.sort_unstable();
    let mut jobs: Vec<(u64, u64)> = Vec::new();
    for (from, to) in ranges {
        match jobs.last_mut() {
            Some((at, end)) if from <= *end + CHUNK && to - *at <= JOB => *end = (*end).max(to),
            _ => jobs.push((from, to)),
        }
    }
    jobs.into_iter().map(|(at, end)| (at, end - at)).collect()
}

fn warm(path: &Path, at: u64, len: u64) {
    use std::os::fd::AsRawFd;
    if let Ok(file) = File::open(path) {
        // SAFETY: the descriptor is this file's, open for the whole call.
        unsafe {
            libc::posix_fadvise(
                file.as_raw_fd(),
                at as libc::off_t,
                len as libc::off_t,
                libc::POSIX_FADV_WILLNEED,
            );
        }
    }
}

/// The FUSE file system: a directory per level, its page images in it.
struct Fs {
    shared: Arc<Shared>,
}

fn attr(ino: u64, size: u64, dir: bool) -> fuser::FileAttr {
    fuser::FileAttr {
        ino,
        size,
        blocks: size.div_ceil(512),
        atime: UNIX_EPOCH,
        mtime: UNIX_EPOCH,
        ctime: UNIX_EPOCH,
        crtime: UNIX_EPOCH,
        kind: if dir {
            fuser::FileType::Directory
        } else {
            fuser::FileType::RegularFile
        },
        perm: if dir { 0o555 } else { 0o444 },
        nlink: if dir { 2 } else { 1 },
        uid: 0,
        gid: 0,
        rdev: 0,
        blksize: PAGE as u32,
        flags: 0,
    }
}

impl Fs {
    fn lookup_attr(&self, ino: u64) -> Option<fuser::FileAttr> {
        let tree = self.shared.tree.lock().unwrap();
        if ino == ROOT_INO || tree.dirs.contains_key(&ino) {
            return Some(attr(ino, 0, true));
        }
        tree.files
            .get(&ino)
            .map(|(_, _, size)| attr(ino, *size, false))
    }
}

impl fuser::Filesystem for Fs {
    fn lookup(
        &mut self,
        _req: &fuser::Request<'_>,
        parent: u64,
        name: &OsStr,
        reply: fuser::ReplyEntry,
    ) {
        let name = name.to_string_lossy();
        let ino = {
            let tree = self.shared.tree.lock().unwrap();
            if parent == ROOT_INO {
                tree.root.get(name.as_ref()).copied()
            } else {
                tree.dirs
                    .get(&parent)
                    .and_then(|entries| entries.get(name.as_ref()).copied())
            }
        };
        match ino.and_then(|ino| self.lookup_attr(ino)) {
            Some(attr) => reply.entry(&TTL, &attr, 0),
            None => reply.error(libc::ENOENT),
        }
    }

    fn getattr(
        &mut self,
        _req: &fuser::Request<'_>,
        ino: u64,
        _fh: Option<u64>,
        reply: fuser::ReplyAttr,
    ) {
        match self.lookup_attr(ino) {
            Some(attr) => reply.attr(&TTL, &attr),
            None => reply.error(libc::ENOENT),
        }
    }

    fn open(&mut self, _req: &fuser::Request<'_>, ino: u64, flags: i32, reply: fuser::ReplyOpen) {
        if flags & libc::O_ACCMODE != libc::O_RDONLY {
            reply.error(libc::EROFS);
            return;
        }
        if self.shared.tree.lock().unwrap().files.contains_key(&ino) {
            // The file never changes: keep its page cache across opens.
            reply.opened(0, fuser::consts::FOPEN_KEEP_CACHE);
        } else {
            reply.error(libc::ENOENT);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn read(
        &mut self,
        _req: &fuser::Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: fuser::ReplyData,
    ) {
        let found = self.shared.tree.lock().unwrap().files.get(&ino).cloned();
        let Some((level, at, file_size)) = found else {
            reply.error(libc::ENOENT);
            return;
        };
        let Some(level) = level.upgrade() else {
            reply.error(libc::ENOENT);
            return;
        };
        let offset = offset.max(0) as u64;
        let len = u64::from(size).min(file_size.saturating_sub(offset));
        let from = at + offset;
        let mut queue = self.shared.demand_queue.lock().unwrap();
        if queue.closed {
            reply.error(libc::EIO);
            return;
        }
        queue.jobs.push_back(DemandJob {
            level,
            from,
            len,
            reply,
        });
        drop(queue);
        self.shared.demand_queued.notify_one();
    }

    fn readdir(
        &mut self,
        _req: &fuser::Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: fuser::ReplyDirectory,
    ) {
        let entries: Vec<(u64, fuser::FileType, String)> = {
            let tree = self.shared.tree.lock().unwrap();
            if ino == ROOT_INO {
                tree.root
                    .iter()
                    .map(|(name, ino)| (*ino, fuser::FileType::Directory, name.clone()))
                    .collect()
            } else if let Some(files) = tree.dirs.get(&ino) {
                files
                    .iter()
                    .map(|(name, ino)| (*ino, fuser::FileType::RegularFile, name.clone()))
                    .collect()
            } else {
                reply.error(libc::ENOENT);
                return;
            }
        };
        for (index, (ino, kind, name)) in
            entries.into_iter().enumerate().skip(offset.max(0) as usize)
        {
            if reply.add(ino, (index + 1) as i64, kind, name) {
                break;
            }
        }
        reply.ok();
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::snapshot::DumpLayerBinding;

    struct Bytes(Vec<u8>, AtomicU64);

    #[async_trait::async_trait]
    impl crate::snapshot::dump_layer::LayerRangeReader for Bytes {
        async fn read(&self, offset: u64, len: u64) -> Result<Vec<u8>> {
            self.1.fetch_add(1, Ordering::Relaxed);
            Ok(self.0[offset as usize..(offset + len) as usize].to_vec())
        }
    }

    fn layer(bytes: Vec<u8>, files: &[(&str, u64, u64)]) -> (DumpLayerRef, Arc<Bytes>) {
        let source = Arc::new(Bytes(bytes, AtomicU64::new(0)));
        let layer = DumpLayerRef {
            digest: "sha256:abc".into(),
            bytes: source.0.len() as u64,
            files: files
                .iter()
                .map(|(name, offset, size)| crate::snapshot::DumpLayerFile {
                    name: (*name).into(),
                    offset: *offset,
                    size: *size,
                })
                .collect(),
            binding: Some(DumpLayerBinding::LazyRange(DumpLayerSource(source.clone()))),
            ..DumpLayerRef::default()
        };
        (layer, source)
    }

    /// A level of 3 MiB of page images after 1 KiB of other files, served
    /// without a mount.
    pub(in super::super) fn unmounted_test_level(root: &Path) -> Result<Arc<LazyLevel>> {
        let store = LazyStore::new(root, 1, None)?;
        let (layer, _) = layer(vec![0u8; 8192], &[("pages-1.img", 0, 8192)]);
        Ok(served(&store, &layer))
    }

    fn served(store: &LazyStore, layer: &DumpLayerRef) -> Arc<LazyLevel> {
        let mut tree = store.shared.tree.lock().unwrap();
        let files: Vec<_> = layer
            .files
            .iter()
            .filter(|f| is_page_image(&f.name))
            .map(|f| (f.name.clone(), f.offset, f.size))
            .collect();
        let start = files[0].1;
        let end = files.iter().map(|f| f.1 + f.2).max().unwrap();
        std::fs::create_dir_all(&store.data).unwrap();
        let hex = layer.hex();
        let data_path = store.data.join(format!("{hex}.tar"));
        let data = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&data_path)
            .unwrap();
        data.set_len(end).unwrap();
        let chunks = (end - start).div_ceil(CHUNK) as usize;
        let dir_ino = tree.next_ino;
        let file_inos = (dir_ino + 1..dir_ino + 1 + files.len() as u64).collect();
        tree.next_ino += 1 + files.len() as u64;
        let level = Arc::new(LazyLevel {
            hex: hex.into(),
            source: layer.lazy_source().cloned().unwrap(),
            data,
            data_path,
            files,
            start,
            end,
            chunks: Mutex::new(Chunks {
                present: vec![false; chunks],
                busy: vec![false; chunks],
                missing: chunks,
            }),
            arrived: Condvar::new(),
            demand: AtomicU64::new(0),
            prefetch: AtomicU64::new(0),
            since: Instant::now(),
            shared: Arc::downgrade(&store.shared),
            dir_ino,
            file_inos,
        });
        tree.levels.insert(hex.into(), Arc::downgrade(&level));
        level
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_read_fetches_only_the_chunks_it_needs() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = LazyStore::new(temp.path(), 1, None)?;
        let bytes: Vec<u8> = (0..(1024 + (3 << 20))).map(|i| (i % 251) as u8).collect();
        let (layer, source) = layer(
            bytes.clone(),
            &[("core-1.img", 0, 1024), ("pages-1.img", 1024, 3 << 20)],
        );
        let level = served(&store, &layer);
        let level2 = Arc::clone(&level);
        tokio::task::spawn_blocking(move || level2.ensure(1024 + 10, 1024 + 20, true)).await??;
        assert_eq!(source.1.load(Ordering::Relaxed), 1);
        assert_eq!(level.fetched(), CHUNK);
        let mut got = vec![0u8; 10];
        level.data.read_exact_at(&mut got, 1024 + 10)?;
        assert_eq!(got, bytes[1024 + 10..1024 + 20]);
        // The whole level: the two chunks left, in one read.
        let level2 = Arc::clone(&level);
        tokio::task::spawn_blocking(move || level2.complete()).await??;
        assert_eq!(source.1.load(Ordering::Relaxed), 2);
        assert_eq!(level.fetched(), 3 << 20);
        let mut all = vec![0u8; 3 << 20];
        level.data.read_exact_at(&mut all, 1024)?;
        assert_eq!(all, bytes[1024..]);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lazy_fetch_error_releases_all_claimed_runs() -> Result<()> {
        use std::sync::atomic::AtomicBool;

        struct FailFirstRange {
            bytes: Arc<Bytes>,
            offset: u64,
            failed: AtomicBool,
        }

        #[async_trait::async_trait]
        impl crate::snapshot::dump_layer::LayerRangeReader for FailFirstRange {
            async fn read(&self, offset: u64, len: u64) -> Result<Vec<u8>> {
                if offset == self.offset && !self.failed.swap(true, Ordering::Relaxed) {
                    bail!("injected ranged read error");
                }
                crate::snapshot::dump_layer::LayerRangeReader::read(&*self.bytes, offset, len).await
            }
        }

        let temp = tempfile::tempdir()?;
        let store = LazyStore::new(temp.path(), 1, None)?;
        let (mut layer, bytes) = self::layer(
            vec![17; 3 * CHUNK as usize],
            &[("pages-1.img", 0, 3 * CHUNK)],
        );
        layer.binding = Some(DumpLayerBinding::LazyRange(DumpLayerSource(Arc::new(
            FailFirstRange {
                bytes,
                offset: 0,
                failed: AtomicBool::new(false),
            },
        ))));
        let level = served(&store, &layer);
        tokio::task::spawn_blocking(move || -> Result<()> {
            // Keep the middle chunk cached so a full fetch claims two
            // disjoint runs on either side.
            level.ensure(CHUNK, 2 * CHUNK, false)?;
            assert!(level.complete().is_err());
            {
                let chunks = level.chunks.lock().unwrap();
                assert_eq!(chunks.busy, vec![false; 3]);
                assert_eq!(chunks.present, vec![false, true, false]);
            }
            level.complete()?;
            assert_eq!(level.fetched(), 3 * CHUNK);
            Ok(())
        })
        .await??;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn deltas_precede_hot_ranges_and_the_root() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = LazyStore::new(temp.path(), 1, None)?;
        let (layer, _) = layer(
            vec![0; 1024 + (20 << 20)],
            &[("pages-1.img", 1024, 20 << 20)],
        );
        let level = served(&store, &layer);
        let hot = [HotRuns {
            digest: "sha256:abc".into(),
            file: "pages-1.img".into(),
            runs: vec![(2560, 16)],
        }];
        store.prefetch(
            &[(Arc::clone(&level), "sha256:abc".into())],
            &hot,
            "sha256:abc",
            None,
        );
        let mut queue = store.shared.queue.lock().unwrap();
        let first = queue.jobs.pop().unwrap();
        assert_eq!((first.priority, first.from), (2, 1024 + 2560 * PAGE));
        assert!(first.warm.is_some());
        let next = queue.jobs.pop().unwrap();
        assert_eq!((next.priority, next.from, next.to), (3, 1024, 1024 + JOB));
        assert_eq!(queue.jobs.len(), 2);
        queue.jobs.clear();
        drop(queue);
        let (mut top_layer, _) =
            self::layer(vec![0; 1024 + (2 << 20)], &[("pages-1.img", 1024, 2 << 20)]);
        top_layer.digest = "sha256:def".into();
        let top_level = served(&store, &top_layer);
        assert_ne!(level.data_path, top_level.data_path);
        store.prefetch(
            &[
                (Arc::clone(&top_level), "sha256:def".into()),
                (Arc::clone(&level), "sha256:abc".into()),
            ],
            &hot,
            "sha256:def",
            Some("sha256:abc"),
        );
        let mut queue = store.shared.queue.lock().unwrap();
        let first = queue.jobs.pop().unwrap();
        assert_eq!(
            (first.priority, first.from, first.to),
            (0, 1024, 1024 + (2 << 20))
        );
        assert!(first.warm.is_none());
        let second = queue.jobs.pop().unwrap();
        assert_eq!((second.priority, second.from), (2, 1024 + 2560 * PAGE));
        assert!(second.warm.is_some());
        Ok(())
    }

    #[test]
    fn hot_runs_coalesce_into_few_large_jobs() {
        // A page in every 16 over 64 MiB: 1024 runs, one 64 KiB apart.
        let runs: Vec<(u64, u64)> = (0..1024).map(|i| (i * 16, 1)).collect();
        let jobs = hot_jobs(&runs, 64 << 20);
        assert_eq!(jobs.len(), 8, "{jobs:?}");
        assert!(jobs.iter().all(|&(_, len)| len <= JOB));
        assert_eq!(jobs[0].0, 0);
        // Runs farther apart than a chunk stay apart; unsorted input and
        // runs past the end of the file are handled.
        let jobs = hot_jobs(&[(1024, 4), (0, 2), (1 << 30, 1)], 16 << 20);
        assert_eq!(jobs, vec![(0, 2 * PAGE), (1024 * PAGE, 4 * PAGE)]);
        let jobs = hot_jobs(&[(0, 2), (200, 2)], 16 << 20);
        assert_eq!(jobs, vec![(0, 202 * PAGE)]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_released_level_takes_its_bytes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = LazyStore::new(temp.path(), 1, None)?;
        let (layer, _) = layer(vec![1; 4096 * 3], &[("pages-1.img", 4096, 8192)]);
        let level = served(&store, &layer);
        let data = level.data_path.clone();
        assert!(data.exists());
        drop(level);
        assert!(!data.exists());
        assert!(store.shared.tree.lock().unwrap().levels.is_empty());
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dropping_store_stops_background_fetch_workers() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = LazyStore::new(temp.path(), 2, None)?;
        store.start_workers();
        assert_eq!(store.shared.live_workers.load(Ordering::Acquire), 6);
        let weak_shared = Arc::downgrade(&store.shared);
        drop(store);
        let deadline = Instant::now() + Duration::from_secs(2);
        while weak_shared.upgrade().is_some() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            weak_shared.upgrade().is_none(),
            "dump-fetch worker threads kept Shared alive after LazyStore dropped"
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn explicit_node_runtime_survives_ephemeral_caller_runtime_shutdown() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let node_handle = tokio::runtime::Handle::current();
        let bytes: Vec<u8> = (0..8192).map(|i| (i % 251) as u8).collect();
        let (layer, _) = layer(bytes.clone(), &[("pages-1.img", 0, 8192)]);

        // Initialize the LazyStore from a throwaway current-thread runtime (mirroring
        // TemplateBuildRunner), then drop that runtime before performing reads.
        let temp_path = temp.path().to_path_buf();
        let store = std::thread::spawn(move || -> Result<LazyStore> {
            let ephemeral = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            ephemeral.block_on(async move { LazyStore::new(&temp_path, 1, Some(node_handle)) })
        })
        .join()
        .unwrap()?;

        let level = served(&store, &layer);
        let level2 = Arc::clone(&level);
        std::thread::spawn(move || level2.ensure(0, 8192, true))
            .join()
            .unwrap()?;
        let mut got = vec![0u8; 8192];
        level.data.read_exact_at(&mut got, 0)?;
        assert_eq!(got, bytes);
        Ok(())
    }

    /// Needs root and /dev/fuse: `cargo test -- --ignored lazy::tests::served`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn served_files_read_as_criu_reads_them() -> Result<()> {
        use std::os::fd::AsRawFd;
        let temp = tempfile::tempdir()?;
        let store = Arc::new(LazyStore::new(temp.path(), 2, None)?);
        let bytes: Vec<u8> = (0..(512 + (2 << 20))).map(|i| (i % 253) as u8).collect();
        let (layer, _) = layer(bytes.clone(), &[("pages-1.img", 512, 2 << 20)]);
        let level = store.register(&layer, layer.hex())?.expect("a level");
        let path = store.file_path("abc", "pages-1.img");
        let read = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
            let file = File::open(&path)?;
            let mut a = vec![0u8; 4096];
            let mut b = vec![0u8; 4096];
            let iov = [
                libc::iovec {
                    iov_base: a.as_mut_ptr().cast(),
                    iov_len: 4096,
                },
                libc::iovec {
                    iov_base: b.as_mut_ptr().cast(),
                    iov_len: 4096,
                },
            ];
            // SAFETY: two buffers this closure owns.
            let n = unsafe { libc::preadv(file.as_raw_fd(), iov.as_ptr(), 2, 0) };
            anyhow::ensure!(
                n == 8192,
                "preadv: {n} ({})",
                std::io::Error::last_os_error()
            );
            a.extend_from_slice(&b);
            Ok(a)
        })
        .await??;
        assert_eq!(read, bytes[512..512 + 8192]);
        drop(level);
        Ok(())
    }
}
