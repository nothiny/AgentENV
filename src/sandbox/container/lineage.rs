//! Restore permit, copy-on-write dump lineage, background chain merging, and
//! hot-page recording for one [`super::ContainerSandbox`].
//!
//! All three mutable restore/lineage handles (`restore_permit`, `mapped_dump`,
//! and `flat_parent`) live behind a single [`Mutex<LineageState>`] so transitions
//! (`rebase`, `adopt_merge`, `release_after_restore`, `release_all`) are atomic
//! and free of multi-lock ordering hazards.
//!
//! Invariant when `shared_pages == true`:
//! - `mapped_dump` stays held for the sandbox's entire lifetime because the
//!   container's processes `mmap` its `pages-*.img` files copy-on-write;
//! - `flat_parent` optionally holds a shorter hard-linked chain (`(merge_seq, lease)`)
//!   built onto a completed background merge, used as `--parent-path` for future
//!   incremental dumps without unmapping `mapped_dump`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::Result;
use tokio::sync::OwnedSemaphorePermit;
use tracing::{info, warn};

use super::caps::ContainerNodeContext;
use super::dumps::{self, DumpLease, DumpScope};
use super::{chain, hotset};
use crate::snapshot::HotRuns;

pub(super) struct DumpLineage {
    shared_pages: bool,
    state: Mutex<LineageState>,
}

#[derive(Default)]
struct LineageState {
    /// Turn at the node's restore concurrency semaphore, released once CRIU finishes restoring.
    restore_permit: Option<OwnedSemaphorePermit>,
    /// Unpacked dump currently restored from (and kept mapped when `shared_pages` is on).
    mapped_dump: Option<DumpLease>,
    /// Shorter hard-linked chain `(merge_number, lease)` adopted from a background merge.
    flat_parent: Option<(u64, DumpLease)>,
}

impl DumpLineage {
    pub(super) fn new(shared_pages: bool) -> Self {
        Self {
            shared_pages,
            state: Mutex::new(LineageState::default()),
        }
    }

    pub(super) fn shared_pages(&self) -> bool {
        self.shared_pages
    }

    pub(super) fn set_restore_permit(&mut self, permit: OwnedSemaphorePermit) {
        self.state.get_mut().unwrap().restore_permit = Some(permit);
    }

    pub(super) fn set_initial_dump(&mut self, lease: DumpLease) {
        self.state.get_mut().unwrap().mapped_dump = Some(lease);
    }

    /// Releases the restore semaphore permit once CRIU finishes restoring;
    /// non-`shared_pages` sandboxes also release their unpacked dump lease here.
    pub(super) fn finish_restore_turn(&self) {
        let (permit, unmapped_dump) = {
            let mut state = self.state.lock().unwrap();
            let permit = state.restore_permit.take();
            let dump = (!self.shared_pages)
                .then(|| state.mapped_dump.take())
                .flatten();
            (permit, dump)
        };
        drop(unmapped_dump);
        drop(permit);
    }

    /// Releases every held lease and permit (called when stopping the sandbox).
    pub(super) fn release_all(&self) {
        let (flat, mapped, permit) = {
            let mut state = self.state.lock().unwrap();
            (
                state.flat_parent.take(),
                state.mapped_dump.take(),
                state.restore_permit.take(),
            )
        };
        drop(flat);
        drop(mapped);
        drop(permit);
    }

    /// Returns `(lazy_fetched_bytes, lazy_demand_bytes)` accumulated by the active dump lease.
    pub(super) fn lazy_counters(&self) -> (u64, u64) {
        self.state
            .lock()
            .unwrap()
            .mapped_dump
            .as_ref()
            .map_or((0, 0), |lease| (lease.lazy_fetched(), lease.lazy_demand()))
    }

    /// Rebases subsequent incremental dumps onto `lease` (a live fork or snapshot
    /// capture that CRIU just stamped the running processes' soft-dirty bits against)
    /// and schedules a background merge if the chain reached the flatten threshold.
    pub(super) fn rebase(
        &self,
        container_id: &str,
        node: &ContainerNodeContext,
        scope: Option<&DumpScope>,
        lease: DumpLease,
    ) {
        info!(
            container = %container_id,
            dump = %lease.path().display(),
            "later dumps build on this one"
        );
        let replaced = {
            let mut state = self.state.lock().unwrap();
            let old_flat = state.flat_parent.take();
            let old_mapped = state.mapped_dump.replace(lease);
            (old_flat, old_mapped)
        };
        drop(replaced);
        self.start_flatten(container_id, node, scope);
    }

    /// Adopts the newest completed background merge matching any ancestor in the
    /// sandbox's mapped chain (`chain::levels` ordered `[top, ..., root]`),
    /// relinking upper delta levels onto the merge via hard links.
    pub(super) fn adopt_merge(
        &self,
        container_id: &str,
        node: &ContainerNodeContext,
        scope: Option<&DumpScope>,
    ) {
        let mut state = self.state.lock().unwrap();
        let Some(lease) = state
            .mapped_dump
            .as_ref()
            .filter(|lease| !lease.has_lazy_levels())
        else {
            return;
        };
        let started = Instant::now();
        let levels = chain::levels(lease.path());
        let names = chain::merge_keys(&levels, scope);
        let Some((index, number, merged)) = node.restores.merge_of(&names) else {
            return;
        };
        if state
            .flat_parent
            .as_ref()
            .is_some_and(|(adopted, _)| *adopted >= number)
        {
            return;
        }
        // Putting the bottom level onto its own merge would not shorten the chain.
        let no_shorter = index > 0 && index + 1 == levels.len();
        if no_shorter
            || state
                .flat_parent
                .as_ref()
                .is_some_and(|(_, flat)| chain::depth(flat.path()) <= index)
        {
            return;
        }
        let adopted = if index == 0 {
            merged
        } else {
            let upper: Vec<&Path> = levels[..index].iter().map(PathBuf::as_path).collect();
            match node.restores.dumps.relink(&upper, merged.path()) {
                Ok(lease) => lease,
                Err(err) => {
                    warn!(
                        container = %container_id,
                        error = %format_args!("{err:#}"),
                        "cannot build later dumps on the merged chain; they build on it as it is"
                    );
                    return;
                }
            }
        };
        info!(
            container = %container_id,
            merge = number,
            depth = levels.len() - 1,
            now = index,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "later dumps build on the merged chain"
        );
        let previous = state.flat_parent.replace((number, adopted));
        drop(state);
        drop(previous);
    }

    /// Spawns a non-blocking background `criu merge-images` job once the active
    /// chain reaches `container.dump_flatten_depth` (or upper levels rewrite
    /// more bytes than the root).
    pub(super) fn start_flatten(
        &self,
        container_id: &str,
        node: &ContainerNodeContext,
        scope: Option<&DumpScope>,
    ) {
        let Some(merge_criu) = node.caps.merge_criu.clone() else {
            return;
        };
        let cfg = &node.app_config.container;
        let (limit, keep_root_max_pct) =
            (cfg.dump_flatten_depth, cfg.dump_flatten_keep_root_max_pct);
        self.adopt_merge(container_id, node, scope);
        let held = {
            let state = self.state.lock().unwrap();
            match (&state.flat_parent, &state.mapped_dump) {
                (Some((_, flat)), _) => flat.hold(),
                (None, Some(lease)) if !lease.has_lazy_levels() => lease.hold(),
                _ => return,
            }
        };
        let Some(kind) = chain::merge_kind(held.path(), limit, keep_root_max_pct) else {
            return;
        };
        let kind = if merge_criu.keep_root {
            kind
        } else {
            chain::MergeKind::Full
        };
        let levels = chain::levels(held.path());
        let names = chain::merge_keys(&levels, scope);
        if !node.restores.begin_merge(&names) {
            return;
        }
        let depth = levels.len() - 1;
        let restores = Arc::clone(&node.restores);
        let container = container_id.to_owned();
        tokio::spawn(async move {
            let started = Instant::now();
            let (lease, waited) = match restores.merge(merge_criu.binary, held, kind).await {
                Ok(merged) => merged,
                Err(err) => {
                    restores.end_merge(&names, None);
                    warn!(
                        container = %container,
                        depth,
                        error = %format_args!("{err:#}"),
                        "failed to merge the dump chain; later dumps build on it as it is"
                    );
                    return;
                }
            };
            let dump = lease.path().to_path_buf();
            let number = restores.end_merge(&names, Some(lease));
            info!(
                container = %container,
                merge = number,
                depth,
                kind = ?kind,
                dump = %dump.display(),
                waited_ms = waited.as_millis() as u64,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "dump chain merged; later dumps build on it"
            );
        });
    }

    /// Relative `--parent-path` from `criu_dir` to the active `flat_parent` or
    /// `mapped_dump`, or `None` when `shared_pages` is off or chain depth reached [`chain::MAX_DEPTH`].
    pub(super) fn shared_parent(
        &self,
        container_id: &str,
        criu_dir: &Path,
    ) -> Result<Option<String>> {
        if !self.shared_pages {
            return Ok(None);
        }
        let state = self.state.lock().unwrap();
        let Some(lease) = state
            .flat_parent
            .as_ref()
            .map(|(_, flat)| flat)
            .or(state.mapped_dump.as_ref())
        else {
            return Ok(None);
        };
        let depth = chain::depth(lease.path());
        if depth >= chain::MAX_DEPTH {
            info!(container = %container_id, depth, "dump chain is long; dumping everything");
            return Ok(None);
        }
        let from = if criu_dir.is_absolute() {
            criu_dir.to_path_buf()
        } else {
            std::env::current_dir()?.join(criu_dir)
        };
        let parent = chain::relative(&from, lease.path())?;
        Ok(Some(parent.to_string_lossy().into_owned()))
    }

    /// Scans present file-backed pages mapped from `dump_cache_base` by tasks in `cgroup_dir`.
    pub(super) async fn collect_hot_set(
        &self,
        container_id: &str,
        cgroup_dir: PathBuf,
        dump_cache_base: PathBuf,
    ) -> Vec<HotRuns> {
        if !self.shared_pages {
            return Vec::new();
        }
        let started = Instant::now();
        let lazy = std::fs::canonicalize(&dump_cache_base)
            .unwrap_or_else(|_| dump_cache_base.clone())
            .join("lazy");
        let hot = tokio::task::spawn_blocking(move || {
            hotset::collect(&cgroup_dir, &dump_cache_base, |dir| {
                if dir.parent() == Some(lazy.as_path()) {
                    return dir.file_name().map(|name| {
                        format!("sha256:{}", dumps::lazy_digest_hex(&name.to_string_lossy()))
                    });
                }
                dumps::recorded_layer(dir).map(|layer| layer.digest)
            })
        })
        .await
        .unwrap_or_default();
        let runs: usize = hot.iter().map(|h| h.runs.len()).sum();
        let pages: u64 = hot
            .iter()
            .flat_map(|h| h.runs.iter().map(|(_, count)| count))
            .sum();
        info!(
            container = %container_id,
            files = hot.len(),
            runs,
            pages,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "hot set recorded"
        );
        hot
    }
}
