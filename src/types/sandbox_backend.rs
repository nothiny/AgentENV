use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

/// The runtime that executes a sandbox.
///
/// A sandbox keeps its backend for its whole lifecycle. Records written
/// before backends existed deserialize as [`SandboxBackendKind::Firecracker`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxBackendKind {
    #[default]
    Firecracker,
    Container,
}

/// Optional sandbox capabilities. Every backend supports creating, running,
/// executing commands in and deleting a sandbox; anything else is listed
/// here and checked before it is attempted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendCapability {
    /// Durable pause/resume, including `autoPause` and `autoResume`.
    Pause,
    /// Capture a snapshot of a running sandbox, including its memory.
    Snapshot,
    /// Publish a running sandbox's root filesystem as an image that cold
    /// starts on any backend.
    RootfsImage,
    /// Launch a sandbox from a committed snapshot or template.
    SnapshotRestore,
    /// Fork a running sandbox, processes and memory included.
    Fork,
    /// Fork only a running sandbox's files: children start fresh processes.
    FilesystemFork,
    /// Managed `volumeMounts`.
    ManagedVolumes,
    /// Cold-start `attachedDrives`.
    AttachedDrives,
    /// Guest kernel `extraBootArgs`.
    ExtraBootArgs,
    /// Per-sandbox egress rules (`allowOut`/`denyOut`/`maskRequestHost`).
    EgressRules,
    /// Replacing the network policy of a running sandbox.
    UpdateNetwork,
    /// Non-empty custom extension params and their hooks.
    CustomExtension,
}

/// Whether this node's container runtime can checkpoint with CRIU: set once
/// at startup from the configured OCI runtime and the presence of CRIU (see
/// [`set_container_pause_available`]). Assumed available until then.
static CONTAINER_CRIU: AtomicBool = AtomicBool::new(true);

/// Records whether container sandboxes can be dumped with CRIU on this node,
/// which both pause and full fork need. Every such decision (create,
/// timeout, shutdown, loading paused records, fork) goes through
/// [`SandboxBackendKind::supports`], which reads this.
pub fn set_container_pause_available(available: bool) {
    CONTAINER_CRIU.store(available, Ordering::Relaxed);
}

/// Whether sandboxes launched from container snapshots on this node map the
/// dump's memory copy-on-write (`container.shared_pages` with a CRIU that
/// supports it), set once at startup. Such sandboxes cannot be captured, so
/// they are deleted rather than paused on timeout.
static CONTAINER_SHARED_PAGES: AtomicBool = AtomicBool::new(false);

pub fn set_container_shared_pages(enabled: bool) {
    CONTAINER_SHARED_PAGES.store(enabled, Ordering::Relaxed);
}

pub fn container_shared_pages() -> bool {
    CONTAINER_SHARED_PAGES.load(Ordering::Relaxed)
}

impl SandboxBackendKind {
    pub const ALL: [Self; 2] = [Self::Firecracker, Self::Container];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Firecracker => "firecracker",
            Self::Container => "container",
        }
    }

    /// What this backend implements today. Grows as container phases land.
    pub fn supports(self, capability: BackendCapability) -> bool {
        match self {
            // Firecracker publishes its rootfs through snapshot image export,
            // and its forks are always full.
            Self::Firecracker => !matches!(
                capability,
                BackendCapability::RootfsImage | BackendCapability::FilesystemFork
            ),
            Self::Container => match capability {
                // Pause dumps the processes with CRIU and releases every
                // runtime resource; a full fork restores one dump into every
                // child; a snapshot stores one for later launches. All need
                // runc or crun and CRIU.
                BackendCapability::Pause
                | BackendCapability::Fork
                | BackendCapability::Snapshot
                | BackendCapability::SnapshotRestore => CONTAINER_CRIU.load(Ordering::Relaxed),
                // The slot's egress rules match the container's veth, which
                // keeps the name tap0; drives are mounted on the host and
                // bound into the container.
                BackendCapability::EgressRules
                | BackendCapability::UpdateNetwork
                | BackendCapability::ManagedVolumes
                | BackendCapability::AttachedDrives
                | BackendCapability::RootfsImage
                | BackendCapability::FilesystemFork => true,
                BackendCapability::ExtraBootArgs | BackendCapability::CustomExtension => false,
            },
        }
    }
}

/// What a fork's children inherit from the source sandbox.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxForkMode {
    /// Files, memory and running processes.
    #[default]
    Full,
    /// Files only; children start fresh processes.
    Filesystem,
}

impl SandboxForkMode {
    /// The capability a backend needs for this mode.
    pub fn capability(self) -> BackendCapability {
        match self {
            Self::Full => BackendCapability::Fork,
            Self::Filesystem => BackendCapability::FilesystemFork,
        }
    }
}

impl fmt::Display for SandboxBackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SandboxBackendKind {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "firecracker" => Ok(Self::Firecracker),
            "container" => Ok(Self::Container),
            other => Err(format!(
                "unknown sandbox backend {other:?}; expected \"firecracker\" or \"container\""
            )),
        }
    }
}

impl fmt::Display for BackendCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pause => "pause/resume (autoPause, autoResume)",
            Self::Snapshot => "snapshot capture",
            Self::RootfsImage => "root filesystem images",
            Self::SnapshotRestore => "launch from a snapshot or template",
            Self::Fork => "full fork (mode \"full\")",
            Self::FilesystemFork => "filesystem fork (mode \"filesystem\")",
            Self::ManagedVolumes => "volumeMounts",
            Self::AttachedDrives => "attachedDrives",
            Self::ExtraBootArgs => "extraBootArgs",
            Self::EgressRules => "network egress rules",
            Self::UpdateNetwork => "network policy updates",
            Self::CustomExtension => "custom extension params",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_backend_names() {
        for kind in SandboxBackendKind::ALL {
            assert_eq!(kind.as_str().parse::<SandboxBackendKind>().unwrap(), kind);
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert_eq!(
            " Container ".parse::<SandboxBackendKind>().unwrap(),
            SandboxBackendKind::Container
        );
        assert!("docker".parse::<SandboxBackendKind>().is_err());
    }

    #[test]
    fn records_without_a_backend_are_firecracker() {
        #[derive(Deserialize)]
        struct Record {
            #[serde(default)]
            backend: SandboxBackendKind,
        }
        let record: Record = serde_json::from_str("{}").unwrap();
        assert_eq!(record.backend, SandboxBackendKind::Firecracker);
        let record: Record = serde_json::from_str(r#"{"backend":"container"}"#).unwrap();
        assert_eq!(record.backend, SandboxBackendKind::Container);
    }

    #[test]
    fn firecracker_and_container_capabilities() {
        use BackendCapability::*;
        let all = [
            Pause,
            Snapshot,
            RootfsImage,
            SnapshotRestore,
            Fork,
            FilesystemFork,
            ManagedVolumes,
            AttachedDrives,
            ExtraBootArgs,
            EgressRules,
            UpdateNetwork,
            CustomExtension,
        ];
        let container: Vec<_> = all
            .into_iter()
            .filter(|capability| SandboxBackendKind::Container.supports(*capability))
            .collect();
        let firecracker: Vec<_> = all
            .into_iter()
            .filter(|capability| !SandboxBackendKind::Firecracker.supports(*capability))
            .collect();
        assert_eq!(firecracker, vec![RootfsImage, FilesystemFork]);
        assert_eq!(
            container,
            vec![
                Pause,
                Snapshot,
                RootfsImage,
                SnapshotRestore,
                Fork,
                FilesystemFork,
                ManagedVolumes,
                AttachedDrives,
                EgressRules,
                UpdateNetwork
            ]
        );
    }
}
