//! Background CRIU dump-chain merge scheduler and `criu merge-images` runner.
//!
//! Long copy-on-write dump chains (`container.shared_pages`) slow down later
//! restores as the number of parent levels grows. [`MergeScheduler`] bounds and
//! deduplicates background `criu merge-images` runs across a node:
//! - Upper-only merges (`--keep-root`, [`MergeKind::Upper`]) share the node's
//!   `dump_merge_concurrency` slots;
//! - Full merges ([`MergeKind::Full`]) additionally serialize on a 1-permit
//!   gate so a large full rewrite leaves remaining slots open for upper merges;
//! - Completed merges outlive the sandbox that triggered them (up to
//!   `dump_merges_kept`) so resumed or sibling sandboxes of the same tenant
//!   scope can adopt them immediately via hard links.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::{info, warn};

use super::chain::MergeKind;
use super::dumps::{ensure_share_id, DumpCache, DumpLease, StagingDir, Unpacked};
use crate::cfg::ContainerConfig;

/// Completed and in-flight merges keyed by scoped `share-id`.
#[derive(Default)]
struct Merges {
    done: Vec<(u64, String, DumpLease)>,
    running: Vec<String>,
    count: u64,
}

pub(super) struct MergeScheduler {
    merges: Mutex<Merges>,
    merges_kept: usize,
    pub(super) merge_gate: Arc<Semaphore>,
    pub(super) full_merge_gate: Arc<Semaphore>,
}

impl MergeScheduler {
    pub(super) fn new(config: &ContainerConfig) -> Self {
        Self {
            merges: Mutex::new(Merges::default()),
            merges_kept: config.dump_merges_kept,
            merge_gate: Arc::new(Semaphore::new(config.dump_merge_concurrency)),
            full_merge_gate: Arc::new(Semaphore::new(1)),
        }
    }

    /// A full merge waits on the 1-permit `full_merge_gate` before taking a
    /// general `merge_gate` slot, leaving other slots free for upper merges.
    pub(super) async fn permits(
        &self,
        kind: MergeKind,
    ) -> (OwnedSemaphorePermit, Option<OwnedSemaphorePermit>) {
        let full = if kind == MergeKind::Full {
            Some(
                Arc::clone(&self.full_merge_gate)
                    .acquire_owned()
                    .await
                    .expect("full_merge_gate is never closed"),
            )
        } else {
            None
        };
        let slot = Arc::clone(&self.merge_gate)
            .acquire_owned()
            .await
            .expect("merge_gate is never closed");
        (slot, full)
    }

    /// Queues outside the blocking pool while holding `source`'s lease, then
    /// runs `criu merge-images` on a blocking worker.
    pub(super) async fn run(
        &self,
        criu: PathBuf,
        source: DumpLease,
        kind: MergeKind,
    ) -> Result<(DumpLease, Duration)> {
        let queued = Instant::now();
        let permits = self.permits(kind).await;
        let waited = queued.elapsed();
        let merged = tokio::task::spawn_blocking(move || {
            let _permits = permits;
            flatten_chain(source.cache(), &criu, source.path(), kind)
        })
        .await
        .context("dump chain merge task failed")??;
        Ok((merged, waited))
    }

    /// The newest completed merge matching any level in `names` (ordered
    /// `[top, ..., root]`): returns `(level_index, merge_number, lease)`.
    pub(super) fn find(&self, names: &[Option<String>]) -> Option<(usize, u64, DumpLease)> {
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

    /// Claims a merge for the chain `names` (`[top, ..., root]`). Returns
    /// `false` if a merge of `top` or any ancestor below it is already running.
    pub(super) fn begin(&self, names: &[Option<String>]) -> bool {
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

    /// Finishes a merge claimed by [`Self::begin`], publishing `merged` (if
    /// `Some`), superseding older merges of ancestors in `names`, and trimming
    /// past `merges_kept`.
    pub(super) fn finish(&self, names: &[Option<String>], merged: Option<DumpLease>) -> u64 {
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
        // Drop leases outside the lock because eviction may delete directories.
        drop(dropped);
        number
    }
}

/// Merges the dump chain at `dir` into a new linked cache entry via
/// `criu merge-images` (AgentENV's CRIU fork, `images/criu`).
///
/// The merged dump keeps `dir`'s `share-id` so running processes stamped
/// against `dir` keep trusting their soft-dirty bits against the merged chain,
/// while dropping `layer.json` because the merged directory is a new layer.
/// With [`MergeKind::Upper`], only levels above the chain's root are merged
/// (`--keep-root`) and the root is hard-linked back as `.parent`.
pub(super) fn flatten_chain(
    cache: &Arc<DumpCache>,
    criu: &Path,
    dir: &Path,
    kind: MergeKind,
) -> Result<DumpLease> {
    let key = format!("linked-{}", uuid::Uuid::now_v7().simple());
    let target = cache.root().join(&key);
    let log = cache.root().join(format!("{key}.merge.log"));
    let staging = StagingDir::new_in(cache.root(), &key)?;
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
        std::os::unix::fs::symlink(&source, staging.path().join(super::chain::PARENT_LINK))
            .with_context(|| {
                format!("link {} to {}", staging.path().display(), source.display())
            })?;
        let mut command = std::process::Command::new(criu);
        command.arg("merge-images").arg("-D").arg(staging.path());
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
        if staging.path().join(super::chain::PARENT_LINK).exists() {
            bail!("criu merge-images left the parent link");
        }
        match std::fs::remove_file(staging.path().join(crate::snapshot::dump_layer::LAYER_FILE)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).context("drop the merged dump's layer record"),
        }
        ensure_share_id(staging.path())?;
        // Count only what the merge wrote; the root's files are already counted.
        let bytes = super::snapshot::dir_bytes(staging.path())?;
        if let Some(root) = &root {
            super::chain::link_parent(staging.path(), root)?;
        }
        staging.commit(&target)?;
        Ok(bytes)
    })();
    if let Err(err) = std::fs::remove_file(&log) {
        if err.kind() != std::io::ErrorKind::NotFound {
            warn!(log = %log.display(), error = %err, "failed to remove a merge log");
        }
    }
    let bytes = merged.with_context(|| format!("merge the dump chain {}", dir.display()))?;
    let lease = cache.insert_linked(
        key.clone(),
        Unpacked {
            path: target,
            bytes,
            pins: Vec::new(),
        },
    );
    info!(dump = %dir.display(), key, bytes, "dump chain merged into the cache");
    cache.evict();
    Ok(lease)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::container::dumps::{DumpScope, LazyCacheConfig, NodeRestores, SHARE_ID};

    fn cache(dir: &Path, capacity: u64) -> Arc<DumpCache> {
        Arc::new(DumpCache::new(
            dir.join("cache"),
            capacity,
            LazyCacheConfig::default(),
            None,
        ))
    }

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

        let lease = flatten_chain(
            &cache,
            &fake_criu(temp.path(), false)?,
            &top,
            MergeKind::Full,
        )?;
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
        assert_eq!(std::fs::read_to_string(top.join("pages-1.img"))?, "top");
        assert!(top.join(crate::snapshot::dump_layer::LAYER_FILE).exists());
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
        let node = NodeRestores::new(&config, temp.path().join("cache"), None);
        let full = node.merges.permits(Full).await;
        let second_full = node.merges.permits(Full);
        tokio::pin!(second_full);
        assert!(futures::poll!(&mut second_full).is_pending());
        let upper = node.merges.permits(Upper);
        tokio::pin!(upper);
        let std::task::Poll::Ready(first_upper) = futures::poll!(&mut upper) else {
            panic!("a queued full merge took the remaining slot");
        };
        let second_upper = node.merges.permits(Upper);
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
        assert_eq!(node.merges.merge_gate.available_permits(), 2);
        Ok(())
    }

    #[test]
    fn merges_are_scheduled_and_reused_within_a_share_scope() -> Result<()> {
        use super::super::chain::{levels, merge_keys};
        let temp = tempfile::tempdir()?;
        let node = NodeRestores::new(&ContainerConfig::default(), temp.path().join("cache"), None);
        let dump = temp.path().join("dump");
        std::fs::create_dir(&dump)?;
        std::fs::write(dump.join(SHARE_ID), "shared-id")?;
        let levels = levels(&dump);
        let scope_a = DumpScope::from_share_label("a");
        let scope_b = DumpScope::from_share_label("b");
        let a = merge_keys(&levels, Some(&scope_a));
        let b = merge_keys(&levels, Some(&scope_b));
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
        let node = NodeRestores::new(&config, temp.path().join("cache"), None);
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
        let restores =
            NodeRestores::new(&ContainerConfig::default(), temp.path().join("cache"), None);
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
        assert!(!restores.begin_merge(&first));
        assert!(!restores.begin_merge(&names(&["d", "c"])));
        assert_eq!(restores.end_merge(&first, Some(merge("c")?)), 1);
        let (index, number, found) = restores.merge_of(&names(&["e", "c", "b"])).unwrap();
        assert_eq!((index, number), (1, 1));
        assert!(found.path().join(SHARE_ID).exists());
        drop(found);
        assert!(restores.merge_of(&names(&["e", "b"])).is_none());

        let second = names(&["f", "e", "c"]);
        assert!(restores.begin_merge(&second));
        assert_eq!(restores.end_merge(&second, Some(merge("f")?)), 2);
        assert!(restores.merge_of(&names(&["c"])).is_none());
        let found = restores.merge_of(&names(&["g", "f"]));
        assert_eq!(found.map(|(at, number, _)| (at, number)), Some((1, 2)));

        let third = names(&["h", "g"]);
        assert!(restores.begin_merge(&third));
        assert_eq!(restores.end_merge(&third, None), 0);
        assert!(restores.begin_merge(&third));
        Ok(())
    }

    #[test]
    fn an_upper_flatten_keeps_the_root_as_its_parent() -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let temp = tempfile::tempdir()?;
        let cache = cache(temp.path(), u64::MAX);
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

        let lease = flatten_chain(
            &cache,
            &fake_criu(temp.path(), false)?,
            &top,
            MergeKind::Upper,
        )?;
        let merged = lease.path();
        assert_eq!(
            std::fs::read_to_string(merged.join("pages-1.img"))?,
            "merged keep-root\n"
        );
        assert_eq!(std::fs::read_to_string(merged.join(SHARE_ID))?, "abc\n");
        let levels = super::super::chain::levels(merged);
        assert_eq!(levels.len(), 2);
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
        let written = "merged keep-root\n".len() + "tree".len() + "abc\n".len();
        assert_eq!(cache.entry_sizes_for_test(), vec![written as u64]);
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_flatten_leaves_nothing_and_says_why() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let node = NodeRestores::new(&ContainerConfig::default(), temp.path().join("cache"), None);
        let top = temp.path().join("top");
        std::fs::create_dir_all(&top)?;
        std::fs::write(top.join("pages-1.img"), "top")?;
        let source = node.dumps.link(&top)?;
        let path = source.path().to_owned();
        let busy = node.merges.permits(MergeKind::Upper).await;
        let merge = node.merge(fake_criu(temp.path(), true)?, source, MergeKind::Full);
        tokio::pin!(merge);
        assert!(futures::poll!(&mut merge).is_pending());
        assert!(path.join("pages-1.img").exists());
        assert_eq!(node.merges.full_merge_gate.available_permits(), 0);
        drop(busy);
        let Err(err) = merge.await else {
            panic!("the merge succeeded");
        };
        assert!(format!("{err:#}").contains("boom"), "{err:#}");
        assert_eq!(node.merges.merge_gate.available_permits(), 1);
        assert_eq!(node.merges.full_merge_gate.available_permits(), 1);
        let left: Vec<_> = std::fs::read_dir(temp.path().join("cache"))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<_>>()?;
        assert!(left.is_empty(), "{left:?}");
        assert!(node.dumps.cached_for_test().is_empty());
        Ok(())
    }
}
