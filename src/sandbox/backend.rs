//! Abstractions for sandbox backends.
//!
//! [`SandboxBackend`] represents the lifecycle of a single sandbox instance.
//! [`SandboxBackendFactory`] is responsible for constructing new sandbox
//! instances (from scratch, from a committed snapshot, or from paused state).

use std::any::Any;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;

use super::{
    EnvdAccessToken, Executor, FreshSandboxBuildSpec, ProcessHandle, ProcessOpts, ProcessOutput,
    SandboxLaunchConfig, SandboxLogEntry, SandboxMetric, SandboxNetworkPolicy,
};
use crate::logging::LogLevel;
use crate::repository::RepositoryResult;
use crate::sandbox::CustomExtensionParams;
use crate::snapshot::{
    RunnableSnapshot, SandboxSnapshotManifest, SnapshotManager, SnapshotPublishMetadata,
    SnapshotRecord, StartupRecording,
};
use crate::types::{RuntimeArtifactSet, SandboxId};

/// A concrete sandbox backend's paused state.
///
/// The Orchestrator treats this value as completely opaque: it stores it in
/// its `SandboxMetadata` after a `pause` call and passes it back to
/// [`SandboxBackendFactory::build_from_paused_state`] when a resume is requested.
/// Concrete implementations own their serialized form.
pub trait PausedSandboxState: Any + fmt::Debug + Send + Sync + 'static {
    fn backend(&self) -> &str {
        crate::snapshot::FIRECRACKER_BACKEND
    }

    fn schema_version(&self) -> u32 {
        1
    }

    fn encode(&self) -> Result<Value>;

    /// Local artifacts this paused sandbox will reopen on resume.
    /// The orchestrator only carries this value to the image-liveness layer; it
    /// does not interpret the backend-specific artifact identities inside it.
    fn runtime_artifacts(&self) -> RuntimeArtifactSet;
    /// Effective envd control-plane port persisted with the paused runtime, when available.
    fn control_plane_port(&self) -> Option<u16> {
        None
    }
}

impl dyn PausedSandboxState {
    pub fn downcast_ref<T>(&self) -> Option<&T>
    where
        T: PausedSandboxState,
    {
        (self as &dyn Any).downcast_ref::<T>()
    }
}

#[derive(thiserror::Error, Debug)]
pub enum SandboxCaptureError {
    #[error("{0}")]
    Recoverable(#[source] anyhow::Error),
    #[error("{0}")]
    Terminal(#[source] anyhow::Error),
}

impl SandboxCaptureError {
    pub fn recoverable(err: anyhow::Error) -> Self {
        Self::Recoverable(err)
    }

    pub fn terminal(err: anyhow::Error) -> Self {
        Self::Terminal(err)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal(_))
    }
}

impl From<anyhow::Error> for SandboxCaptureError {
    fn from(err: anyhow::Error) -> Self {
        match err.downcast::<Self>() {
            Ok(snapshot_err) => snapshot_err,
            Err(err) => Self::Recoverable(err),
        }
    }
}

pub type SandboxCaptureResult<T> = std::result::Result<T, SandboxCaptureError>;
pub type SandboxForkResult = anyhow::Result<Box<dyn SandboxBackend>>;

#[derive(Clone, Debug)]
pub struct SandboxForkSpec {
    pub sandbox_id: SandboxId,
    pub envd_access_token: Option<EnvdAccessToken>,
    pub extra_drives: Vec<super::ExtraDrive>,
    /// Pairs of `(source_drive_id, replacement_drive_id)`.
    pub replace_drive_ids: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SandboxRuntimeInfo {
    pub rootfs_virtual_size: Option<u64>,
    pub runtime_artifacts: RuntimeArtifactSet,
}

/// Opaque captured snapshot artifacts produced from a running sandbox.
///
/// Unlike [`PausedSandboxState`], this value is intended for one-shot
/// consumption by snapshot publication code. Concrete backends may use it to
/// keep temporary artifact directories alive until publication finishes.
pub struct CapturedSandboxSnapshot {
    manifest: SandboxSnapshotManifest,
    artifacts: Box<dyn Any + Send>,
    recording: Option<Box<dyn FnOnce() -> StartupRecording + Send>>,
}

impl CapturedSandboxSnapshot {
    /// Take a capture, with whatever the backend has to hold on to until
    /// publication is over. A backend which writes its artifacts under a
    /// temporary root passes the guard of that root as `artifacts`, and one
    /// which writes them somewhere durable passes `()`.
    pub fn new<T>(manifest: SandboxSnapshotManifest, artifacts: T) -> Self
    where
        T: Send + 'static,
    {
        Self {
            manifest,
            artifacts: Box::new(artifacts),
            recording: None,
        }
    }

    pub(crate) fn with_recording(
        mut self,
        record: impl FnOnce() -> StartupRecording + Send + 'static,
    ) -> Self {
        self.recording = Some(Box::new(record));
        self
    }

    /// What was captured, in the form the snapshot layer publishes.
    pub fn manifest(&self) -> &SandboxSnapshotManifest {
        &self.manifest
    }

    /// The backend which took the capture.
    pub fn backend(&self) -> &str {
        &self.manifest.backend
    }

    pub fn downcast_artifacts_ref<T>(&self) -> Option<&T>
    where
        T: Send + 'static,
    {
        self.artifacts.downcast_ref::<T>()
    }
}

impl fmt::Debug for CapturedSandboxSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapturedSandboxSnapshot")
            .field("backend", &self.manifest.backend)
            .finish_non_exhaustive()
    }
}

/// Publishes `captured_snapshot` through `snapshots`. Its artifacts stay
/// alive until publication is over.
#[tracing::instrument(skip(snapshots, metadata), fields(snapshot_id = %metadata.id))]
pub async fn publish_captured(
    snapshots: &SnapshotManager,
    metadata: SnapshotPublishMetadata,
    mut captured_snapshot: CapturedSandboxSnapshot,
) -> RepositoryResult<SnapshotRecord> {
    let manifest = captured_snapshot.manifest().clone();

    let recording = captured_snapshot.recording.take().map(|record| record());

    snapshots.publish(metadata, manifest, recording).await
}

/// A provider-issued identity for an existing instance. It contains no credentials.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResidentIdentity {
    pub backend: String,
    pub instance: uuid::Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResidentStatus {
    Running,
    Frozen,
    Missing,
}

#[async_trait]
pub trait ResidentCapability: Send {
    /// A stable identity reserved before launch. Reconnection must verify ownership.
    fn resident_identity(&self) -> ResidentIdentity;
    /// Apply an idempotent state change. Freezing invalidates interaction
    /// handles issued before the freeze. Thawing exposes a new generation.
    /// A cancelled call may have taken effect and must be reconciled with status.
    async fn set_frozen(&mut self, frozen: bool) -> Result<()>;
    /// An error means the backend is unreachable or the outcome is unknown.
    async fn resident_status(&mut self) -> Result<ResidentStatus>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendCapability {
    Pause,
    Snapshot,
    Fork,
    Volumes,
    Freeze,
}

impl BackendCapability {
    pub(crate) const ALL: &'static [Self] = &[
        Self::Pause,
        Self::Snapshot,
        Self::Fork,
        Self::Volumes,
        Self::Freeze,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Snapshot => "snapshot",
            Self::Fork => "fork",
            Self::Volumes => "volumes",
            Self::Freeze => "freeze",
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("sandbox backend does not support {0:?}")]
pub struct UnsupportedCapability(pub BackendCapability);

/// Runtime operations exposed to the orchestrator. The envd client is one adapter.
#[async_trait]
pub trait SandboxInteraction: Send + Sync {
    async fn run_command(
        &self,
        _command: &str,
        _args: &[&str],
        _options: &ProcessOpts,
    ) -> Result<ProcessOutput> {
        Err(anyhow::anyhow!("runtime does not expose command execution"))
    }

    async fn metrics(&self) -> Result<SandboxMetric>;

    #[allow(clippy::too_many_arguments)]
    async fn logs(
        &self,
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
        limit: usize,
        backward: bool,
        level: Option<LogLevel>,
        search: Option<String>,
    ) -> Result<Vec<SandboxLogEntry>>;
}

/// Lifecycle interface for a single sandbox instance.
///
/// Implementors must be `Send + 'static` so that they can be stored inside
/// `Arc<Mutex<Box<dyn SandboxBackend>>>` handles managed by the Orchestrator.
#[async_trait]
pub trait SandboxBackend: Send + 'static {
    /// The runtime interaction adapter, if available. Take
    /// it under the runtime lock and call it after releasing the lock, so
    /// guest I/O never blocks lifecycle operations.
    fn interaction(&self) -> Option<Arc<dyn SandboxInteraction>> {
        None
    }

    /// Start the sandbox and block until readiness.
    async fn start(&mut self) -> Result<()>;

    /// Start the sandbox without waiting for the sandbox to become ready.
    async fn start_nowait(&mut self) -> Result<()>;

    /// Block until the sandbox signals readiness.
    ///
    /// Should be called after [`start_nowait`][Self::start_nowait] before any
    /// workload is submitted.
    async fn wait_for_ready(&self) -> Result<()>;

    /// Stop the sandbox and release all associated system resources.
    ///
    /// Idempotent: calling `stop` more than once must not return an error.
    async fn stop(&mut self) -> Result<()>;

    /// Return the address for the built-in HTTP and WebSocket proxy.
    /// Providers without this proxy return `Ok(None)`. Providers that expose
    /// it must return an error if their ready runtime has no usable address.
    fn service_proxy_ip(&self) -> Result<Option<std::net::Ipv4Addr>> {
        Ok(None)
    }

    /// Return runtime facts that are only known after the backend has started.
    fn runtime_info(&self) -> SandboxRuntimeInfo;

    /// Local runtime artifacts this sandbox opens on start.
    fn startup_artifacts(&self) -> RuntimeArtifactSet;

    /// Update the sandbox network policy at runtime.
    async fn update_network_policy(&mut self, policy: Option<SandboxNetworkPolicy>) -> Result<()>;

    /// Update the custom extension params held by the sandbox runtime.
    ///
    /// Plain assignment of an already-approved value: the custom extension
    /// patch-params hook is invoked by the caller (orchestrator layer), not
    /// by the backend. Cannot fail.
    fn update_custom_extension_params(&mut self, params: Option<CustomExtensionParams>);

    // Forward legacy callers to the optional capability implementations.
    async fn pause(
        &mut self,
        artifact_root: Option<&Path>,
    ) -> SandboxCaptureResult<Arc<dyn PausedSandboxState>> {
        self.pause_ops()
            .ok_or_else(|| {
                SandboxCaptureError::recoverable(
                    UnsupportedCapability(BackendCapability::Pause).into(),
                )
            })?
            .perform_pause(artifact_root)
            .await
    }

    async fn resume(&mut self) -> Result<()> {
        self.pause_ops()
            .ok_or(UnsupportedCapability(BackendCapability::Pause))?
            .perform_resume()
            .await
    }

    async fn snapshot(&mut self) -> SandboxCaptureResult<CapturedSandboxSnapshot> {
        self.snapshot_ops()
            .ok_or_else(|| {
                SandboxCaptureError::recoverable(
                    UnsupportedCapability(BackendCapability::Snapshot).into(),
                )
            })?
            .perform_snapshot()
            .await
    }

    async fn capture_to_dir(
        &mut self,
        at: &Path,
    ) -> SandboxCaptureResult<(SandboxSnapshotManifest, Option<Box<dyn Any + Send>>)> {
        self.snapshot_ops()
            .ok_or_else(|| {
                SandboxCaptureError::recoverable(
                    UnsupportedCapability(BackendCapability::Snapshot).into(),
                )
            })?
            .perform_capture_to_dir(at)
            .await
    }

    async fn fork(
        &mut self,
        spec: &[SandboxForkSpec],
    ) -> SandboxCaptureResult<Vec<SandboxForkResult>> {
        self.fork_ops()
            .ok_or_else(|| {
                SandboxCaptureError::recoverable(
                    UnsupportedCapability(BackendCapability::Fork).into(),
                )
            })?
            .perform_fork(spec)
            .await
    }

    async fn snapshot_volumes(&mut self) -> SandboxCaptureResult<()> {
        self.volume_ops()
            .ok_or_else(|| {
                SandboxCaptureError::recoverable(
                    UnsupportedCapability(BackendCapability::Volumes).into(),
                )
            })?
            .perform_snapshot_volumes()
            .await
    }

    async fn freeze_and_snapshot_volumes(&mut self) -> SandboxCaptureResult<()> {
        self.volume_ops()
            .ok_or_else(|| {
                SandboxCaptureError::recoverable(
                    UnsupportedCapability(BackendCapability::Volumes).into(),
                )
            })?
            .perform_freeze_and_snapshot_volumes()
            .await
    }

    async fn thaw_volumes(&mut self) -> Result<()> {
        self.volume_ops()
            .ok_or(UnsupportedCapability(BackendCapability::Volumes))?
            .perform_thaw_volumes()
            .await
    }

    /// Resident runtimes survive dropping the controller without an explicit stop.
    fn resident_ops(&mut self) -> Option<&mut dyn ResidentCapability> {
        None
    }

    fn pause_ops(&mut self) -> Option<&mut dyn PauseCapability> {
        None
    }
    fn snapshot_ops(&mut self) -> Option<&mut dyn SnapshotCapability> {
        None
    }
    fn fork_ops(&mut self) -> Option<&mut dyn ForkCapability> {
        None
    }
    fn volume_ops(&mut self) -> Option<&mut dyn VolumeCapability> {
        None
    }
}

#[async_trait]
pub trait PauseCapability: Send {
    /// Pause the sandbox and capture its state for later resume.
    ///
    /// After this call the caller is expected to invoke [`stop`][SandboxBackend::stop]
    /// to release system resources; the paused state encapsulates everything
    /// needed to resume the sandbox later via
    /// [`SandboxBackendFactory::build_from_paused_state`].
    ///
    /// [`SandboxCaptureError::Terminal`] indicates snapshot capture mutated the live
    /// runtime before failing, so callers must not keep treating the sandbox
    /// as safely runnable.
    ///
    /// For simplicity, [`SandboxCaptureError::Recoverable`] must guarantee the sandbox
    /// has already been restored to a running state before the error is returned.
    async fn perform_pause(
        &mut self,
        artifact_root: Option<&Path>,
    ) -> SandboxCaptureResult<Arc<dyn PausedSandboxState>>;

    /// Resume a paused but not-yet-stopped sandbox from its snapshot.
    ///
    /// Idempotent: calling `resume` more than once must not return an error.
    async fn perform_resume(&mut self) -> Result<()>;
}

#[async_trait]
pub trait SnapshotCapability: Send {
    /// Capture a persistent snapshot from a running sandbox.
    ///
    /// After this call the sandbox is expected to continue running.
    ///
    /// [`SandboxCaptureError::Terminal`] indicates snapshot capture mutated the live
    /// runtime before failing, so callers must not keep treating the sandbox
    /// as safely runnable.
    async fn perform_snapshot(&mut self) -> SandboxCaptureResult<CapturedSandboxSnapshot>;

    /// Capture the guest into `at` and describe what was written.
    ///
    /// The guest is left held. A template build takes its snapshot this way
    /// and stops the sandbox afterwards, so unlike [`snapshot`][SnapshotCapability::perform_snapshot]
    /// nothing is resumed and the directory is the caller's to keep. The
    /// optional second tuple element carries the backend's opaque capture
    /// payload for consumers that need backend-specific capture state (e.g.
    /// startup-manifest recording re-booting from the capture); `None` for
    /// backends without one.
    async fn perform_capture_to_dir(
        &mut self,
        at: &Path,
    ) -> SandboxCaptureResult<(SandboxSnapshotManifest, Option<Box<dyn Any + Send>>)>;
}

#[async_trait]
pub trait ForkCapability: Send {
    /// Fork this running sandbox into ready child backends.
    ///
    /// The outer error is reserved for failures before child startup begins.
    /// After the source has been restored, implementations must attempt every
    /// child concurrently and return one result per `spec` entry in the
    /// same order. Successful children stay running when a sibling fails.
    ///
    /// [`SandboxCaptureError::Terminal`] indicates the fork attempt mutated the
    /// source runtime past safe resume, so callers must stop treating the
    /// source as runnable. Child construction/start failures after source
    /// recovery belong in the corresponding [`SandboxForkResult`].
    async fn perform_fork(
        &mut self,
        spec: &[SandboxForkSpec],
    ) -> SandboxCaptureResult<Vec<SandboxForkResult>>;
}

#[async_trait]
pub trait VolumeCapability: Send {
    /// Flush and seal writable persistent-volume upper layers while keeping
    /// the sandbox running.
    ///
    /// The sealed layers are node-local until the volume catalog publishes
    /// them. This operation provides the runtime half of that publication
    /// barrier without capturing rootfs, memory, or VM state.
    async fn perform_snapshot_volumes(&mut self) -> SandboxCaptureResult<()>;

    /// Freeze writable persistent filesystems and seal their volume layers,
    /// without capturing memory, rootfs, or VM state. On success, writes remain
    /// frozen until `stop` or `thaw_volumes`. Recoverable errors guarantee that
    /// writes have resumed; terminal errors require runtime teardown.
    /// Callers must keep ownership through completion and thaw/stop; dropping
    /// this future does not cancel guest I/O. The orchestrator shields deletion
    /// from request cancellation with an owned task.
    async fn perform_freeze_and_snapshot_volumes(&mut self) -> SandboxCaptureResult<()>;

    /// Resume writes after abandoning a deletion that froze the volumes.
    async fn perform_thaw_volumes(&mut self) -> Result<()>;
}

impl dyn SandboxBackend {
    pub fn supports(&mut self, capability: BackendCapability) -> bool {
        match capability {
            BackendCapability::Pause => self.pause_ops().is_some(),
            BackendCapability::Snapshot => self.snapshot_ops().is_some(),
            BackendCapability::Fork => self.fork_ops().is_some(),
            BackendCapability::Volumes => self.volume_ops().is_some(),
            BackendCapability::Freeze => self.resident_ops().is_some(),
        }
    }
}

/// Image metadata and opaque, validated preparation output from a provider.
pub struct PreparedSandboxImage {
    pub image_ref: String,
    pub context: crate::snapshot::CommandContext,
    pub raw_config: Option<Value>,
    pub backend_options: Option<super::BackendOptions>,
}

/// Factory interface for creating and restoring sandbox backend instances.
///
/// A single factory instance is stored inside the `Orchestrator` and is
/// used for every `create_sandbox` and `resume_sandbox` request.
#[async_trait]
pub trait SandboxBackendFactory: Send + Sync + 'static {
    async fn check_ready(&self) -> Result<()> {
        Ok(())
    }

    async fn check_backend(&self, _id: &super::BackendId) -> Result<()> {
        self.check_ready().await
    }

    async fn ready_backends(&self) -> Vec<(String, &'static [BackendCapability])> {
        Vec::new()
    }

    async fn prepare_image(
        &self,
        _resolver: &crate::image::ImageResolver,
        _image: &str,
        _options: Option<&super::BackendOptions>,
    ) -> crate::image::ImageResult<PreparedSandboxImage> {
        Err(anyhow::anyhow!("backend does not support image preparation").into())
    }

    /// Return None only when the original runtime is confirmed absent.
    /// An implementation must never create or start a replacement.
    async fn reconnect_resident(
        &self,
        _id: SandboxId,
        _identity: &ResidentIdentity,
        _token: Option<EnvdAccessToken>,
    ) -> Result<Option<Box<dyn SandboxBackend>>> {
        anyhow::bail!("backend does not support resident reconnection")
    }

    /// Reconcile provider-owned artifacts after all durable records were loaded.
    async fn reconcile_residents(&self, _retained: &[ResidentIdentity]) -> Result<()> {
        Ok(())
    }

    fn decode_checkpoint(
        &self,
        backend: &str,
        version: u32,
        artifact_root: PathBuf,
        payload: Value,
    ) -> Result<Arc<dyn PausedSandboxState>> {
        anyhow::ensure!(
            backend == crate::snapshot::FIRECRACKER_BACKEND && version == 1,
            "unsupported checkpoint backend or schema"
        );
        self.decode_paused_state(artifact_root, payload)
    }

    fn requires_firecracker_host(&self) -> bool {
        false
    }

    fn capability_limit(&self) -> &'static [BackendCapability] {
        &[]
    }

    /// Build a brand-new sandbox backend from a high-level launch request.
    fn build(
        &self,
        build_spec: FreshSandboxBuildSpec,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>>;

    /// Build a sandbox backend from a runnable committed snapshot plus launch request.
    fn build_from_snapshot(
        &self,
        snapshot: &RunnableSnapshot,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>>;

    /// Decode backend-specific paused state loaded from persistence.
    fn decode_paused_state(
        &self,
        artifact_root: PathBuf,
        state: Value,
    ) -> Result<Arc<dyn PausedSandboxState>>;

    /// Build a sandbox backend from backend-specific paused state captured by `pause`.
    fn build_from_paused_state(
        &self,
        sandbox_id: crate::types::SandboxId,
        state: &dyn PausedSandboxState,
        envd_access_token: Option<EnvdAccessToken>,
    ) -> Result<Box<dyn SandboxBackend>>;
}

/// Process execution capability of a running sandbox.
///
/// Implement [`executor`][Self::executor] to provide a [`ProcessClient`][envd::process::ProcessClient]-backed
/// [`Executor`]. The three convenience methods (`run_command`,
/// `run_command_with_opts`, `start_process`) have default implementations that
/// simply call `self.executor()?` and delegate, so callers can continue using
/// the familiar `sandbox.run_command(...)` pattern without boilerplate.
///
/// # Note on `Send`
/// `&Self` may be `!Send` (e.g. `FirecrackerSandbox` holds tonic clients that
/// are `!Sync`), so the generated futures are not required to be `Send`.
#[async_trait(?Send)]
pub trait SandboxExecutor: Send {
    /// Obtain a process executor backed by this sandbox's envd connection.
    ///
    /// Returns an error if the sandbox is not running.
    fn executor(&self) -> Result<Executor>;

    /// Run a command inside the sandbox and wait for it to complete.
    ///
    /// Returns the captured stdout, stderr, and exit code.
    ///
    /// # Example
    /// ```no_run
    /// use agentenv::sandbox::SandboxExecutor;
    /// # async fn example(sandbox: &impl SandboxExecutor) -> anyhow::Result<()> {
    /// let output = sandbox.run_command("echo", &["hello", "world"]).await?;
    /// assert_eq!(output.exit_code, 0);
    /// println!("{}", output.stdout);
    /// # Ok(())
    /// # }
    /// ```
    async fn run_command(&self, cmd: &str, args: &[&str]) -> Result<ProcessOutput> {
        self.executor()?.run_command(cmd, args).await
    }

    /// Run a command with custom options and wait for it to complete.
    ///
    /// # Example
    /// ```no_run
    /// use agentenv::sandbox::{ProcessOpts, SandboxExecutor};
    /// use std::collections::HashMap;
    /// # async fn example(sandbox: &impl SandboxExecutor) -> anyhow::Result<()> {
    /// let opts = ProcessOpts::new().with_cwd("/tmp");
    /// let output = sandbox.run_command_with_opts("ls", &["-la"], &opts).await?;
    /// # Ok(())
    /// # }
    /// ```
    async fn run_command_with_opts(
        &self,
        cmd: &str,
        args: &[&str],
        opts: &ProcessOpts,
    ) -> Result<ProcessOutput> {
        self.executor()?
            .run_command_with_opts(cmd, args, opts)
            .await
    }

    /// Create a directory (and any missing parents) inside the sandbox.
    ///
    /// Goes through envd's filesystem service rather than exec'ing a binary,
    /// so it works in images that ship no userland (scratch, distroless).
    /// An already-existing directory is not an error.
    ///
    /// # Example
    /// ```no_run
    /// use agentenv::sandbox::SandboxExecutor;
    /// # async fn example(sandbox: &impl SandboxExecutor) -> anyhow::Result<()> {
    /// sandbox.create_dir_all("/home/user/work").await?;
    /// # Ok(())
    /// # }
    /// ```
    async fn create_dir_all(&self, path: &str) -> Result<()> {
        self.executor()?.create_dir_all(path).await
    }

    /// Start a long-running process and return a handle.
    ///
    /// # Example
    /// ```no_run
    /// use agentenv::sandbox::{ProcessOpts, SandboxExecutor};
    /// # async fn example(sandbox: &impl SandboxExecutor) -> anyhow::Result<()> {
    /// let mut handle = sandbox.start_process("cat", &[], &ProcessOpts::default()).await?;
    /// handle.send_stdin(b"hello\n").await?;
    /// handle.kill().await?;
    /// # Ok(())
    /// # }
    /// ```
    async fn start_process(
        &self,
        cmd: &str,
        args: &[&str],
        opts: &ProcessOpts,
    ) -> Result<ProcessHandle> {
        self.executor()?.start_process(cmd, args, opts).await
    }
}
