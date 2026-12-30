//! Node-wide restore concurrency gate and unpacked CRIU dump cache.
//!
//! Each restore reads its whole dump and fills its memory from it. Launched
//! without a bound, a batch of restores mostly contends on writeback of
//! duplicate unpacked files. Restores therefore acquire a permit of
//! [`NodeRestores::gate`] until the runtime reports their container running,
//! and launches from one snapshot share one unpacked dump in [`DumpCache`].
//! Background chain merges are coordinated by [`super::merge::MergeScheduler`].
//!
//! Ordering convention across chain APIs:
//! - [`DumpCache::acquire_chain`] receives `layers` ordered **`[root, ..., top]`**
//!   (oldest base dump first, matching `ContainerSnapshotSection::dump_layers`);
//! - [`super::chain::levels`] and [`DumpCache::relink`] walk **`[top, ..., root]`**
//!   (newest leaf dump first, following `parent` links downward).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::{OnceCell, Semaphore};
use tracing::{info, warn};

use super::chain::MergeKind;
use super::merge::MergeScheduler;
use crate::cfg::ContainerConfig;
use crate::snapshot::DumpLayerBinding;

/// Hashed tenant scope (`t<16-hex>`) isolating unpacked snapshot dumps,
/// FUSE lazy levels, and background chain merges across tenants.
///
/// Wrapping the pre-hashed token prevents raw metadata strings (which may
/// contain `-`, `/`, or whitespace) from being passed as on-disk cache keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct DumpScope(String);

impl DumpScope {
    /// Derives the fixed-format `t<16-hex>` scope from a raw `dump_share_label` value.
    pub(super) fn from_share_label(value: &str) -> Self {
        use sha2::Digest;
        let digest = hex::encode(sha2::Sha256::digest(value.as_bytes()));
        Self(format!("t{}", &digest[..16]))
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }
}

///Lazy-fetch parameters captured from [`ContainerConfig`] when [`DumpCache`] is built.
#[derive(Clone, Copy, Debug)]
pub(super) struct LazyCacheConfig {
    pub fetch_concurrency: usize,
    pub hotset: bool,
    pub hotset_remap: bool,
}

impl Default for LazyCacheConfig {
    fn default() -> Self {
        Self {
            fetch_concurrency: 4,
            hotset: true,
            hotset_remap: false,
        }
    }
}

impl From<&ContainerConfig> for LazyCacheConfig {
    fn from(config: &ContainerConfig) -> Self {
        Self {
            fetch_concurrency: config.dump_lazy_fetch_concurrency,
            hotset: config.dump_lazy_hotset,
            hotset_remap: config.dump_lazy_hotset_remap,
        }
    }
}

/// The node's restore concurrency gate, dump cache, and background merge scheduler.
pub(super) struct NodeRestores {
    /// One permit per restore preparing or restoring.
    pub gate: Arc<Semaphore>,
    /// How many permits the gate has.
    pub concurrency: usize,
    pub dumps: Arc<DumpCache>,
    pub(super) merges: MergeScheduler,
}

impl NodeRestores {
    pub(super) fn new(
        config: &ContainerConfig,
        dump_root: PathBuf,
        runtime: Option<tokio::runtime::Handle>,
    ) -> Arc<Self> {
        let concurrency = config.restore_concurrency;
        let dump_capacity = config.dump_cache_mb.saturating_mul(1 << 20);
        Arc::new(Self {
            gate: Arc::new(Semaphore::new(concurrency)),
            concurrency,
            dumps: Arc::new(DumpCache::new(
                dump_root,
                dump_capacity,
                LazyCacheConfig::from(config),
                runtime,
            )),
            merges: MergeScheduler::new(config),
        })
    }

    pub(super) async fn merge(
        &self,
        criu: PathBuf,
        source: DumpLease,
        kind: MergeKind,
    ) -> Result<(DumpLease, Duration)> {
        self.merges.run(criu, source, kind).await
    }

    pub(super) fn merge_of(&self, names: &[Option<String>]) -> Option<(usize, u64, DumpLease)> {
        self.merges.find(names)
    }

    pub(super) fn begin_merge(&self, names: &[Option<String>]) -> bool {
        self.merges.begin(names)
    }

    pub(super) fn end_merge(&self, names: &[Option<String>], merged: Option<DumpLease>) -> u64 {
        self.merges.finish(names, merged)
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
    lazy_cfg: LazyCacheConfig,
    /// Server-lifetime Tokio runtime captured at node initialization so lazy
    /// FUSE fetches never bind to an ephemeral per-build runtime.
    runtime: Option<tokio::runtime::Handle>,
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    /// Levels fetched as they are read, once a launch needs one.
    lazy: Mutex<Option<Arc<super::lazy::LazyStore>>>,
}

struct Entry {
    /// The unpacked directory, its size, and the lazily fetched levels its
    /// files link to (published atomically together once unpacked). A failed
    /// unpack leaves it empty for the next launch to retry.
    dump: OnceCell<Unpacked>,
    usage: Mutex<Usage>,
    /// Made by [`DumpCache::link`] / [`DumpCache::relink`] / merge: removed once idle.
    linked: bool,
}

pub(super) struct Unpacked {
    pub path: PathBuf,
    pub bytes: u64,
    pub pins: Vec<Arc<super::lazy::LazyLevel>>,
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

    pub(super) fn cache(&self) -> &Arc<DumpCache> {
        &self.cache
    }

    pub(super) fn source(&self) -> DumpSource {
        self.source
    }

    /// Bytes of the lazily fetched levels it links to fetched since it was taken.
    pub(super) fn lazy_fetched(&self) -> u64 {
        self.lazy_total().saturating_sub(self.lazy_base)
    }

    /// Bytes of the lazily fetched levels it links to fetched for waiting reads since taken.
    pub(super) fn lazy_demand(&self) -> u64 {
        self.lazy_demand_total()
            .saturating_sub(self.lazy_demand_base)
    }

    fn lazy_total(&self) -> u64 {
        self.entry.dump.get().map_or(0, |unpacked| {
            unpacked.pins.iter().map(|level| level.fetched()).sum()
        })
    }

    fn lazy_demand_total(&self) -> u64 {
        self.entry.dump.get().map_or(0, |unpacked| {
            unpacked.pins.iter().map(|level| level.demand()).sum()
        })
    }

    /// Clones another lease onto the same cached dump entry.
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

    /// Whether some level of its chain is fetched on demand over FUSE: merging
    /// such a chain in the background would force-fetch every page.
    pub(super) fn has_lazy_levels(&self) -> bool {
        self.entry
            .dump
            .get()
            .is_some_and(|unpacked| !unpacked.pins.is_empty())
    }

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

/// Decrements `entry.usage.holders` if acquiring fails before a [`DumpLease`] is built,
/// and removes uninitialized failed entries from the map once no waiters remain.
struct HoldGuard {
    cache: Arc<DumpCache>,
    key: String,
    entry: Option<Arc<Entry>>,
}

impl HoldGuard {
    fn new(cache: Arc<DumpCache>, key: String, entry: Arc<Entry>) -> Self {
        Self {
            cache,
            key,
            entry: Some(entry),
        }
    }

    fn disarm(&mut self) {
        self.entry = None;
    }
}

impl Drop for HoldGuard {
    fn drop(&mut self) {
        if let Some(entry) = self.entry.take() {
            let mut entries = self.cache.entries.lock().unwrap();
            let remove = {
                let mut usage = entry.usage.lock().unwrap();
                usage.holders -= 1;
                usage.holders == 0 && !entry.dump.initialized()
            };
            if remove
                && entries
                    .get(&self.key)
                    .is_some_and(|e| Arc::ptr_eq(e, &entry))
            {
                entries.remove(&self.key);
            }
        }
    }
}

/// Temporary directory `<root>/<prefix>.tmp-<uuid>` that deletes itself on drop
/// unless [`Self::commit`] atomically renames it to its final destination.
pub(super) struct StagingDir {
    path: Option<PathBuf>,
}

impl StagingDir {
    pub(super) fn new_in(root: &Path, prefix: &str) -> Result<Self> {
        std::fs::create_dir_all(root).with_context(|| format!("create {}", root.display()))?;
        let path = root.join(format!("{prefix}.tmp-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir(&path).with_context(|| format!("create {}", path.display()))?;
        Ok(Self { path: Some(path) })
    }

    pub(super) fn path(&self) -> &Path {
        self.path.as_deref().expect("staging dir is active")
    }

    pub(super) fn commit(mut self, target: &Path) -> Result<()> {
        let staging = self.path.take().expect("staging dir is active");
        if let Err(err) = remove_dir(target) {
            let _ = remove_dir(&staging);
            return Err(err);
        }
        if let Err(err) = std::fs::rename(&staging, target)
            .with_context(|| format!("move {} to {}", staging.display(), target.display()))
        {
            if let Err(cleanup) = remove_dir(&staging) {
                warn!(
                    dump = %staging.display(),
                    error = %format_args!("{cleanup:#}"),
                    "failed to remove staging dump directory"
                );
            }
            return Err(err);
        }
        Ok(())
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            if let Err(cleanup) = remove_dir(&path) {
                warn!(
                    dump = %path.display(),
                    error = %format_args!("{cleanup:#}"),
                    "failed to remove staging dump directory"
                );
            }
        }
    }
}

impl DumpCache {
    pub(super) fn new(
        root: PathBuf,
        capacity: u64,
        lazy_cfg: LazyCacheConfig,
        runtime: Option<tokio::runtime::Handle>,
    ) -> Self {
        Self {
            root,
            capacity,
            lazy_cfg,
            runtime,
            entries: Mutex::new(HashMap::new()),
            lazy: Mutex::new(None),
        }
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// The node's lazily fetched levels, set up on first use.
    fn lazy(&self) -> Result<Arc<super::lazy::LazyStore>> {
        let mut lazy = self.lazy.lock().unwrap();
        if let Some(store) = lazy.as_ref() {
            return Ok(Arc::clone(store));
        }
        let store = Arc::new(super::lazy::LazyStore::new(
            &self.root,
            self.lazy_cfg.fetch_concurrency,
            self.runtime.clone(),
        )?);
        *lazy = Some(Arc::clone(&store));
        Ok(store)
    }

    /// The lazily fetched levels that symlinks in `dir` point to; empty if none.
    fn linked_levels(&self, dir: &Path) -> Result<Vec<Arc<super::lazy::LazyLevel>>> {
        match self.lazy.lock().unwrap().clone() {
            Some(store) => store.linked_levels(dir),
            None => Ok(Vec::new()),
        }
    }

    /// Makes the dump at `dir` stand without this node's FUSE mount: symlinks
    /// to lazy page images are replaced with materialized regular files.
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

    /// The dump of snapshot `key`, unpacked from `archive` once across concurrent launches.
    pub(super) async fn acquire(self: &Arc<Self>, key: &str, archive: &Path) -> Result<DumpLease> {
        check_key(key)?;
        self.lease(key, false, || async {
            let (path, bytes) = self.unpack(key, archive, true).await?;
            Ok(Unpacked {
                path,
                bytes,
                pins: Vec::new(),
            })
        })
        .await
    }

    /// Returns a lease on `key` if already present (unpacked or adopted).
    pub(super) fn existing(self: &Arc<Self>, key: &str) -> Option<DumpLease> {
        let entries = self.entries.lock().unwrap();
        let entry = entries.get(key)?;
        let unpacked = entry.dump.get()?;
        entry.usage.lock().unwrap().holders += 1;
        Some(DumpLease {
            cache: Arc::clone(self),
            entry: Arc::clone(entry),
            path: unpacked.path.clone(),
            source: DumpSource::Hit,
            lazy_base: 0,
            lazy_demand_base: 0,
        })
    }

    /// Assembles a chain-referenced snapshot dump from `layers` (`[root, ..., top]`).
    ///
    /// Each level is unpacked (or registered with FUSE when lazy) once under
    /// `[scope-]layer-<hex>`, and the assembled chain `[scope-]chain-<top_hex>`
    /// links them together via hard links (`[top, ..., root]`).
    pub(super) async fn acquire_chain(
        self: &Arc<Self>,
        layers: &[crate::snapshot::DumpLayerRef],
        hot: &[crate::snapshot::HotRuns],
        scope: Option<&DumpScope>,
    ) -> Result<DumpLease> {
        let top = layers.last().context("a chain has at least one level")?;
        let key = scoped(scope, &format!("chain-{}", top.hex()));
        check_key(&key)?;
        if let Some(lease) = self.existing(&key) {
            return Ok(lease.counted_from_now());
        }
        let mut level_leases = Vec::with_capacity(layers.len());
        let mut source = DumpSource::Hit;
        let mut pins = Vec::new();
        let mut newly_served_levels = Vec::new();
        for layer in layers.iter().rev() {
            let level_key = scoped(scope, &format!("layer-{}", layer.hex()));
            check_key(&level_key)?;
            let lease = match &layer.binding {
                Some(DumpLayerBinding::LazyRange(_)) => {
                    let store = self.lazy()?;
                    let created_level = Mutex::new(None);
                    let lease = self
                        .lease(&level_key, false, || async {
                            let (path, bytes, lazy) =
                                self.fetch_lazy(&level_key, layer, &store, scope).await?;
                            let pins = lazy.iter().cloned().collect();
                            *created_level.lock().unwrap() = lazy;
                            Ok(Unpacked { path, bytes, pins })
                        })
                        .await?;
                    if let Some(lazy) = created_level.into_inner().unwrap() {
                        newly_served_levels.push((lazy, layer.digest.clone()));
                    }
                    lease
                }
                Some(DumpLayerBinding::Archive(archive)) => {
                    self.lease(&level_key, false, || async {
                        let (path, bytes) = self.unpack(&level_key, archive, false).await?;
                        record_layer(&path, layer)?;
                        Ok(Unpacked {
                            path,
                            bytes,
                            pins: Vec::new(),
                        })
                    })
                    .await?
                }
                Some(DumpLayerBinding::UnpackedDir(_)) | None => {
                    bail!("dump layer {} was not fetched", layer.digest);
                }
            };
            if lease.source() == DumpSource::Miss {
                source = DumpSource::Miss;
            }
            if let Some(unpacked) = lease.entry.dump.get() {
                pins.extend(unpacked.pins.iter().cloned());
            }
            level_leases.push(lease);
        }
        if !newly_served_levels.is_empty() {
            self.schedule_lazy_prefetch(layers, top, hot, &newly_served_levels)?;
        }
        let mut lease = self
            .lease(&key, true, || async {
                let started = Instant::now();
                let dir = self.root.join(&key);
                let staging = StagingDir::new_in(&self.root, &key)?;
                let paths: Vec<&Path> = level_leases.iter().map(DumpLease::path).collect();
                super::chain::assemble(&paths, staging.path())
                    .and_then(|()| staging.commit(&dir))
                    .context("assemble the dump chain")?;
                info!(
                    dump = key,
                    levels = paths.len(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "dump chain assembled"
                );
                // Its bytes are its levels': it takes no room of its own.
                // Publish `pins` atomically with `dir` so concurrent readers
                // keep the lazily fetched levels alive while the chain exists.
                Ok(Unpacked {
                    path: dir,
                    bytes: 0,
                    pins,
                })
            })
            .await?;
        lease.source = source;
        Ok(lease.counted_from_now())
    }

    fn schedule_lazy_prefetch(
        &self,
        layers: &[crate::snapshot::DumpLayerRef],
        top: &crate::snapshot::DumpLayerRef,
        hot: &[crate::snapshot::HotRuns],
        newly_served_levels: &[(Arc<super::lazy::LazyLevel>, String)],
    ) -> Result<()> {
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
                } else if layer.digest == root_layer.digest && layer.lazy_source().is_some() {
                    matched_runs += 1;
                } else {
                    non_lazy_runs += 1;
                }
            }
        }
        info!(
            dump = %top.digest,
            hot_enabled = self.lazy_cfg.hotset,
            matched_runs,
            non_lazy_runs,
            dropped_runs,
            "lazy dump hot runs classified"
        );
        let mapped_hot;
        let hot_to_prefetch = if !self.lazy_cfg.hotset {
            &[][..]
        } else if self.lazy_cfg.hotset_remap {
            mapped_hot = hot
                .iter()
                .filter(|entry| entry.digest == root_layer.digest)
                .cloned()
                .collect::<Vec<_>>();
            &mapped_hot
        } else {
            hot
        };
        let root_digest = (layers.len() > 1).then_some(root_layer.digest.as_str());
        self.lazy()?.prefetch(
            newly_served_levels,
            hot_to_prefetch,
            &top.digest,
            root_digest,
        );
        Ok(())
    }

    /// Fetches a lazy level's small CRIU metadata images via coalesced ranged
    /// reads and symlinks its `pages-*.img` files into the FUSE mount.
    async fn fetch_lazy(
        &self,
        key: &str,
        layer: &crate::snapshot::DumpLayerRef,
        store: &super::lazy::LazyStore,
        scope: Option<&DumpScope>,
    ) -> Result<(PathBuf, u64, Option<Arc<super::lazy::LazyLevel>>)> {
        let started = Instant::now();
        let source = layer
            .lazy_source()
            .cloned()
            .context("a lazy level needs its source")?;
        let scoped_level_name = scoped(scope, layer.hex());
        let lazy_level = store.register(layer, &scoped_level_name)?;
        let dir = self.root.join(key);
        let staging = StagingDir::new_in(&self.root, key)?;
        let mut files = layer.files.clone();
        files.sort_by_key(|file| file.offset);
        let mut fetched = 0u64;
        let mut groups: Vec<Vec<&crate::snapshot::DumpLayerFile>> = Vec::new();
        let mut group_open = false;
        for file in &files {
            if lazy_level.is_some() && super::lazy::is_page_image(&file.name) {
                // Relative symlink so CRIU resolves it inside the container's mount namespace.
                let link = staging.path().join(&file.name);
                let target =
                    super::chain::relative(&dir, &store.file_path(&scoped_level_name, &file.name))?;
                std::os::unix::fs::symlink(&target, &link)
                    .with_context(|| format!("link {}", link.display()))?;
                group_open = false;
                continue;
            }
            if !group_open {
                groups.push(Vec::new());
                group_open = true;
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
                let path = staging.path().join(&file.name);
                std::fs::write(&path, &bytes[at..at + file.size as usize])
                    .with_context(|| format!("write {}", path.display()))?;
            }
        }
        record_layer(staging.path(), layer)?;
        staging.commit(&dir)?;
        info!(
            level = key,
            lazy = lazy_level.is_some(),
            fetched_bytes = fetched,
            layer_bytes = layer.bytes,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "dump level images fetched"
        );
        Ok((dir, layer.bytes, lazy_level))
    }

    /// Acquires a lease on entry `key`, initializing it via `init` once across concurrent callers.
    async fn lease<F, Fut>(self: &Arc<Self>, key: &str, linked: bool, init: F) -> Result<DumpLease>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Unpacked>>,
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
                })
            }));
            // Increment under the map lock so eviction never observes it idle.
            entry.usage.lock().unwrap().holders += 1;
            entry
        };
        let mut hold = HoldGuard::new(Arc::clone(self), key.to_owned(), Arc::clone(&entry));
        let mut source = if entry.dump.initialized() {
            DumpSource::Hit
        } else {
            DumpSource::Shared
        };
        let path = entry
            .dump
            .get_or_try_init(|| {
                source = DumpSource::Miss;
                init()
            })
            .await?
            .path
            .clone();
        hold.disarm();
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

    /// Unpacks `archive` as entry `key`; `assign_share_id` gives a standalone
    /// dump a [`SHARE_ID`] (whereas a chain level keeps only its own files).
    async fn unpack(
        &self,
        key: &str,
        archive: &Path,
        assign_share_id: bool,
    ) -> Result<(PathBuf, u64)> {
        let started = Instant::now();
        let size = std::fs::metadata(archive)
            .with_context(|| format!("read {}", archive.display()))?
            .len();
        let dir = self.root.join(key);
        let staging = StagingDir::new_in(&self.root, key)?;
        super::snapshot::unpack(archive.to_path_buf(), staging.path().to_path_buf()).await?;
        if assign_share_id {
            ensure_share_id(staging.path())?;
        }
        staging.commit(&dir)?;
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

    /// Adopts an already-unpacked capture directory `dir` (moved on the same
    /// filesystem) under `key`, idle until a launch acquires it.
    pub(super) fn adopt(&self, key: &str, dir: &Path) -> Result<()> {
        self.adopt_entry(key, dir, 0)?;
        self.evict();
        Ok(())
    }

    /// Atomically adopts `dir` under `key` with an active [`DumpLease`] so
    /// capacity eviction cannot drop the dump before the caller holds it.
    pub(super) fn adopt_and_lease(self: &Arc<Self>, key: &str, dir: &Path) -> Result<DumpLease> {
        let (entry, path) = self.adopt_entry(key, dir, 1)?;
        let lease = DumpLease {
            cache: Arc::clone(self),
            entry,
            path,
            source: DumpSource::Hit,
            lazy_base: 0,
            lazy_demand_base: 0,
        };
        self.evict();
        Ok(lease)
    }

    fn adopt_entry(
        &self,
        key: &str,
        dir: &Path,
        initial_holders: usize,
    ) -> Result<(Arc<Entry>, PathBuf)> {
        check_key(key)?;
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("create {}", self.root.display()))?;
        let target = self.root.join(key);
        remove_dir(&target)?;
        ensure_share_id(dir)?;
        let pins = self.linked_levels(dir)?;
        let root = std::fs::canonicalize(&self.root)
            .with_context(|| format!("resolve {}", self.root.display()))?;
        super::chain::reaim_links(dir, &root.join(key))?;
        std::fs::rename(dir, &target)
            .with_context(|| format!("move {} to {}", dir.display(), target.display()))?;
        let bytes = super::snapshot::dir_bytes(&target)?;
        let entry = Arc::new(Entry {
            dump: OnceCell::new_with(Some(Unpacked {
                path: target.clone(),
                bytes,
                pins,
            })),
            usage: Mutex::new(Usage {
                holders: initial_holders,
                last_used: Instant::now(),
            }),
            linked: false,
        });
        self.entries
            .lock()
            .unwrap()
            .insert(key.to_owned(), Arc::clone(&entry));
        info!(snapshot = key, bytes, "snapshot dump kept from its capture");
        Ok((entry, target))
    }

    /// Hard-links `dir` (a pause's or fork's dump) into a single-consumer
    /// cache entry that vanishes when its lease drops.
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

    /// Hard-links upper `levels` (`[top, ..., mid]`) onto a merged `base` dump.
    pub(super) fn relink(self: &Arc<Self>, levels: &[&Path], base: &Path) -> Result<DumpLease> {
        let lease = self
            .linked_entry(|staging| super::chain::assemble_onto(levels, base, staging))
            .with_context(|| format!("put a dump chain on {}", base.display()))?;
        info!(levels = levels.len(), base = %base.display(), linked = %lease.path().display(), "dump chain linked onto its merge");
        Ok(lease)
    }

    fn linked_entry(
        self: &Arc<Self>,
        build: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<DumpLease> {
        let key = format!("linked-{}", uuid::Uuid::now_v7().simple());
        let target = self.root.join(&key);
        let staging = StagingDir::new_in(&self.root, &key)?;
        build(staging.path())?;
        staging.commit(&target)?;
        let pins = match self.linked_levels(&target) {
            Ok(pins) => pins,
            Err(err) => {
                let _ = remove_dir(&target);
                return Err(err);
            }
        };
        Ok(self.insert_linked(
            key,
            Unpacked {
                path: target,
                bytes: 0,
                pins,
            },
        ))
    }

    pub(super) fn insert_linked(self: &Arc<Self>, key: String, unpacked: Unpacked) -> DumpLease {
        let path = unpacked.path.clone();
        let entry = Arc::new(Entry {
            dump: OnceCell::new_with(Some(unpacked)),
            usage: Mutex::new(Usage {
                holders: 1,
                last_used: Instant::now(),
            }),
            linked: true,
        });
        self.entries.lock().unwrap().insert(key, Arc::clone(&entry));
        DumpLease {
            cache: Arc::clone(self),
            entry,
            path,
            source: DumpSource::Hit,
            lazy_base: 0,
            lazy_demand_base: 0,
        }
    }

    /// Removes idle linked dumps immediately, then evicts idle snapshot dumps
    /// least-recently-used first until total idle+active bytes fit `capacity`.
    pub(super) fn evict(&self) {
        let removed = {
            let mut entries = self.entries.lock().unwrap();
            let mut total = 0;
            let mut idle = Vec::new();
            for (key, entry) in entries.iter() {
                let Some(unpacked) = entry.dump.get() else {
                    continue;
                };
                total += unpacked.bytes;
                let usage = entry.usage.lock().unwrap();
                if usage.holders == 0 {
                    // Linked entries get `None` so they sort ahead of all `Some(Instant)`.
                    let last_used = (!entry.linked).then_some(usage.last_used);
                    idle.push((last_used, key.clone(), unpacked.bytes, entry.linked));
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
                    if let Some(unpacked) = entry.dump.get() {
                        // Rename aside under the map lock so a concurrent launch
                        // re-unpacking `key` at the same path cannot collide with deletion.
                        let doomed = self
                            .root
                            .join(format!(".evicted-{}", uuid::Uuid::now_v7().simple()));
                        match std::fs::rename(&unpacked.path, &doomed) {
                            Ok(()) => removed.push(doomed),
                            Err(err) => {
                                warn!(dump = %unpacked.path.display(), error = %err, "failed to move an evicted snapshot dump aside; it stays until the server restarts")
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
    pub(super) fn cached_for_test(&self) -> Vec<String> {
        let entries = self.entries.lock().unwrap();
        let mut keys: Vec<_> = entries
            .iter()
            .filter(|(_, entry)| entry.dump.initialized())
            .map(|(key, _)| key.clone())
            .collect();
        keys.sort();
        keys
    }

    #[cfg(test)]
    pub(super) fn entry_sizes_for_test(&self) -> Vec<u64> {
        self.entries
            .lock()
            .unwrap()
            .values()
            .filter_map(|entry| entry.dump.get().map(|unpacked| unpacked.bytes))
            .collect()
    }
}

/// Ensures `dir/share-id` exists so CRIU can stamp soft-dirty tracking against it.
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

/// Reads `layer.json` from `dir` if present.
pub(super) fn recorded_layer(dir: &Path) -> Option<crate::snapshot::DumpLayerRef> {
    let bytes = std::fs::read(dir.join(crate::snapshot::dump_layer::LAYER_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Atomically writes `layer.json` in `dir` once (safe across hard-linked chains).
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

/// Prefixes `key` with the hashed tenant `scope` (`t<16-hex>-<key>`), or leaves
/// `key` unscoped when `dump_share_label` is disabled.
pub(super) fn scoped(scope: Option<&DumpScope>, key: &str) -> String {
    match scope {
        Some(scope) => format!("{}-{key}", scope.as_str()),
        None => key.to_owned(),
    }
}

/// Extracts the layer digest hex from a `lazy/` directory name (`[t<16hex>-]<hex>`).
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
        Arc::new(DumpCache::new(
            dir.join("cache"),
            capacity,
            LazyCacheConfig::default(),
            None,
        ))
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

        let gone = temp.path().join("gone");
        assert!(cache.relink(&[top.as_path()], &gone).is_err());
        let left: Vec<_> = std::fs::read_dir(temp.path().join("cache"))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<_>>()?;
        assert!(left.is_empty(), "{left:?}");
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
        assert!(cache.cached_for_test().is_empty());
        assert!(
            cache.entries.lock().unwrap().is_empty(),
            "failed uninitialized entry must be removed from cache map"
        );
        let archive = archive(temp.path(), "b", 4096).await?;
        let lease = cache.acquire("snap_b", &archive).await?;
        assert_eq!(lease.source(), DumpSource::Miss);
        Ok(())
    }

    #[tokio::test]
    async fn adopt_and_lease_survives_zero_capacity_eviction() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let captured = temp.path().join("capture/criu");
        std::fs::create_dir_all(&captured)?;
        std::fs::write(captured.join("pages-1.img"), vec![1u8; 4096])?;
        let cache = cache(temp.path(), 0);
        let lease = cache.adopt_and_lease("kept", &captured)?;
        assert!(lease.path().join("pages-1.img").exists());
        assert_eq!(cache.cached_for_test(), ["kept"]);
        let path = lease.path().to_path_buf();
        drop(lease);
        assert!(!path.exists());
        assert!(cache.cached_for_test().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn idle_dumps_beyond_capacity_go_least_recently_used_first() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let a = archive(temp.path(), "a", 1 << 20).await?;
        let b = archive(temp.path(), "b", 1 << 20).await?;
        let c = archive(temp.path(), "c", 1 << 20).await?;
        let size = std::fs::metadata(&a)?.len();
        let cache = cache(temp.path(), 2 * size + 1);
        let lease_a = cache.acquire("a", &a).await?;
        let path_a = lease_a.path().to_path_buf();
        drop(cache.acquire("b", &b).await?);
        drop(lease_a);
        let lease_c = cache.acquire("c", &c).await?;
        assert_eq!(cache.cached_for_test(), ["a", "c"]);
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
        assert_eq!(cache.cached_for_test(), ["a", "b"]);
        assert!(lease_a.path().exists() && lease_b.path().exists());
        drop(lease_a);
        assert_eq!(cache.cached_for_test(), ["b"]);
        drop(lease_b);
        assert!(cache.cached_for_test().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_kept_dump_still_reaches_the_pages_its_links_lead_out_to() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = std::fs::canonicalize(temp.path())?;
        let served = root.join("cache/lazy/abc");
        std::fs::create_dir_all(&served)?;
        std::fs::write(served.join("pages-1.img"), b"pages")?;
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
        drop(cache.acquire("other", &other).await?);
        assert_eq!(cache.cached_for_test(), ["other"]);
        assert!(!temp.path().join("cache/kept").exists());
        Ok(())
    }

    #[tokio::test]
    async fn an_evicted_dump_unpacks_again_at_its_path() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let a = archive(temp.path(), "a", 1 << 20).await?;
        let cache = cache(temp.path(), 0);
        drop(cache.acquire("a", &a).await?);
        assert!(cache.cached_for_test().is_empty());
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
        let cache = cache(temp.path(), 2 << 20);
        drop(cache.acquire("kept", &kept).await?);
        let lease = cache.link(&paused)?;
        assert_eq!(
            std::fs::metadata(lease.path().join("pages-1.img"))?.nlink(),
            2
        );
        assert_eq!(cache.cached_for_test().len(), 2);
        let path = lease.path().to_path_buf();
        drop(lease);
        assert_eq!(cache.cached_for_test(), ["kept"]);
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
        let restores = NodeRestores::new(&config, temp.path().join("cache"), None);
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

    /// Packs `levels` (name, page byte) as a chain, the full dump first (`[root, ..., top]`).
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
                binding: Some(DumpLayerBinding::Archive(archive)),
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
            assert!(!level.join(SHARE_ID).exists());
        }
        let short = cache.acquire_chain(&layers[..2], &[], None).await?;
        assert_eq!(short.source(), DumpSource::Hit);
        use std::os::unix::fs::MetadataExt;
        let a = std::fs::metadata(levels[1].join("pages-1.img"))?.ino();
        let b = std::fs::metadata(short.path().join("pages-1.img"))?.ino();
        assert_eq!(a, b);
        drop(short);
        let small = Arc::new(DumpCache::new(
            temp.path().join("other"),
            0,
            LazyCacheConfig::default(),
            None,
        ));
        let held = small.acquire_chain(&layers, &[], None).await?;
        assert!(small
            .cached_for_test()
            .iter()
            .all(|key| key.starts_with("chain-")));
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
        let (a, b) = (
            DumpScope::from_share_label("tenant-a"),
            DumpScope::from_share_label("tenant-b"),
        );
        assert_ne!(a, b);
        assert_eq!(a, DumpScope::from_share_label("tenant-a"));
        let first = cache.acquire_chain(&layers, &[], Some(&a)).await?;
        let other = cache.acquire_chain(&layers, &[], Some(&b)).await?;
        assert_eq!(other.source(), DumpSource::Miss);
        use std::os::unix::fs::MetadataExt;
        let ino = |lease: &DumpLease| {
            std::fs::metadata(lease.path().join("pages-1.img")).map(|m| m.ino())
        };
        assert_ne!(ino(&first)?, ino(&other)?);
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

    #[tokio::test]
    async fn concurrent_leases_publish_lazy_pins_atomically() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cache = Arc::new(DumpCache::new(
            temp.path().join("cache"),
            0,
            LazyCacheConfig::default(),
            None,
        ));
        let pin = super::super::lazy::tests::unmounted_test_level(temp.path())?;
        let weak = Arc::downgrade(&pin);

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let c1 = Arc::clone(&cache);
        let b1 = Arc::clone(&barrier);
        let t1 = tokio::spawn(async move {
            let dir = c1.root.join("chain_shared");
            c1.lease("chain_shared", true, || async move {
                b1.wait().await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                std::fs::create_dir_all(&dir)?;
                Ok(Unpacked {
                    path: dir,
                    bytes: 0,
                    pins: vec![pin],
                })
            })
            .await
        });

        let c2 = Arc::clone(&cache);
        let b2 = Arc::clone(&barrier);
        let t2 = tokio::spawn(async move {
            b2.wait().await;
            c2.lease("chain_shared", true, || async {
                unreachable!("waiter must share the first initializer")
            })
            .await
        });

        let first = t1.await.unwrap()?;
        let second = t2.await.unwrap()?;
        assert!(first.has_lazy_levels());
        assert!(second.has_lazy_levels());
        drop(first);
        assert!(weak.upgrade().is_some());
        drop(second);
        assert!(weak.upgrade().is_none());
        Ok(())
    }
}
