//! The volume reservations this node made, kept on the node.
//!
//! The volume catalog is shared by every node, and a reservation names only
//! its owner (a sandbox, a pending create, an image build). A node killed
//! with its sandboxes running never releases theirs, and no other node can
//! tell a dead owner from one alive elsewhere. So each node journals the
//! owners it reserves for, and at startup releases those that did not
//! survive the restart (see [`super::VolumeManager::release_orphaned_owners`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tracing::warn;

/// Owner -> the volumes it holds, written through to `path`.
pub(crate) struct OwnerJournal {
    path: Option<PathBuf>,
    owners: Mutex<BTreeMap<String, BTreeSet<String>>>,
}

impl OwnerJournal {
    /// The journal at `path`, empty if it does not exist or cannot be read.
    pub(crate) fn load(path: PathBuf) -> Self {
        let owners = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                warn!(path = %path.display(), %error, "volume owner journal is unreadable; starting empty");
                BTreeMap::new()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => {
                warn!(path = %path.display(), %error, "cannot read volume owner journal; starting empty");
                BTreeMap::new()
            }
        };
        Self {
            path: Some(path),
            owners: Mutex::new(owners),
        }
    }

    pub(crate) fn add(&self, owner: &str, volume_id: &str) {
        self.update(|owners| {
            owners
                .entry(owner.to_owned())
                .or_default()
                .insert(volume_id.to_owned())
        });
    }

    /// `owner` hands `volume_id` to `new_owner`, or releases it.
    pub(crate) fn replace(&self, owner: &str, new_owner: Option<&str>, volume_id: &str) {
        self.update(|owners| {
            let mut changed = false;
            if let Some(volumes) = owners.get_mut(owner) {
                changed |= volumes.remove(volume_id);
                if volumes.is_empty() {
                    owners.remove(owner);
                }
            }
            if let Some(new_owner) = new_owner {
                changed |= owners
                    .entry(new_owner.to_owned())
                    .or_default()
                    .insert(volume_id.to_owned());
            }
            changed
        });
    }

    pub(crate) fn owners(&self) -> BTreeMap<String, BTreeSet<String>> {
        self.owners.lock().unwrap().clone()
    }

    fn update(&self, change: impl FnOnce(&mut BTreeMap<String, BTreeSet<String>>) -> bool) {
        let mut owners = self.owners.lock().unwrap();
        if !change(&mut owners) {
            return;
        }
        if let Some(path) = &self.path {
            if let Err(error) = write_atomically(path, &owners) {
                warn!(path = %path.display(), %error, "failed to write volume owner journal");
            }
        }
    }
}

fn write_atomically(
    path: &Path,
    owners: &BTreeMap<String, BTreeSet<String>>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let staging = path.with_extension("json.tmp");
    std::fs::write(&staging, serde_json::to_vec(owners)?)?;
    std::fs::rename(staging, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_survive_a_reload_and_releases_drop_them() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("volume-owners.json");
        let journal = OwnerJournal::load(path.clone());
        journal.add("pending-1", "vol_a");
        journal.add("pending-1", "vol_b");
        journal.replace("pending-1", Some("sbx-1"), "vol_a");
        journal.replace("pending-1", Some("sbx-1"), "vol_b");
        journal.add("sbx-2", "vol_c");
        journal.replace("sbx-2", None, "vol_c");

        let reloaded = OwnerJournal::load(path);
        let owners = reloaded.owners();
        assert_eq!(owners.len(), 1, "{owners:?}");
        assert_eq!(
            owners["sbx-1"].iter().cloned().collect::<Vec<_>>(),
            ["vol_a", "vol_b"]
        );
    }

    #[test]
    fn an_unreadable_journal_starts_empty() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("volume-owners.json");
        std::fs::write(&path, b"{not json").unwrap();
        assert!(OwnerJournal::load(path).owners().is_empty());
    }
}
