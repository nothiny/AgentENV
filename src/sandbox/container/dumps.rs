//! What restores on one node share: a bound on how many run at once, and
//! the snapshot dumps they restore from, unpacked once.
//!
//! Each restore reads its whole dump and fills its memory from it. Launched
//! without a bound, a batch of them mostly contends: at 32 at once, each
//! unpacking its own copy of a 1 GiB dump, the node spends its time
//! throttled on writeback of files that are deleted right after. So
//! restores take a permit of the node's [`NodeRestores::gate`] until the
//! runtime reports their container running, and launches from one snapshot
//! share one unpacked dump in the [`DumpCache`]: CRIU only reads the images
//! (its logs go to each sandbox's own work path), as the children of one full
//! fork already share their capture.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};
use tracing::{info, warn};

use super::chain::MergeKind;
use crate::cfg::ContainerConfig;

/// The node's restore bound and dump cache.
pub(super) struct NodeRestores {
    /// One permit per restore preparing or restoring.
    pub gate: Arc<Semaphore>,
    /// How many permits the gate has.
    pub concurrency: usize,
    pub dumps: Arc<DumpCache>,
    /// Merges of sandboxes' dump chains ([`DumpCache::flatten`]). They
    /// outlive the sandbox that started them: a pause ends it, and the
    /// sandbox resumed from the pause's dump builds on the merge.
    merges: Mutex<Merges>,
    merges_kept: usize,
    merge_gate: Arc<Semaphore>,
    full_merge_gate: Arc<Semaphore>,
}

/// Completed and running merges keyed by the dump's scoped `share-id`.
#[derive(Default)]
struct Merges {
    done: Vec<(u64, String, DumpLease)>,
    running: Vec<String>,
    count: u64,
}

impl NodeRestores {
    pub(super) fn new(config: &ContainerConfig, dump_root: PathBuf) -> Arc<Self> {
        let concurrency = config.restore_concurrency;
        let dump_capacity = config.dump_cache_mb.saturating_mul(1 << 20);
        Arc::new(Self {
            gate: Arc::new(Semaphore::new(concurrency)),
            concurrency,
            dumps: Arc::new(DumpCache::new(dump_root, dump_capacity)),
            merges: Mutex::new(Merges::default()),
            merges_kept: config.dump_merges_kept,
            merge_gate: Arc::new(Semaphore::new(config.dump_merge_concurrency)),
            full_merge_gate: Arc::new(Semaphore::new(1)),
        })
    }

    /// A full merge must wait for its own turn first, leaving the other
    /// slots available to merges that only write the upper levels.
    async fn merge_permits(
        &self,
        kind: MergeKind,
    ) -> (OwnedSemaphorePermit, Option<OwnedSemaphorePermit>) {
        // Both gates are private and never closed.
        let full = if kind == MergeKind::Full {
            Some(
                Arc::clone(&self.full_merge_gate)
                    .acquire_owned()
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let slot = Arc::clone(&self.merge_gate).acquire_owned().await.unwrap();
        (slot, full)
    }

    /// Keep the source leased while queued. Wait outside the blocking pool,
    /// then let the worker hold both the input and permits until CRIU exits.
    pub(super) async fn merge(
        &self,
        criu: PathBuf,
        source: DumpLease,
        kind: MergeKind,
    ) -> Result<(DumpLease, Duration)> {
        let queued = Instant::now();
        let permits = self.merge_permits(kind).await;
        let waited = queued.elapsed();
        let merged = tokio::task::spawn_blocking(move || {
            let _permits = permits;
            source.cache.flatten(&criu, source.path(), kind)
        })
        .await
        .context("dump chain merge task failed")??;
        Ok((merged, waited))
    }

    /// The newest merge of a dump among the levels of a chain, by their
    /// names (top first): the level's index, the merge's number (a later
    /// merge has a larger one) and a lease on it.
    pub(super) fn merge_of(&self, names: &[Option<String>]) -> Option<(usize, u64, DumpLease)> {
        let merges = self.merges.lock().unwrap();
        names.iter().enumerate().find_map(|(index, name)| {
            let name = name.as_deref()?;
            merges
                .done
                .iter()
                .rev()
                .find(|(_, merged, _)| merged == name)
                .map(|(number, _, lease)| (index, *number, lease.hold()))
        })
    }

    /// Claims the merge of the chain whose levels have these names (top
    /// first): false if a merge of it, or of a chain below it, is running,
    /// whose result the chain can build on once written.
    pub(super) fn begin_merge(&self, names: &[Option<String>]) -> bool {
        let Some(Some(top)) = names.first() else {
            return false;
        };
        let mut merges = self.merges.lock().unwrap();
        if names
            .iter()
            .flatten()
            .any(|name| merges.running.contains(name))
        {
            return false;
        }
        merges.running.push(top.clone());
        true
    }

    /// Ends the merge [`Self::begin_merge`] claimed for the chain whose
    /// levels have these names, keeping what it wrote. Merges of dumps in
    /// that chain are dropped: the new one holds their pages, under a later
    /// name. Past the retention limit, the oldest goes too.
    pub(super) fn end_merge(&self, names: &[Option<String>], merged: Option<DumpLease>) -> u64 {
        let Some(Some(top)) = names.first() else {
            return 0;
        };
        let (number, dropped) = {
            let mut merges = self.merges.lock().unwrap();
            merges.running.retain(|name| name != top);
            let Some(lease) = merged else {
                return 0;
            };
            let (kept, mut dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut merges.done)
                .into_iter()
                .partition(|(_, name, _)| !names.iter().flatten().any(|level| level == name));
            merges.done = kept;
            merges.count += 1;
            let number = merges.count;
            merges.done.push((number, top.clone(), lease));
            let excess = merges.done.len().saturating_sub(self.merges_kept);
            dropped.extend(merges.done.drain(..excess));
            (number, dropped)
        };
        // Released outside the lock: dropping a lease may evict its files.
        drop(dropped);
        number
    }
}

/// How a launch got its unpacked dump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DumpSource {
    /// It was unpacked already.
    Hit,
    /// This launch unpacked it.
    Miss,
    /// Another launch was unpacking it, and this one waited.
    Shared,
}

impl DumpSource {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Miss => "miss",
            Self::Shared => "shared",
        }
    }
}

/// Snapshot dumps unpacked on this node, one directory each, kept while a
/// launch restores from them and afterwards as space allows.
pub(super) struct DumpCache {
    root: PathBuf,
    /// Bytes of idle dumps to keep; dumps in use are never removed.
    capacity: u64,
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    /// Levels fetched as they are read, once a launch needs one.
    lazy: Mutex<Option<Arc<super::lazy::LazyStore>>>,
}

struct Entry {
    /// The unpacked directory and its size, once unpacked. A failed unpack
    /// leaves it empty for the next launch to retry.
    dump: OnceCell<(PathBuf, u64)>,
    usage: Mutex<Usage>,
    /// Made by [`DumpCache::link`] for one sandbox: removed once idle.
    linked: bool,
    /// The lazily fetched levels its files link to, served while it is.
    pins: std::sync::OnceLock<Vec<Arc<super::lazy::LazyLevel>>>,
}

struct Usage {
    holders: usize,
    last_used: Instant,
}

/// A launch's hold on an unpacked dump: it is not removed while held.
pub(super) struct DumpLease {
    cache: Arc<DumpCache>,
    entry: Arc<Entry>,
    path: PathBuf,
    source: DumpSource,
    /// What its lazily fetched levels had when it was taken.
    lazy_base: u64,
    lazy_demand_base: u64,
}

impl DumpLease {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn source(&self) -> DumpSource {
        self.source
    }

    /// Bytes of the lazily fetched levels it links to fetched since it was
    /// taken.
    pub(super) fn lazy_fetched(&self) -> u64 {
        self.lazy_total().saturating_sub(self.lazy_base)
    }

    /// Bytes of the lazily fetched levels it links to fetched for waiting
    /// reads since it was taken.
    pub(super) fn lazy_demand(&self) -> u64 {
        self.lazy_demand_total()
            .saturating_sub(self.lazy_demand_base)
    }

    fn lazy_total(&self) -> u64 {
        self.entry
            .pins
            .get()
            .map_or(0, |levels| levels.iter().map(|level| level.fetched()).sum())
    }

    fn lazy_demand_total(&self) -> u64 {
        self.entry
            .pins
            .get()
            .map_or(0, |levels| levels.iter().map(|level| level.demand()).sum())
    }

    /// Another lease on the same dump.
    pub(super) fn hold(&self) -> DumpLease {
        self.entry.usage.lock().unwrap().holders += 1;
        DumpLease {
            cache: Arc::clone(&self.cache),
            entry: Arc::clone(&self.entry),
            path: self.path.clone(),
            source: self.source,
            lazy_base: self.lazy_base,
            lazy_demand_base: self.lazy_demand_base,
        }
    }

    /// Whether some level of its chain is fetched as it is read: merging
    /// such a chain would fetch all of it.
    pub(super) fn has_lazy_levels(&self) -> bool {
        self.entry
            .pins
            .get()
            .is_some_and(|levels| !levels.is_empty())
    }

    /// Counts its lazily fetched bytes from now.
    fn counted_from_now(mut self) -> Self {
        self.lazy_base = self.lazy_total();
        self.lazy_demand_base = self.lazy_demand_total();
        self
    }
}

impl Drop for DumpLease {
    fn drop(&mut self) {
        {
            let mut usage = self.entry.usage.lock().unwrap();
            usage.holders -= 1;
            usage.last_used = Instant::now();
        }
        self.cache.evict();
    }
}

/// Removes the entry's hold if acquiring fails before a lease exists.
struct Hold<'a>(&'a Entry);

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        self.0.usage.lock().unwrap().holders -= 1;
    }
}

impl DumpCache {
    pub(super) fn new(root: PathBuf, capacity: u64) -> Self {
        Self {
            root,
            capacity,
            entries: Mutex::new(HashMap::new()),
            lazy: Mutex::new(None),
        }
    }

    /// The node's lazily fetched levels, set up on first use.
    fn lazy(&self) -> Result<Arc<super::lazy::LazyStore>> {
        let mut lazy = self.lazy.lock().unwrap();
        if let Some(store) = lazy.as_ref() {
            return Ok(Arc::clone(store));
        }
        let workers = crate::cfg::ConfigManager::global_config()
            .container
            .dump_lazy_fetch_concurrency;
        let store = Arc::new(super::lazy::LazyStore::new(&self.root, workers)?);
        *lazy = Some(Arc::clone(&store));
        Ok(store)
    }

    /// The lazily fetched levels links in the dump at `dir` lead to; none
    /// if this node fetches nothing lazily.
    fn linked_levels(&self, dir: &Path) -> Result<Vec<Arc<super::lazy::LazyLevel>>> {
        match self.lazy.lock().unwrap().clone() {
            Some(store) => store.linked_levels(dir),
            None => Ok(Vec::new()),
        }
    }

    /// Makes the dump at `dir` stand without this node's lazily fetched
    /// levels: links to their page images become the files, once fetched.
    pub(super) async fn materialize_lazy(&self, dir: &Path) -> Result<()> {
        let Some(store) = self.lazy.lock().unwrap().clone() else {
            return Ok(());
        };
        let dir = dir.to_path_buf();
        let started = Instant::now();
        let replaced = tokio::task::spawn_blocking(move || store.materialize(&dir))
            .await
            .context("join lazy level materialization")??;
        if replaced > 0 {
            info!(
                files = replaced,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "lazily fetched page images copied into a dump"
            );
        }
        Ok(())
    }

    /// The dump of snapshot `key`, unpacked from `archive` unless it is
    /// already. Concurrent launches of one snapshot unpack it once.
    pub(super) async fn acquire(self: &Arc<Self>, key: &str, archive: &Path) -> Result<DumpLease> {
        check_key(key)?;
        self.lease(key, false, || self.unpack(key, archive, true))
            .await
    }

    /// The dump `key` if this node has it, unpacked or kept from its
    /// capture.
    pub(super) fn existing(self: &Arc<Self>, key: &str) -> Option<DumpLease> {
        let entries = self.entries.lock().unwrap();
        let entry = entries.get(key)?;
        let (path, _) = entry.dump.get()?;
        entry.usage.lock().unwrap().holders += 1;
        Some(DumpLease {
            cache: Arc::clone(self),
            entry: Arc::clone(entry),
            path: path.clone(),
            source: DumpSource::Hit,
            lazy_base: 0,
            lazy_demand_base: 0,
        })
    }

    /// The dump whose chain is `layers`, the full dump first, each fetched
    /// to its `path`. Each level is unpacked once on this node, as an entry
    /// of its own that every chain with it shares; the lease is on a
    /// self-contained dump of hard links to them, so launches of every
    /// snapshot of one lineage share their files and page cache.
    ///
    /// With a `scope`, the chain and its levels are entries of that scope
    /// only (see [`scoped`]).
    pub(super) async fn acquire_chain(
        self: &Arc<Self>,
        layers: &[crate::snapshot::DumpLayerRef],
        hot: &[crate::snapshot::HotRuns],
        scope: Option<&str>,
    ) -> Result<DumpLease> {
        let top = layers.last().context("a chain has at least one level")?;
        let key = scoped(scope, &format!("chain-{}", top.hex()));
        check_key(&key)?;
        if let Some(lease) = self.existing(&key) {
            return Ok(lease.counted_from_now());
        }
        let mut levels = Vec::with_capacity(layers.len());
        let mut source = DumpSource::Hit;
        let mut pins = Vec::new();
        let mut served = Vec::new();
        for layer in layers.iter().rev() {
            let level = scoped(scope, &format!("layer-{}", layer.hex()));
            check_key(&level)?;
            let lease = if layer.source.is_some() {
                let store = self.lazy()?;
                let new = Mutex::new(None);
                let lease = self
                    .lease(&level, false, || async {
                        let (dir, bytes, lazy) =
                            self.fetch_lazy(&level, layer, &store, scope).await?;
                        *new.lock().unwrap() = lazy;
                        Ok((dir, bytes))
                    })
                    .await?;
                if let Some(lazy) = new.into_inner().unwrap() {
                    let _ = lease.entry.pins.set(vec![Arc::clone(&lazy)]);
                    served.push((lazy, layer.digest.clone()));
                }
                lease
            } else {
                let archive = layer
                    .path
                    .as_deref()
                    .with_context(|| format!("dump layer {} was not fetched", layer.digest))?;
                self.lease(&level, false, || async {
                    let unpacked = self.unpack(&level, archive, false).await?;
                    record_layer(&unpacked.0, layer)?;
                    Ok(unpacked)
                })
                .await?
            };
            if lease.source() == DumpSource::Miss {
                source = DumpSource::Miss;
            }
            pins.extend(lease.entry.pins.get().cloned().unwrap_or_default());
            levels.push(lease);
        }
        if !served.is_empty() {
            let config = &crate::cfg::ConfigManager::global_config().container;
            let root_layer = &layers[0];
            let mut matched_runs = 0;
            let mut non_lazy_runs = 0;
            let mut dropped_runs = 0;
            for file_runs in hot {
                let Some((layer, file)) = layers
                    .iter()
                    .find(|layer| layer.digest == file_runs.digest)
                    .and_then(|layer| {
                        layer
                            .files
                            .iter()
                            .find(|file| file.name == file_runs.file)
                            .map(|file| (layer, file))
                    })
                else {
                    dropped_runs += file_runs.runs.len();
                    continue;
                };
                for &(first, count) in &file_runs.runs {
                    if count == 0 || first.saturating_add(count) > file.size / 4096 {
                        dropped_runs += 1;
                    } else if layer.digest == root_layer.digest && layer.source.is_some() {
                        matched_runs += 1;
                    } else {
                        non_lazy_runs += 1;
                    }
                }
            }
            info!(
                dump = %top.digest,
                hot_enabled = config.dump_lazy_hotset,
                matched_runs,
                non_lazy_runs,
                dropped_runs,
                "lazy dump hot runs classified"
            );
            let mapped_hot;
            let hot = if !config.dump_lazy_hotset {
                &[][..]
            } else if config.dump_lazy_hotset_remap {
                mapped_hot = hot
                    .iter()
                    .filter(|entry| entry.digest == root_layer.digest)
                    .cloned()
                    .collect::<Vec<_>>();
                &mapped_hot
            } else {
                hot
            };
            let root = (layers.len() > 1).then(|| root_layer.hex());
            self.lazy()?.prefetch(&served, hot, top.hex(), root);
        }
        let mut lease = self
            .lease(&key, true, || async {
                let started = Instant::now();
                let dir = self.root.join(&key);
                let staging = self
                    .root
                    .join(format!("{key}.tmp-{}", uuid::Uuid::now_v7().simple()));
                remove_dir(&dir)?;
                let paths: Vec<&Path> = levels.iter().map(DumpLease::path).collect();
                let assembled = super::chain::assemble(&paths, &staging).and_then(|()| {
                    std::fs::rename(&staging, &dir)
                        .with_context(|| format!("move {} to {}", staging.display(), dir.display()))
                });
                if let Err(err) = assembled {
                    if let Err(cleanup) = remove_dir(&staging) {
                        warn!(dump = %staging.display(), error = %format_args!("{cleanup:#}"), "failed to remove a partly assembled dump");
                    }
                    return Err(err.context("assemble the dump chain"));
                }
                info!(
                    dump = key,
                    levels = paths.len(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "dump chain assembled"
                );
                // Its bytes are its levels': it takes no room of its own.
                Ok((dir, 0))
            })
            .await?;
        // Its links lead to these levels: they are served while it exists.
        let _ = lease.entry.pins.set(pins);
        lease.source = source;
        Ok(lease.counted_from_now())
    }

    /// Makes the level `key` of `layer` with what a restore reads first:
    /// its small images, fetched, and links to its page images, served as
    /// they are read ([`super::lazy`]). Returns its directory, its size and
    /// the level served, if it has page images.
    async fn fetch_lazy(
        &self,
        key: &str,
        layer: &crate::snapshot::DumpLayerRef,
        store: &super::lazy::LazyStore,
        scope: Option<&str>,
    ) -> Result<(PathBuf, u64, Option<Arc<super::lazy::LazyLevel>>)> {
        let started = Instant::now();
        let source = layer
            .source
            .clone()
            .context("a lazy level needs its source")?;
        let served = scoped(scope, layer.hex());
        let lazy = store.register(layer, &served)?;
        let dir = self.root.join(key);
        let staging = self
            .root
            .join(format!("{key}.tmp-{}", uuid::Uuid::now_v7().simple()));
        remove_dir(&dir)?;
        std::fs::create_dir_all(&staging)
            .with_context(|| format!("create {}", staging.display()))?;
        let mut files = layer.files.clone();
        files.sort_by_key(|file| file.offset);
        // Runs of small images, each one ranged read.
        let mut fetched = 0u64;
        let mut groups: Vec<Vec<&crate::snapshot::DumpLayerFile>> = Vec::new();
        let mut open = false;
        for file in &files {
            if lazy.is_some() && super::lazy::is_page_image(&file.name) {
                // Relative: CRIU opens it from the images' directory, in the
                // restored container's mount namespace.
                let link = staging.join(&file.name);
                let target = super::chain::relative(&dir, &store.file_path(&served, &file.name))?;
                std::os::unix::fs::symlink(&target, &link)
                    .with_context(|| format!("link {}", link.display()))?;
                open = false;
                continue;
            }
            if !open {
                groups.push(Vec::new());
                open = true;
            }
            groups.last_mut().unwrap().push(file);
        }
        for group in groups {
            let (first, last) = (group[0], group[group.len() - 1]);
            let len = last.offset + last.size - first.offset;
            tokio::time::sleep(super::lazy::network_delay()).await;
            let bytes = source
                .0
                .read(first.offset, len)
                .await
                .with_context(|| format!("fetch the images of dump layer {}", layer.digest))?;
            anyhow::ensure!(
                bytes.len() as u64 == len,
                "dump layer {} is short",
                layer.digest
            );
            fetched += len;
            for file in group {
                let at = (file.offset - first.offset) as usize;
                let path = staging.join(&file.name);
                std::fs::write(&path, &bytes[at..at + file.size as usize])
                    .with_context(|| format!("write {}", path.display()))?;
            }
        }
        std::fs::rename(&staging, &dir)
            .with_context(|| format!("move {} to {}", staging.display(), dir.display()))?;
        record_layer(&dir, layer)?;
        info!(
            level = key,
            lazy = lazy.is_some(),
            fetched_bytes = fetched,
            layer_bytes = layer.bytes,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "dump level images fetched"
        );
        Ok((dir, layer.bytes, lazy))
    }

    /// A lease on entry `key`, made by `init` unless it exists. Concurrent
    /// callers wait for one `init`.
    async fn lease<F, Fut>(self: &Arc<Self>, key: &str, linked: bool, init: F) -> Result<DumpLease>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(PathBuf, u64)>>,
    {
        let entry = {
            let mut entries = self.entries.lock().unwrap();
            let entry = Arc::clone(entries.entry(key.to_owned()).or_insert_with(|| {
                Arc::new(Entry {
                    dump: OnceCell::new(),
                    usage: Mutex::new(Usage {
                        holders: 0,
                        last_used: Instant::now(),
                    }),
                    linked,
                    pins: std::sync::OnceLock::new(),
                })
            }));
            // Under the map's lock, so eviction never sees it idle.
            entry.usage.lock().unwrap().holders += 1;
            entry
        };
        let hold = Hold(&entry);
        let mut source = if entry.dump.initialized() {
            DumpSource::Hit
        } else {
            DumpSource::Shared
        };
        let made = entry
            .dump
            .get_or_try_init(|| {
                source = DumpSource::Miss;
                init()
            })
            .await;
        let path = match made {
            Ok((path, _)) => path.clone(),
            Err(err) => return Err(err),
        };
        std::mem::forget(hold);
        let lease = DumpLease {
            cache: Arc::clone(self),
            entry,
            path,
            source,
            lazy_base: 0,
            lazy_demand_base: 0,
        };
        if source == DumpSource::Miss {
            self.evict();
        }
        Ok(lease)
    }

    /// Unpacks `archive` as entry `key`; `name` gives a dump without a
    /// [`SHARE_ID`] one (a level of a chain keeps exactly its own files).
    async fn unpack(&self, key: &str, archive: &Path, name: bool) -> Result<(PathBuf, u64)> {
        let started = Instant::now();
        let size = std::fs::metadata(archive)
            .with_context(|| format!("read {}", archive.display()))?
            .len();
        let dir = self.root.join(key);
        let staging = self
            .root
            .join(format!("{key}.tmp-{}", uuid::Uuid::now_v7().simple()));
        // A dump left by an earlier entry whose removal failed.
        remove_dir(&dir)?;
        if let Err(err) = super::snapshot::unpack(archive.to_path_buf(), staging.clone()).await {
            if let Err(cleanup) = remove_dir(&staging) {
                warn!(dump = %staging.display(), error = %format_args!("{cleanup:#}"), "failed to remove a partly unpacked dump");
            }
            return Err(err);
        }
        if name {
            ensure_share_id(&staging)?;
        }
        std::fs::rename(&staging, &dir)
            .with_context(|| format!("move {} to {}", staging.display(), dir.display()))?;
        let bytes = super::snapshot::dir_bytes(&dir)?;
        info!(
            snapshot = key,
            archive_bytes = size,
            bytes,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "snapshot dump unpacked"
        );
        Ok((dir, bytes))
    }

    /// Takes the unpacked dump `dir` (moved, on the same file system) as
    /// the dump of `key`, unused until a launch acquires it.
    pub(super) fn adopt(&self, key: &str, dir: &Path) -> Result<()> {
        check_key(key)?;
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("create {}", self.root.display()))?;
        let target = self.root.join(key);
        remove_dir(&target)?;
        ensure_share_id(dir)?;
        // Its links to lazily fetched pages: kept served, and re-aimed for
        // the depth it moves to.
        let pins = self.linked_levels(dir)?;
        let root = std::fs::canonicalize(&self.root)
            .with_context(|| format!("resolve {}", self.root.display()))?;
        super::chain::reaim_links(dir, &root.join(key))?;
        std::fs::rename(dir, &target)
            .with_context(|| format!("move {} to {}", dir.display(), target.display()))?;
        let bytes = super::snapshot::dir_bytes(&target)?;
        let entry = Arc::new(Entry {
            dump: OnceCell::new_with(Some((target, bytes))),
            usage: Mutex::new(Usage {
                holders: 0,
                last_used: Instant::now(),
            }),
            linked: false,
            pins: std::sync::OnceLock::from(pins),
        });
        self.entries.lock().unwrap().insert(key.to_owned(), entry);
        info!(snapshot = key, bytes, "snapshot dump kept from its capture");
        self.evict();
        Ok(())
    }

    /// A lease on a new entry whose files are hard links to the dump `dir`
    /// (a pause's, a fork's), for one sandbox that maps its pages: the
    /// sandbox's later dumps name it as their parent, so it stays while the
    /// sandbox does, and goes when the sandbox does. Links take no space,
    /// and launches that map the same files share their page cache.
    pub(super) fn link(self: &Arc<Self>, dir: &Path) -> Result<DumpLease> {
        let lease = self
            .linked_entry(|staging| {
                ensure_share_id(dir)?;
                super::chain::link_tree(dir, staging)
            })
            .with_context(|| format!("link the dump {} into the cache", dir.display()))?;
        info!(dump = %dir.display(), linked = %lease.path().display(), "dump linked into the cache");
        Ok(lease)
    }

    /// A lease on a new entry holding the upper `levels` of a dump chain
    /// (top first) on the dump `base` instead of the levels they had below:
    /// `base` is a merge of those levels ([`Self::flatten`]), so the chain
    /// has the same pages with fewer levels. Hard links, like
    /// [`Self::link`].
    pub(super) fn relink(self: &Arc<Self>, levels: &[&Path], base: &Path) -> Result<DumpLease> {
        let lease = self
            .linked_entry(|staging| super::chain::assemble_onto(levels, base, staging))
            .with_context(|| format!("put a dump chain on {}", base.display()))?;
        info!(levels = levels.len(), base = %base.display(), linked = %lease.path().display(), "dump chain linked onto its merge");
        Ok(lease)
    }

    /// A lease on a new linked entry whose files `build` links into the
    /// directory it is given; nothing is left if it fails.
    fn linked_entry(
        self: &Arc<Self>,
        build: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<DumpLease> {
        let key = format!("linked-{}", uuid::Uuid::now_v7().simple());
        let staging = self.root.join(format!("{key}.tmp"));
        let target = self.root.join(&key);
        let linked = std::fs::create_dir_all(&self.root)
            .with_context(|| format!("create {}", self.root.display()))
            .and_then(|()| build(&staging))
            .and_then(|()| {
                std::fs::rename(&staging, &target)
                    .with_context(|| format!("move {} to {}", staging.display(), target.display()))
            })
            // Its links to lazily fetched pages, re-aimed from the staging
            // directory beside it, stay served while it exists.
            .and_then(|()| self.linked_levels(&target));
        let pins = match linked {
            Ok(pins) => pins,
            Err(err) => {
                for dir in [&staging, &target] {
                    if let Err(cleanup) = remove_dir(dir) {
                        warn!(dump = %dir.display(), error = %format_args!("{cleanup:#}"), "failed to remove a partly linked dump");
                    }
                }
                return Err(err);
            }
        };
        // Its bytes are the linked dump's: it takes no room from others.
        let entry = Arc::new(Entry {
            dump: OnceCell::new_with(Some((target.clone(), 0))),
            usage: Mutex::new(Usage {
                holders: 1,
                last_used: Instant::now(),
            }),
            linked: true,
            pins: std::sync::OnceLock::from(pins),
        });
        self.entries
            .lock()
            .unwrap()
            .insert(key.clone(), Arc::clone(&entry));
        Ok(DumpLease {
            cache: Arc::clone(self),
            entry,
            path: target,
            source: DumpSource::Hit,
            lazy_base: 0,
            lazy_demand_base: 0,
        })
    }

    /// A lease on a new entry holding the dump chain at `dir` merged into
    /// one dump by `criu merge-images` (images/criu's patch 0005): the
    /// newest copy of every page, the top level's other images, no parent.
    /// It keeps `dir`'s name (`share-id`), so processes stamped against
    /// `dir` trust their soft-dirty bits against it too, and a dump built on
    /// it holds only what they wrote since. It is a new layer: the record of
    /// the layer `dir` was packed into is not carried over. With
    /// [`MergeKind::Upper`], only the levels above the chain's root are
    /// merged, and the new level's parent is the root, hard linked: the
    /// very files the sandbox maps, and their layer record. Called on a
    /// blocking worker by [`NodeRestores::merge`].
    fn flatten(self: &Arc<Self>, criu: &Path, dir: &Path, kind: MergeKind) -> Result<DumpLease> {
        let key = format!("linked-{}", uuid::Uuid::now_v7().simple());
        let staging = self.root.join(format!("{key}.tmp"));
        let target = self.root.join(&key);
        let log = self.root.join(format!("{key}.merge.log"));
        let merged = (|| -> Result<u64> {
            let source =
                std::fs::canonicalize(dir).with_context(|| format!("resolve {}", dir.display()))?;
            let root = match kind {
                MergeKind::Upper => {
                    let mut levels = super::chain::levels(&source);
                    anyhow::ensure!(levels.len() > 1, "{} has no parent", source.display());
                    levels.pop()
                }
                MergeKind::Full => None,
            };
            std::fs::create_dir_all(&self.root)
                .with_context(|| format!("create {}", self.root.display()))?;
            std::fs::create_dir(&staging)
                .with_context(|| format!("create {}", staging.display()))?;
            std::os::unix::fs::symlink(&source, staging.join(super::chain::PARENT_LINK))
                .with_context(|| format!("link {} to {}", staging.display(), source.display()))?;
            let mut command = std::process::Command::new(criu);
            command.arg("merge-images").arg("-D").arg(&staging);
            if root.is_some() {
                command.arg("--keep-root");
            }
            let output = command
                .arg("-o")
                .arg(&log)
                .output()
                .with_context(|| format!("run {} merge-images", criu.display()))?;
            if !output.status.success() {
                bail!(
                    "criu merge-images ({}): {}",
                    output.status,
                    super::runtime::criu_errors(&log)
                );
            }
            if staging.join(super::chain::PARENT_LINK).exists() {
                bail!("criu merge-images left the parent link");
            }
            match std::fs::remove_file(staging.join(crate::snapshot::dump_layer::LAYER_FILE)) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err).context("drop the merged dump's layer record"),
            }
            ensure_share_id(&staging)?;
            // What the merge wrote: the root's files are already counted.
            let bytes = super::snapshot::dir_bytes(&staging)?;
            if let Some(root) = &root {
                super::chain::link_parent(&staging, root)?;
            }
            std::fs::rename(&staging, &target)
                .with_context(|| format!("move {} to {}", staging.display(), target.display()))?;
            Ok(bytes)
        })();
        if let Err(err) = std::fs::remove_file(&log) {
            if err.kind() != std::io::ErrorKind::NotFound {
                warn!(log = %log.display(), error = %err, "failed to remove a merge log");
            }
        }
        let bytes = match merged {
            Ok(bytes) => bytes,
            Err(err) => {
                if let Err(cleanup) = remove_dir(&staging) {
                    warn!(dump = %staging.display(), error = %format_args!("{cleanup:#}"), "failed to remove a partly merged dump");
                }
                return Err(err.context(format!("merge the dump chain {}", dir.display())));
            }
        };
        let entry = Arc::new(Entry {
            dump: OnceCell::new_with(Some((target.clone(), bytes))),
            usage: Mutex::new(Usage {
                holders: 1,
                last_used: Instant::now(),
            }),
            linked: true,
            pins: std::sync::OnceLock::new(),
        });
        self.entries
            .lock()
            .unwrap()
            .insert(key.clone(), Arc::clone(&entry));
        info!(dump = %dir.display(), key, bytes, "dump chain merged into the cache");
        self.evict();
        Ok(DumpLease {
            cache: Arc::clone(self),
            entry,
            path: target,
            source: DumpSource::Hit,
            lazy_base: 0,
            lazy_demand_base: 0,
        })
    }

    /// Removes idle linked dumps, then idle dumps least recently used first
    /// until the rest fit.
    fn evict(&self) {
        let removed = {
            let mut entries = self.entries.lock().unwrap();
            let mut total = 0;
            let mut idle = Vec::new();
            for (key, entry) in entries.iter() {
                let Some((_, size)) = entry.dump.get() else {
                    continue;
                };
                total += size;
                let usage = entry.usage.lock().unwrap();
                if usage.holders == 0 {
                    // Linked ones first: nothing acquires them again.
                    let last_used = if entry.linked {
                        None
                    } else {
                        Some(usage.last_used)
                    };
                    idle.push((last_used, key.clone(), *size, entry.linked));
                }
            }
            idle.sort();
            let mut removed = Vec::new();
            for (_, key, size, linked) in idle {
                if total <= self.capacity && !linked {
                    break;
                }
                if let Some(entry) = entries.remove(&key) {
                    total -= size;
                    if let Some((path, _)) = entry.dump.get() {
                        // Out of the way under the lock: once it is released,
                        // a launch may unpack this snapshot again at the
                        // same path, which a late removal would delete.
                        let doomed = self
                            .root
                            .join(format!(".evicted-{}", uuid::Uuid::now_v7().simple()));
                        match std::fs::rename(path, &doomed) {
                            Ok(()) => removed.push(doomed),
                            Err(err) => {
                                warn!(dump = %path.display(), error = %err, "failed to move an evicted snapshot dump aside; it stays until the server restarts")
                            }
                        }
                    }
                }
            }
            removed
        };
        for path in removed {
            match remove_dir(&path) {
                Ok(()) => info!(dump = %path.display(), "snapshot dump evicted"),
                Err(err) => {
                    warn!(dump = %path.display(), error = %format_args!("{err:#}"), "failed to remove an evicted snapshot dump")
                }
            }
        }
    }

    #[cfg(test)]
    fn cached(&self) -> Vec<String> {
        let entries = self.entries.lock().unwrap();
        let mut keys: Vec<_> = entries
            .iter()
            .filter(|(_, entry)| entry.dump.initialized())
            .map(|(key, _)| key.clone())
            .collect();
        keys.sort();
        keys
    }
}

/// Names the dump in `dir`, if CRIU has not: a restore stamps its
/// processes against this name, and a later dump trusts their soft-dirty
/// bits only against a parent of that name (images/criu/README.md).
pub(super) fn ensure_share_id(dir: &Path) -> Result<()> {
    let path = dir.join(SHARE_ID);
    if path.exists() {
        return Ok(());
    }
    std::fs::write(&path, format!("{}\n", uuid::Uuid::now_v7().simple()))
        .with_context(|| format!("write {}", path.display()))
}

/// CRIU's name for a dump's content (`share-stamp`).
pub(super) const SHARE_ID: &str = "share-id";

/// The layer the level `dir` was packed into or unpacked from, if it says.
pub(super) fn recorded_layer(dir: &Path) -> Option<crate::snapshot::DumpLayerRef> {
    let bytes = std::fs::read(dir.join(crate::snapshot::dump_layer::LAYER_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Records in the level `dir` the layer it was packed into or unpacked
/// from, unless it has a record: a later capture whose chain has it then
/// names the layer without packing it again. Written once, since the file
/// may be a hard link shared with other chains.
pub(super) fn record_layer(dir: &Path, layer: &crate::snapshot::DumpLayerRef) -> Result<()> {
    let path = dir.join(crate::snapshot::dump_layer::LAYER_FILE);
    if path.exists() {
        return Ok(());
    }
    let staging = dir.join(format!(
        "{}.tmp-{}",
        crate::snapshot::dump_layer::LAYER_FILE,
        uuid::Uuid::now_v7().simple()
    ));
    std::fs::write(&staging, serde_json::to_vec(layer)?)
        .with_context(|| format!("write {}", staging.display()))?;
    std::fs::rename(&staging, &path).with_context(|| format!("write {}", path.display()))
}

/// The scope of launches whose share-scope value is `value`: a short hash,
/// so the value itself names nothing on disk.
pub(super) fn scope_name(value: &str) -> String {
    use sha2::Digest;
    let digest = hex::encode(sha2::Sha256::digest(value.as_bytes()));
    format!("t{}", &digest[..16])
}

/// `key` within `scope`: entries of different scopes are different
/// directories, files and page cache.
pub(super) fn scoped(scope: Option<&str>, key: &str) -> String {
    match scope {
        Some(scope) => format!("{scope}-{key}"),
        None => key.to_owned(),
    }
}

/// The digest hex of a lazily served level, from its name under `lazy/`
/// (`[scope-]hex`).
pub(super) fn lazy_digest_hex(name: &str) -> &str {
    name.rsplit('-').next().unwrap_or(name)
}

fn check_key(key: &str) -> Result<()> {
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("snapshot id {key:?} cannot name a dump directory");
    }
    Ok(())
}

fn remove_dir(path: &Path) -> Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("remove {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An archive of a dump with one `size`-byte file.
    async fn archive(dir: &Path, name: &str, size: usize) -> Result<PathBuf> {
        let images = dir.join(format!("{name}-images"));
        std::fs::create_dir_all(&images)?;
        std::fs::write(images.join("pages-1.img"), vec![1u8; size])?;
        let archive = dir.join(format!("{name}.tar"));
        super::super::snapshot::pack(images, archive.clone(), crate::cfg::DumpCompression::None)
            .await?;
        Ok(archive)
    }

    fn cache(dir: &Path, capacity: u64) -> Arc<DumpCache> {
        Arc::new(DumpCache::new(dir.join("cache"), capacity))
    }

    /// A stand-in for `criu merge-images -D DIR [--keep-root] -o LOG`: links
    /// DIR/parent's files into DIR, writes a merged page image (saying
    /// whether it kept the root), removes the link; with `fail`, writes a
    /// CRIU error to the log and exits 1.
    fn fake_criu(dir: &Path, fail: bool) -> Result<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(if fail { "criu-fail" } else { "criu" });
        let body = if fail {
            "eval log=\\${$#}; \
             echo '(00.000001) Error (criu/cr-merge.c:1): merge-images: boom' > \"$log\"; exit 1"
        } else {
            "for f in \"$3\"/parent/*; do [ -f \"$f\" ] && ln \"$f\" \"$3\"/; done; \
             k=; [ \"$4\" = --keep-root ] && k=' keep-root'; \
             rm \"$3\"/pages-*.img; echo \"merged$k\" > \"$3\"/pages-1.img; rm \"$3\"/parent"
        };
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    #[test]
    fn flatten_keeps_the_name_and_drops_the_layer_record() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cache = cache(temp.path(), u64::MAX);
        let top = temp.path().join("top");
        std::fs::create_dir_all(&top)?;
        std::fs::write(top.join("pages-1.img"), "top")?;
        std::fs::write(top.join("pstree.img"), "tree")?;
        std::fs::write(top.join(SHARE_ID), "abc\n")?;
        std::fs::write(top.join(crate::snapshot::dump_layer::LAYER_FILE), "{}")?;

        let lease = cache.flatten(&fake_criu(temp.path(), false)?, &top, MergeKind::Full)?;
        let merged = lease.path();
        assert_eq!(
            std::fs::read_to_string(merged.join("pages-1.img"))?,
            "merged\n"
        );
        assert_eq!(std::fs::read_to_string(merged.join("pstree.img"))?, "tree");
        assert_eq!(std::fs::read_to_string(merged.join(SHARE_ID))?, "abc\n");
        assert!(!merged
            .join(crate::snapshot::dump_layer::LAYER_FILE)
            .exists());
        assert!(!merged.join(super::super::chain::PARENT_LINK).exists());
        // The source is untouched.
        assert_eq!(std::fs::read_to_string(top.join("pages-1.img"))?, "top");
        assert!(top.join(crate::snapshot::dump_layer::LAYER_FILE).exists());
        // The merged entry goes with its lease.
        let path = merged.to_path_buf();
        drop(lease);
        assert!(!path.exists());
        Ok(())
    }

    #[tokio::test]
    async fn upper_merges_share_slots_but_full_merges_serialize() -> Result<()> {
        use MergeKind::{Full, Upper};
        let temp = tempfile::tempdir()?;
        let config = ContainerConfig {
            dump_merge_concurrency: 2,
            ..Default::default()
        };
        let node = NodeRestores::new(&config, temp.path().join("cache"));
        let full = node.merge_permits(Full).await;
        let second_full = node.merge_permits(Full);
        tokio::pin!(second_full);
        assert!(futures::poll!(&mut second_full).is_pending());
        // A queued full merge must leave the other slot free.
        let upper = node.merge_permits(Upper);
        tokio::pin!(upper);
        let std::task::Poll::Ready(first_upper) = futures::poll!(&mut upper) else {
            panic!("a queued full merge took the remaining slot");
        };
        let second_upper = node.merge_permits(Upper);
        tokio::pin!(second_upper);
        assert!(futures::poll!(&mut second_upper).is_pending());
        assert_eq!(node.gate.available_permits(), config.restore_concurrency);
        drop(full);
        let std::task::Poll::Ready(second_upper) = futures::poll!(&mut second_upper) else {
            panic!("two upper merges should be able to run together");
        };
        assert!(futures::poll!(&mut second_full).is_pending());
        drop(first_upper);
        assert!(futures::poll!(&mut second_full).is_ready());
        drop(second_upper);
        assert_eq!(node.merge_gate.available_permits(), 2);
        Ok(())
    }

    #[test]
    fn merges_are_scheduled_and_reused_within_a_share_scope() -> Result<()> {
        use super::super::chain::{levels, merge_keys};
        let temp = tempfile::tempdir()?;
        let node = NodeRestores::new(&ContainerConfig::default(), temp.path().join("cache"));
        let dump = temp.path().join("dump");
        std::fs::create_dir(&dump)?;
        std::fs::write(dump.join(SHARE_ID), "shared-id")?;
        let levels = levels(&dump);
        let a = merge_keys(&levels, Some(&scope_name("a")));
        let b = merge_keys(&levels, Some(&scope_name("b")));
        assert!(node.begin_merge(&a));
        assert!(!node.begin_merge(&a));
        assert!(node.begin_merge(&b));
        node.end_merge(&a, Some(node.dumps.link(&dump)?));
        assert!(node.merge_of(&a).is_some());
        assert!(node.merge_of(&b).is_none());
        node.end_merge(&b, None);
        assert_eq!(merge_keys(&levels, None), [Some("shared-id".to_owned())]);
        Ok(())
    }

    #[test]
    fn dropping_an_old_merge_keeps_an_adopted_dump_alive() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let config = ContainerConfig {
            dump_merges_kept: 1,
            ..Default::default()
        };
        let node = NodeRestores::new(&config, temp.path().join("cache"));
        let publish = |name: &str| -> Result<_> {
            let dir = temp.path().join(name);
            std::fs::create_dir(&dir)?;
            std::fs::write(dir.join(SHARE_ID), name)?;
            let names = [Some(name.to_owned())];
            assert!(node.begin_merge(&names));
            node.end_merge(&names, Some(node.dumps.link(&dir)?));
            Ok(names)
        };
        let first = publish("first")?;
        let (_, _, adopted) = node.merge_of(&first).unwrap();
        let path = adopted.path().to_owned();
        let second = publish("second")?;
        assert!(node.merge_of(&first).is_none());
        assert!(node.merge_of(&second).is_some());
        assert!(path.join(SHARE_ID).exists());
        drop(adopted);
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn merges_are_found_by_name_and_replaced_by_later_ones() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let restores = NodeRestores::new(&ContainerConfig::default(), temp.path().join("cache"));
        let merge = |name: &str| -> Result<DumpLease> {
            let dir = temp.path().join(name);
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join(SHARE_ID), format!("{name}\n"))?;
            restores.dumps.link(&dir)
        };
        let names = |list: &[&str]| -> Vec<Option<String>> {
            list.iter().map(|name| Some(name.to_string())).collect()
        };
        let first = names(&["c", "b", "a"]);
        assert!(restores.begin_merge(&first));
        // Not twice, nor above a chain being merged.
        assert!(!restores.begin_merge(&first));
        assert!(!restores.begin_merge(&names(&["d", "c"])));
        assert_eq!(restores.end_merge(&first, Some(merge("c")?)), 1);
        let (index, number, found) = restores.merge_of(&names(&["e", "c", "b"])).unwrap();
        assert_eq!((index, number), (1, 1));
        assert!(found.path().join(SHARE_ID).exists());
        drop(found);
        assert!(restores.merge_of(&names(&["e", "b"])).is_none());

        // A merge of a chain holding c replaces c's.
        let second = names(&["f", "e", "c"]);
        assert!(restores.begin_merge(&second));
        assert_eq!(restores.end_merge(&second, Some(merge("f")?)), 2);
        assert!(restores.merge_of(&names(&["c"])).is_none());
        let found = restores.merge_of(&names(&["g", "f"]));
        assert_eq!(found.map(|(at, number, _)| (at, number)), Some((1, 2)));

        // A failed merge frees the chain for another.
        let third = names(&["h", "g"]);
        assert!(restores.begin_merge(&third));
        assert_eq!(restores.end_merge(&third, None), 0);
        assert!(restores.begin_merge(&third));
        Ok(())
    }

    #[test]
    fn a_relinked_chain_sits_on_its_merge_and_goes_with_its_lease() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cache = cache(temp.path(), u64::MAX);
        let top = temp.path().join("top");
        std::fs::create_dir_all(top.join(".parent"))?;
        std::os::unix::fs::symlink(".parent", top.join("parent"))?;
        std::fs::write(top.join("pages-1.img"), "top")?;
        std::fs::write(top.join(SHARE_ID), "t\n")?;
        std::fs::write(top.join(".parent/pages-1.img"), "old")?;
        let merged = temp.path().join("merged");
        std::fs::create_dir_all(&merged)?;
        std::fs::write(merged.join("pages-1.img"), "merged")?;

        let lease = cache.relink(&[top.as_path()], &merged)?;
        let levels = super::super::chain::levels(lease.path());
        assert_eq!(levels.len(), 2);
        let pages = |level: &PathBuf| std::fs::read_to_string(level.join("pages-1.img"));
        assert_eq!(pages(&levels[0])?, "top");
        assert_eq!(pages(&levels[1])?, "merged");
        assert_eq!(std::fs::read_to_string(lease.path().join(SHARE_ID))?, "t\n");
        let path = lease.path().to_path_buf();
        drop(lease);
        assert!(!path.exists());

        // A base that is not there leaves nothing behind.
        let gone = temp.path().join("gone");
        assert!(cache.relink(&[top.as_path()], &gone).is_err());
        let left: Vec<_> = std::fs::read_dir(temp.path().join("cache"))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<_>>()?;
        assert!(left.is_empty(), "{left:?}");
        Ok(())
    }

    #[test]
    fn an_upper_flatten_keeps_the_root_as_its_parent() -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let temp = tempfile::tempdir()?;
        let cache = cache(temp.path(), u64::MAX);
        // top -> mid -> root, linked as a materialized chain is.
        let top = temp.path().join("top");
        let mid = top.join(".parent");
        let root = mid.join(".parent");
        std::fs::create_dir_all(&root)?;
        std::os::unix::fs::symlink(".parent", top.join("parent"))?;
        std::os::unix::fs::symlink(".parent", mid.join("parent"))?;
        std::fs::write(top.join("pages-1.img"), "top")?;
        std::fs::write(top.join("pstree.img"), "tree")?;
        std::fs::write(top.join(SHARE_ID), "abc\n")?;
        std::fs::write(mid.join("pages-1.img"), "mid")?;
        std::fs::write(root.join("pages-1.img"), "root")?;
        std::fs::write(root.join(crate::snapshot::dump_layer::LAYER_FILE), "{}")?;

        let lease = cache.flatten(&fake_criu(temp.path(), false)?, &top, MergeKind::Upper)?;
        let merged = lease.path();
        assert_eq!(
            std::fs::read_to_string(merged.join("pages-1.img"))?,
            "merged keep-root\n"
        );
        assert_eq!(std::fs::read_to_string(merged.join(SHARE_ID))?, "abc\n");
        let levels = super::super::chain::levels(merged);
        assert_eq!(levels.len(), 2);
        // The root's very files, and its layer record.
        assert_eq!(
            std::fs::metadata(levels[1].join("pages-1.img"))?.ino(),
            std::fs::metadata(root.join("pages-1.img"))?.ino()
        );
        assert!(levels[1]
            .join(crate::snapshot::dump_layer::LAYER_FILE)
            .exists());
        assert!(!merged
            .join(crate::snapshot::dump_layer::LAYER_FILE)
            .exists());
        // Only what the merge wrote counts against the cache.
        let bytes: Vec<u64> = cache
            .entries
            .lock()
            .unwrap()
            .values()
            .filter_map(|entry| entry.dump.get().map(|(_, bytes)| *bytes))
            .collect();
        let written = "merged keep-root\n".len() + "tree".len() + "abc\n".len();
        assert_eq!(bytes, vec![written as u64]);
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_flatten_leaves_nothing_and_says_why() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let node = NodeRestores::new(&ContainerConfig::default(), temp.path().join("cache"));
        let top = temp.path().join("top");
        std::fs::create_dir_all(&top)?;
        std::fs::write(top.join("pages-1.img"), "top")?;
        let source = node.dumps.link(&top)?;
        let path = source.path().to_owned();
        let busy = node.merge_permits(MergeKind::Upper).await;
        let merge = node.merge(fake_criu(temp.path(), true)?, source, MergeKind::Full);
        tokio::pin!(merge);
        assert!(futures::poll!(&mut merge).is_pending());
        assert!(path.join("pages-1.img").exists());
        assert_eq!(node.full_merge_gate.available_permits(), 0);
        drop(busy);
        let Err(err) = merge.await else {
            panic!("the merge succeeded");
        };
        assert!(format!("{err:#}").contains("boom"), "{err:#}");
        assert_eq!(node.merge_gate.available_permits(), 1);
        assert_eq!(node.full_merge_gate.available_permits(), 1);
        let left: Vec<_> = std::fs::read_dir(temp.path().join("cache"))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<_>>()?;
        assert!(left.is_empty(), "{left:?}");
        assert!(node.dumps.cached().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_launches_unpack_a_dump_once() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let archive = archive(temp.path(), "a", 1 << 20).await?;
        let cache = cache(temp.path(), u64::MAX);
        let leases =
            futures::future::try_join_all((0..16).map(|_| cache.acquire("snap_a", &archive)))
                .await?;
        let misses = leases
            .iter()
            .filter(|lease| lease.source() == DumpSource::Miss)
            .count();
        assert_eq!(misses, 1);
        assert!(leases.iter().all(|lease| lease.path() == leases[0].path()));
        assert_eq!(
            std::fs::read(leases[0].path().join("pages-1.img"))?.len(),
            1 << 20
        );
        drop(leases);
        let again = cache.acquire("snap_a", &archive).await?;
        assert_eq!(again.source(), DumpSource::Hit);
        // Nothing but the dump itself is left in the cache directory.
        let names: Vec<_> = std::fs::read_dir(temp.path().join("cache"))?
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["snap_a"]);
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_unpack_is_retried() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cache = cache(temp.path(), u64::MAX);
        let missing = temp.path().join("b.tar");
        assert!(cache.acquire("snap_b", &missing).await.is_err());
        assert!(cache.cached().is_empty());
        let archive = archive(temp.path(), "b", 4096).await?;
        let lease = cache.acquire("snap_b", &archive).await?;
        assert_eq!(lease.source(), DumpSource::Miss);
        Ok(())
    }

    #[tokio::test]
    async fn idle_dumps_beyond_capacity_go_least_recently_used_first() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let a = archive(temp.path(), "a", 1 << 20).await?;
        let b = archive(temp.path(), "b", 1 << 20).await?;
        let c = archive(temp.path(), "c", 1 << 20).await?;
        let size = std::fs::metadata(&a)?.len();
        // Room for two.
        let cache = cache(temp.path(), 2 * size + 1);
        let lease_a = cache.acquire("a", &a).await?;
        let path_a = lease_a.path().to_path_buf();
        drop(cache.acquire("b", &b).await?);
        drop(lease_a);
        // b was used before a; c pushes it out.
        let lease_c = cache.acquire("c", &c).await?;
        assert_eq!(cache.cached(), ["a", "c"]);
        assert!(path_a.exists());
        assert!(!temp.path().join("cache/b").exists());
        drop(lease_c);
        Ok(())
    }

    #[tokio::test]
    async fn dumps_in_use_are_kept_over_capacity() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let a = archive(temp.path(), "a", 1 << 20).await?;
        let b = archive(temp.path(), "b", 1 << 20).await?;
        let cache = cache(temp.path(), 0);
        let lease_a = cache.acquire("a", &a).await?;
        let lease_b = cache.acquire("b", &b).await?;
        assert_eq!(cache.cached(), ["a", "b"]);
        assert!(lease_a.path().exists() && lease_b.path().exists());
        // Released, each goes.
        drop(lease_a);
        assert_eq!(cache.cached(), ["b"]);
        drop(lease_b);
        assert!(cache.cached().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_kept_dump_still_reaches_the_pages_its_links_lead_out_to() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = std::fs::canonicalize(temp.path())?;
        // As lazily fetched pages are served beside the cache's entries.
        let served = root.join("cache/lazy/abc");
        std::fs::create_dir_all(&served)?;
        std::fs::write(served.join("pages-1.img"), b"pages")?;
        // A capture deeper than the cache's entries, its parent's pages
        // linked relatively, as `chain::materialize_parent` leaves them.
        let captured = root.join("sandboxes/x/captures/c/criu");
        let parent = captured.join(".parent");
        std::fs::create_dir_all(&parent)?;
        std::os::unix::fs::symlink(
            super::super::chain::relative(&parent, &served.join("pages-1.img"))?,
            parent.join("pages-1.img"),
        )?;
        std::os::unix::fs::symlink(".parent", captured.join("parent"))?;
        let cache = cache(&root, 1 << 30);
        cache.adopt("kept", &captured)?;
        let lease = cache.existing("kept").context("the kept dump is cached")?;
        assert_eq!(
            std::fs::read(lease.path().join("parent/pages-1.img"))?,
            b"pages"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_dump_kept_from_its_capture_is_a_hit_and_can_be_evicted() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let captured = temp.path().join("capture/criu");
        std::fs::create_dir_all(&captured)?;
        std::fs::write(captured.join("pages-1.img"), vec![1u8; 1 << 20])?;
        let other = archive(temp.path(), "other", 1 << 20).await?;
        // Room for one, with its share-id.
        let cache = cache(temp.path(), (1 << 20) + 4096);
        cache.adopt("kept", &captured)?;
        assert!(!captured.exists());
        let lease = cache.acquire("kept", Path::new("/nonexistent.tar")).await?;
        assert_eq!(lease.source(), DumpSource::Hit);
        assert_eq!(
            std::fs::read(lease.path().join("pages-1.img"))?.len(),
            1 << 20
        );
        drop(lease);
        // Room for one: another snapshot's dump pushes the idle one out.
        drop(cache.acquire("other", &other).await?);
        assert_eq!(cache.cached(), ["other"]);
        assert!(!temp.path().join("cache/kept").exists());
        Ok(())
    }

    #[tokio::test]
    async fn an_evicted_dump_unpacks_again_at_its_path() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let a = archive(temp.path(), "a", 1 << 20).await?;
        let cache = cache(temp.path(), 0);
        drop(cache.acquire("a", &a).await?);
        assert!(cache.cached().is_empty());
        // Unpacked again where the evicted one was; nothing else is left.
        let lease = cache.acquire("a", &a).await?;
        assert_eq!(lease.source(), DumpSource::Miss);
        assert!(lease.path().join("pages-1.img").exists());
        let names: Vec<_> = std::fs::read_dir(temp.path().join("cache"))?
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["a"]);
        Ok(())
    }

    #[tokio::test]
    async fn a_linked_dump_shares_its_files_and_goes_with_its_lease() -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let temp = tempfile::tempdir()?;
        let paused = temp.path().join("pause/criu");
        std::fs::create_dir_all(&paused)?;
        std::fs::write(paused.join("pages-1.img"), vec![1u8; 1 << 20])?;
        let kept = archive(temp.path(), "kept", 1 << 20).await?;
        // Room for one dump: the linked one takes none of it.
        let cache = cache(temp.path(), 2 << 20);
        drop(cache.acquire("kept", &kept).await?);
        let lease = cache.link(&paused)?;
        assert_eq!(
            std::fs::metadata(lease.path().join("pages-1.img"))?.nlink(),
            2
        );
        assert_eq!(cache.cached().len(), 2);
        let path = lease.path().to_path_buf();
        drop(lease);
        assert_eq!(cache.cached(), ["kept"]);
        assert!(!path.exists());
        assert!(paused.join("pages-1.img").exists());
        Ok(())
    }

    #[tokio::test]
    async fn an_odd_snapshot_id_is_refused() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cache = cache(temp.path(), u64::MAX);
        let archive = archive(temp.path(), "a", 16).await?;
        assert!(cache.acquire("../a", &archive).await.is_err());
        assert!(cache.acquire("", &archive).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn the_gate_holds_back_restores_beyond_its_permits() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let config = ContainerConfig {
            restore_concurrency: 2,
            ..Default::default()
        };
        let restores = NodeRestores::new(&config, temp.path().join("cache"));
        let first = Arc::clone(&restores.gate).acquire_owned().await?;
        let _second = Arc::clone(&restores.gate).acquire_owned().await?;
        let third = Arc::clone(&restores.gate);
        let waiting = tokio::spawn(async move { third.acquire_owned().await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        drop(first);
        let _third = tokio::time::timeout(std::time::Duration::from_secs(5), waiting).await???;
        Ok(())
    }

    /// Packs `levels` (name, page byte) as a chain, the full dump first.
    async fn chain(
        dir: &Path,
        levels: &[(&str, u8)],
    ) -> Result<Vec<crate::snapshot::DumpLayerRef>> {
        let mut layers = Vec::new();
        for (name, byte) in levels {
            let images = dir.join(format!("{name}-level"));
            std::fs::create_dir_all(&images)?;
            std::fs::write(images.join("pages-1.img"), vec![*byte; 4096])?;
            let archive = dir.join(format!("{name}.level"));
            let packed =
                crate::snapshot::dump_layer::pack_level(images, archive.clone(), false).await?;
            layers.push(crate::snapshot::DumpLayerRef {
                digest: packed.digest,
                bytes: packed.bytes,
                compressed: false,
                path: Some(archive),
                ..crate::snapshot::DumpLayerRef::default()
            });
        }
        Ok(layers)
    }

    #[tokio::test]
    async fn chains_of_one_lineage_share_their_levels() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cache = cache(temp.path(), u64::MAX);
        let layers = chain(temp.path(), &[("root", 1), ("mid", 2), ("top", 3)]).await?;
        let long = cache.acquire_chain(&layers, &[], None).await?;
        assert_eq!(long.source(), DumpSource::Miss);
        let levels = super::super::chain::levels(long.path());
        assert_eq!(levels.len(), 3);
        for (level, (layer, byte)) in levels.iter().zip(layers.iter().rev().zip([3u8, 2, 1])) {
            assert_eq!(std::fs::read(level.join("pages-1.img"))?, vec![byte; 4096]);
            assert_eq!(
                recorded_layer(level).map(|l| l.digest),
                Some(layer.digest.clone())
            );
            // Its own files only: no share-id is made up for a level.
            assert!(!level.join(SHARE_ID).exists());
        }
        // A shorter chain of the same lineage unpacks nothing again, and
        // its levels are the same files.
        let short = cache.acquire_chain(&layers[..2], &[], None).await?;
        assert_eq!(short.source(), DumpSource::Hit);
        use std::os::unix::fs::MetadataExt;
        let a = std::fs::metadata(levels[1].join("pages-1.img"))?.ino();
        let b = std::fs::metadata(short.path().join("pages-1.img"))?.ino();
        assert_eq!(a, b);
        // A chain dump outlives the eviction of its levels.
        drop(short);
        let small = Arc::new(DumpCache::new(temp.path().join("other"), 0));
        let held = small.acquire_chain(&layers, &[], None).await?;
        assert!(small.cached().iter().all(|key| key.starts_with("chain-")));
        assert_eq!(
            std::fs::read(super::super::chain::levels(held.path())[2].join("pages-1.img"))?,
            vec![1u8; 4096]
        );
        Ok(())
    }

    #[tokio::test]
    async fn share_scopes_never_share_a_level() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cache = cache(temp.path(), u64::MAX);
        let layers = chain(temp.path(), &[("root", 1), ("top", 2)]).await?;
        let (a, b) = (scope_name("tenant-a"), scope_name("tenant-b"));
        assert_ne!(a, b);
        assert_eq!(a, scope_name("tenant-a"));
        let first = cache.acquire_chain(&layers, &[], Some(&a)).await?;
        let other = cache.acquire_chain(&layers, &[], Some(&b)).await?;
        assert_eq!(other.source(), DumpSource::Miss);
        use std::os::unix::fs::MetadataExt;
        let ino = |lease: &DumpLease| {
            std::fs::metadata(lease.path().join("pages-1.img")).map(|m| m.ino())
        };
        assert_ne!(ino(&first)?, ino(&other)?);
        // The same scope shares, and no scope keys as before.
        let again = cache.acquire_chain(&layers, &[], Some(&a)).await?;
        assert_eq!(again.source(), DumpSource::Hit);
        assert_eq!(ino(&first)?, ino(&again)?);
        assert_eq!(scoped(None, "chain-x"), "chain-x");
        assert_eq!(lazy_digest_hex(&scoped(Some(&a), "abc123")), "abc123");
        assert_eq!(lazy_digest_hex("abc123"), "abc123");
        Ok(())
    }

    #[tokio::test]
    async fn a_kept_capture_is_found_by_its_key() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cache = cache(temp.path(), u64::MAX);
        let dump = temp.path().join("capture");
        std::fs::create_dir_all(&dump)?;
        std::fs::write(dump.join("pages-1.img"), b"x")?;
        assert!(cache.existing("dump_a").is_none());
        cache.adopt("dump_a", &dump)?;
        let lease = cache.existing("dump_a").expect("adopted");
        assert_eq!(lease.path(), temp.path().join("cache/dump_a"));
        Ok(())
    }
}
