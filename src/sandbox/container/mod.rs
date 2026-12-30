//! OCI container backend.
//!
//! A container sandbox runs under an OCI runtime (`runc`, `crun`, or `runsc`) on
//! the same OverlayBD rootfs device Firecracker would attach, with the tools
//! drive mounted read-only at `/agentenv` and busybox `init` supervising `envd`.
//! A veth pair joins the leased network slot's `tap0` to the container's own
//! namespace (see [`netns`]).
//!
//! Module organization:
//! - [`caps`]: node-wide paths, startup CRIU/OCI capability probing, and
//!   immutable [`ContainerNodeContext`];
//! - [`fs`] & [`storage`]: host mounts, `FIFREEZE`/`FITHAW`, idmapped clones,
//!   and unified freeze-seal-thaw transactions ([`SandboxStorage`]);
//! - [`bundle`] & [`runtime`]: OCI `config.json` / `criu.conf` generation and
//!   `runc` / `crun` / `runsc` CLI execution;
//! - [`dumps`], [`merge`], [`chain`], [`lazy`], [`hotset`], [`lineage`]:
//!   restore concurrency gating, tenant-scoped unpacked dump cache, background
//!   `criu merge-images` flattening, FUSE lazy page fetching, and COW lineage;
//! - [`paused`], [`fork`], [`snapshot`]: durable pause state, multi-child full
//!   fork captures, and CRIU tar/chain snapshot packaging;
//! - [`netns`], [`userns`], [`subpath`], [`guest`], [`logfile`], [`layers`]:
//!   per-sandbox isolation, host-side cgroup metrics/logs, and sealed-layer pins.

mod bundle;
mod caps;
mod chain;
mod dumps;
mod fork;
mod fs;
mod guest;
mod hotset;
mod layers;
mod lazy;
mod lineage;
mod logfile;
mod merge;
mod netns;
mod paused;
mod runtime;
mod snapshot;
mod storage;
mod subpath;
mod userns;

use std::any::Any;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::watch;
use tracing::{debug, info, warn};

pub(crate) use self::caps::sealed_layers_base;
use self::fs::is_mount_point;

use self::bundle::BundleSpec;
use self::caps::ContainerNodeContext;
use self::dumps::{DumpScope, DumpSource};
use self::lineage::DumpLineage;
use self::netns::GuestLink;
use self::paused::ContainerPausedState;
use self::storage::{capture_failure, FreezeTargets, SandboxStorage};
use self::userns::UsernsRange;
use super::backend::{
    CapturedRootfs, CapturedSandboxSnapshot, PausedSandboxState, SandboxBackend,
    SandboxBackendFactory, SandboxCaptureError, SandboxCaptureResult, SandboxForkCapture,
    SandboxForkResult, SandboxForkSpec, SandboxRuntimeInfo, UnstoppedForkChild,
};
use super::envd::EnvdInstance;
use super::network::{NetworkManager, SlotLease};
use super::process::Executor;
use super::{
    CustomExtensionParams, EnvdAccessToken, EnvdApi, FreshSandboxBuildSpec, SandboxExecutor,
    SandboxLaunchConfig, SandboxNetworkPolicy,
};
use crate::cfg::{AppConfig, DumpCompression, SharedPagesDiscard, SnapshotDumpLayout};
use crate::snapshot::{RunnableSnapshot, SandboxSnapshotManifest};
use crate::types::{ExtraDrive, RuntimeArtifactSet, SandboxId, SandboxResources};

/// Container names and cgroups carry this prefix so startup reconciliation
/// only touches containers this server created.
const CONTAINER_PREFIX: &str = "aenv-";
const CGROUP_PARENT: &str = "/aenv-container";
const HOSTNAME: &str = "instance";
const DEFAULT_PIDS_LIMIT: u32 = 4096;
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Extra grace period for a killed container whose remaining tasks are all in
/// uninterruptible I/O sleep (`D`) or zombie state.
const STOP_IO_GRACE: Duration = Duration::from_secs(60);
const STOP_IO_POLL: Duration = Duration::from_millis(200);
/// Poll interval while waiting for CRIU restore or init PID publication.
const RESTORE_POLL: Duration = Duration::from_millis(10);
/// Subdirectory under a dump holding its pre-dump (`parent` symlink target).
const PRE_DUMP_DIR: &str = "pre";
/// Per-sandbox file where patched CRIU records soft-dirty stamp lineage.
const SHARE_STAMP: &str = "criu-share.stamp";
/// Fast initial envd readiness retry right after CRIU unblocks container packets.
const RESTORE_FIRST_PROBE: Duration = Duration::from_millis(20);

fn ensure_root() -> Result<()> {
    if !nix::unistd::Uid::effective().is_root() {
        bail!("the container backend requires the server to run as root");
    }
    Ok(())
}

/// Cheap to clone: clones share the node's probed capabilities, restore gate,
/// and unpacked dump cache via [`ContainerNodeContext`].
#[derive(Clone)]
pub struct ContainerSandboxFactory {
    node: Arc<ContainerNodeContext>,
}

impl ContainerSandboxFactory {
    pub fn from_config(config: &AppConfig) -> Self {
        Self {
            node: ContainerNodeContext::from_config(config),
        }
    }

    /// Removes containers, network namespaces, mounts, and transient caches
    /// left by a previous run of this server. Call before serving requests.
    pub async fn reconcile(&self) -> Result<()> {
        let paths = &self.node.paths;
        let mut container_failures = Vec::new();
        for id in self.node.runtime.list().await? {
            if !id.starts_with(CONTAINER_PREFIX) {
                continue;
            }
            info!(container = %id, "removing container left by a previous run");
            if let Err(err) = self.node.runtime.delete(&id).await {
                container_failures.push(format!("{id}: {err:#}"));
            }
        }
        let containers_clear = container_failures.is_empty();
        let mut failures = container_failures;
        let entries = match std::fs::read_dir(&paths.work_base) {
            Ok(entries) => Some(entries),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(err).context("read container work directory"),
        };
        for entry in entries.into_iter().flatten().flatten() {
            let dir = entry.path();
            info!(work_dir = %dir.display(), "removing container work directory left by a previous run");
            if let Err(err) = fs::remove_work_dir(&dir) {
                failures.push(format!("{}: {err:#}", dir.display()));
            }
        }
        // Detaching a stale FUSE mount and clearing shared-tools mounts is safe
        // once all previous containers are gone, even if an unrelated work_dir
        // removal failed.
        if containers_clear {
            lazy::detach(&paths.dump_cache_base.join("lazy"));
            if let Err(err) = fs::remove_stale_tools_mounts(&paths.tools_base) {
                failures.push(format!("remove stale tools mounts: {err:#}"));
            }
        }
        if failures.is_empty() {
            for (dir, what) in [
                (&paths.layers_base, "sealed layers"),
                (&paths.captures_base, "fork captures"),
                (&paths.dump_cache_base, "unpacked snapshot dumps"),
            ] {
                match std::fs::remove_dir_all(dir) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => failures.push(format!("remove {what}: {err}")),
                }
            }
        }
        join_reconcile_errors(failures)
    }

    /// Builds a fresh (cold-start) container sandbox.
    pub(crate) fn sandbox(
        &self,
        build_spec: FreshSandboxBuildSpec,
        launch_config: SandboxLaunchConfig,
    ) -> Result<ContainerSandbox> {
        ensure_root()?;
        let dump_scope = launch_config
            .share_scope
            .as_deref()
            .map(DumpScope::from_share_label);
        let profile = SandboxProfile {
            build_spec,
            launch: launch_config,
            auth_mount: true,
            user_namespace: self.node.fresh_user_namespace(),
            dump_scope,
        };
        Ok(ContainerSandbox::from_profile(
            Arc::clone(&self.node),
            profile,
            StartMode::ColdStart,
            false,
            layers::LayerRefs::default(),
        ))
    }

    /// Builds a container sandbox that restores a committed container snapshot.
    pub(crate) fn sandbox_from_snapshot(
        &self,
        snapshot: &RunnableSnapshot,
        launch_config: SandboxLaunchConfig,
        shared_pages: bool,
    ) -> Result<ContainerSandbox> {
        ensure_root()?;
        let manifest = snapshot.manifest();
        let section = manifest.container.as_ref().with_context(|| {
            format!(
                "snapshot {} is a {} capture, not a container's",
                snapshot.record().id,
                manifest.backend
            )
        })?;
        if !runtime::same_executable(&section.runtime, self.node.runtime.binary()) {
            bail!(
                "snapshot {} was dumped by {} but this node runs {}",
                snapshot.record().id,
                section.runtime,
                self.node.runtime.binary()
            );
        }
        let extra_drives = snapshot::arrange_drives(
            section,
            &manifest.extra_drives(),
            &launch_config.extra_drives,
        )?;
        let build_spec = FreshSandboxBuildSpec {
            backend: crate::types::SandboxBackendKind::Container,
            image_config_path: manifest.rootfs.image_config_path.clone(),
            context: snapshot.committed().context.clone(),
            resources: section.resources,
            extra_drives,
            extra_boot_args: None,
        };
        let dump_scope = launch_config
            .share_scope
            .as_deref()
            .map(DumpScope::from_share_label);
        let launch = SandboxLaunchConfig {
            extra_drives: Vec::new(),
            ..launch_config
        };
        let profile = SandboxProfile {
            build_spec,
            launch,
            auth_mount: section.auth_mount,
            user_namespace: section.user_namespace,
            dump_scope,
        };
        let mode = StartMode::Restore(Box::new(RestoreSpec {
            // Populated from the shared dump cache when `start_inner` runs.
            criu_dir: PathBuf::new(),
            tools: RestoreTools::Release(section.tools_version.clone()),
            rootfs_virtual_size: Some(manifest.rootfs.virtual_size),
            envd_port: section.envd_port,
            snapshot_dump: Some(SnapshotDump {
                key: section
                    .dump_id
                    .clone()
                    .unwrap_or_else(|| snapshot.record().id.to_string()),
                archive: manifest.vm_state.path.clone(),
                layers: section.dump_layers.clone(),
                hot: section.hot.clone(),
            }),
            new_identity: true,
            snapshot_hold: Some(snapshot.clone()),
        }));
        Ok(ContainerSandbox::from_profile(
            Arc::clone(&self.node),
            profile,
            mode,
            shared_pages,
            layers::LayerRefs::default(),
        ))
    }

    fn sandbox_from_paused_state_unchecked(
        &self,
        sandbox_id: SandboxId,
        state: &dyn PausedSandboxState,
        envd_access_token: Option<EnvdAccessToken>,
    ) -> Result<ContainerSandbox> {
        let state = state
            .downcast_ref::<ContainerPausedState>()
            .context("paused state is not a container's")?;
        if !runtime::same_executable(&state.runtime, self.node.runtime.binary()) {
            bail!(
                "paused container was dumped by {} but this node runs {}",
                state.runtime,
                self.node.runtime.binary()
            );
        }
        let build_spec = FreshSandboxBuildSpec {
            backend: crate::types::SandboxBackendKind::Container,
            image_config_path: state.rootfs_image_config.clone(),
            context: state.context.clone(),
            resources: state.resources,
            extra_drives: state.extra_drives.clone(),
            extra_boot_args: None,
        };
        let launch = SandboxLaunchConfig {
            sandbox_id,
            snapshot_id: state.snapshot_id.clone(),
            env_vars: state.env_vars.clone(),
            network: state.network.clone(),
            custom_extension_params: state.custom_extension_params.clone(),
            envd_access_token,
            ..Default::default()
        };
        let profile = SandboxProfile {
            build_spec,
            launch,
            auth_mount: state.auth_mount,
            user_namespace: state.user_namespace,
            dump_scope: state.dump_scope.clone(),
        };
        let mode = StartMode::Restore(Box::new(RestoreSpec {
            criu_dir: state.criu_dir.clone(),
            tools: RestoreTools::Config(state.tools_image_config.clone()),
            rootfs_virtual_size: state.rootfs_virtual_size,
            envd_port: state.envd_port,
            snapshot_dump: None,
            new_identity: false,
            snapshot_hold: None,
        }));
        // Paused dumps are always materialized self-contained (see `chain`).
        Ok(ContainerSandbox::from_profile(
            Arc::clone(&self.node),
            profile,
            mode,
            self.node.caps.shared_pages,
            layers::LayerRefs::default(),
        ))
    }
}

impl std::fmt::Debug for ContainerSandboxFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContainerSandboxFactory")
            .field("runtime", &self.node.runtime.binary())
            .finish_non_exhaustive()
    }
}

impl SandboxBackendFactory for ContainerSandboxFactory {
    fn build(
        &self,
        build_spec: FreshSandboxBuildSpec,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        Ok(Box::new(self.sandbox(build_spec, launch_config)?))
    }

    fn build_from_snapshot(
        &self,
        snapshot: &RunnableSnapshot,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        Ok(Box::new(self.sandbox_from_snapshot(
            snapshot,
            launch_config,
            self.node.caps.shared_pages,
        )?))
    }

    fn decode_paused_state(
        &self,
        _backend: crate::types::SandboxBackendKind,
        _artifact_root: PathBuf,
        state: Value,
    ) -> Result<Arc<dyn PausedSandboxState>> {
        // Runtime mismatch is refused at resume time rather than load time so a
        // reconfigured node does not permanently discard persisted dumps.
        Ok(Arc::new(ContainerPausedState::decode(state)?))
    }

    fn build_from_paused_state(
        &self,
        sandbox_id: SandboxId,
        state: &dyn PausedSandboxState,
        envd_access_token: Option<EnvdAccessToken>,
    ) -> Result<Box<dyn SandboxBackend>> {
        ensure_root()?;
        Ok(Box::new(self.sandbox_from_paused_state_unchecked(
            sandbox_id,
            state,
            envd_access_token,
        )?))
    }
}

fn join_reconcile_errors(failures: Vec<String>) -> Result<()> {
    if failures.is_empty() {
        Ok(())
    } else {
        bail!("container reconciliation: {}", failures.join("; "))
    }
}

/// Immutable identity and isolation profile required by every [`ContainerSandbox`]
/// constructor (preventing post-construction field omissions).
struct SandboxProfile {
    pub build_spec: FreshSandboxBuildSpec,
    pub launch: SandboxLaunchConfig,
    /// Whether `/run/agentenv` auth directory is bound into the container.
    pub auth_mount: bool,
    /// Whether the sandbox runs inside an unprivileged user namespace (`runc` only).
    pub user_namespace: bool,
    /// Hashed tenant scope (`t<16-hex>`) isolating dump-cache and merge entries.
    pub dump_scope: Option<DumpScope>,
}

/// Whether the sandbox cold-starts `init` or `runc restore`s a CRIU dump.
enum StartMode {
    ColdStart,
    Restore(Box<RestoreSpec>),
}

impl StartMode {
    fn as_restore(&self) -> Option<&RestoreSpec> {
        match self {
            Self::ColdStart => None,
            Self::Restore(restore) => Some(restore),
        }
    }

    fn as_restore_mut(&mut self) -> Option<&mut RestoreSpec> {
        match self {
            Self::ColdStart => None,
            Self::Restore(restore) => Some(restore),
        }
    }

    fn is_restore(&self) -> bool {
        matches!(self, Self::Restore(_))
    }
}

/// Exact tools image required by a CRIU restore (processes `mmap` `envd` & `busybox` from it).
#[derive(Clone, Debug)]
enum RestoreTools {
    Config(PathBuf),
    Release(String),
}

/// Parameters specific to restoring a CRIU checkpoint (snapshot, pause, or full fork).
struct RestoreSpec {
    pub criu_dir: PathBuf,
    pub tools: RestoreTools,
    pub rootfs_virtual_size: Option<u64>,
    pub envd_port: u16,
    /// Set for snapshot launches; `None` for pause resumes and fork children.
    pub snapshot_dump: Option<SnapshotDump>,
    /// True when the restored sandbox gets a new identity and rotates `envd`'s access token.
    pub new_identity: bool,
    /// Holds cached snapshot artifacts alive until the sandbox stops.
    pub snapshot_hold: Option<RunnableSnapshot>,
}

/// A committed snapshot's CRIU dump descriptor (self-contained tar or layered chain).
#[derive(Clone, Debug)]
struct SnapshotDump {
    pub key: String,
    pub archive: PathBuf,
    pub layers: Vec<crate::snapshot::DumpLayerRef>,
    pub hot: Vec<crate::snapshot::HotRuns>,
}

/// Per-sandbox network slot, guest netns, and optional userns range / late veth link.
struct SandboxNetworkState {
    policy: Option<SandboxNetworkPolicy>,
    slot: Option<SlotLease>,
    guest_netns: Option<PathBuf>,
    userns: Option<UsernsRange>,
    /// Deferred `(slot_netns, link)` attached once `runc` creates the userns-owned netns.
    late_link: Mutex<Option<(PathBuf, GuestLink)>>,
}

/// Exit status of the foreground OCI runtime process once reaped.
type ExitState = Option<String>;

/// Live runtime child watcher, guest `envd` client, CPU sample state, and startup timings.
struct RunningProcessState {
    exited: Option<watch::Receiver<ExitState>>,
    restore_pid_dir: Option<tempfile::TempDir>,
    envd: Option<EnvdInstance>,
    last_cpu: guest::CpuSample,
    timings: Mutex<StartTimings>,
}

#[derive(Clone, Copy, Debug, Default)]
struct StartTimings {
    queued: Option<Duration>,
    storage: Option<Duration>,
    network: Option<Duration>,
    network_phases: Option<NetworkPhases>,
    dump: Option<(Duration, DumpSource)>,
    spawn: Option<Duration>,
}

#[derive(Clone, Copy, Debug, Default)]
struct NetworkPhases {
    slot: Duration,
    netns: Duration,
    veth: Duration,
    warm_slots: usize,
}

pub struct ContainerSandbox {
    id: SandboxId,
    container_id: String,
    work_dir: PathBuf,
    node: Arc<ContainerNodeContext>,
    profile: SandboxProfile,
    mode: StartMode,
    resources: SandboxResources,
    custom_extension_params: Option<CustomExtensionParams>,
    storage: SandboxStorage,
    network: SandboxNetworkState,
    process: RunningProcessState,
    lineage: DumpLineage,
}

impl ContainerSandbox {
    fn from_profile(
        node: Arc<ContainerNodeContext>,
        profile: SandboxProfile,
        mode: StartMode,
        shared_pages: bool,
        layers: layers::LayerRefs,
    ) -> Self {
        let id = profile.launch.sandbox_id;
        let work_dir = node.paths.work_base.join(id.to_string());
        let resources = profile.build_spec.resources;
        let custom_extension_params = profile.launch.custom_extension_params.clone();
        let network_policy = profile.launch.network.clone();
        Self {
            id,
            container_id: format!("{CONTAINER_PREFIX}{id}"),
            work_dir,
            node,
            profile,
            mode,
            resources,
            custom_extension_params,
            storage: SandboxStorage::new(layers),
            network: SandboxNetworkState {
                policy: network_policy,
                slot: None,
                guest_netns: None,
                userns: None,
                late_link: Mutex::new(None),
            },
            process: RunningProcessState {
                exited: None,
                restore_pid_dir: None,
                envd: None,
                last_cpu: Default::default(),
                timings: Mutex::new(StartTimings::default()),
            },
            lineage: DumpLineage::new(shared_pages),
        }
    }

    fn log_path(&self) -> PathBuf {
        self.work_dir.join("container.log")
    }

    fn cgroups_path(&self) -> String {
        format!("{CGROUP_PARENT}/{}", self.container_id)
    }

    fn cgroup_dir(&self) -> PathBuf {
        PathBuf::from(format!("/sys/fs/cgroup{}", self.cgroups_path()))
    }

    fn criu_work_dir(&self) -> PathBuf {
        self.work_dir.join("criu")
    }

    fn criu_config(&self) -> Option<PathBuf> {
        let config = self.work_dir.join(bundle::CRIU_CONFIG);
        config.exists().then_some(config)
    }

    fn envd_port(&self) -> u16 {
        self.mode
            .as_restore()
            .map_or(self.node.app_config.tools.control_plane_port, |restore| {
                restore.envd_port
            })
    }

    fn has_exited(&self) -> bool {
        self.process
            .exited
            .as_ref()
            .is_some_and(|exited| exited.borrow().is_some())
    }

    /// Pre-flight check before freezing processes for a snapshot or full fork.
    fn check_capture(&self, restored: &str) -> Result<()> {
        if let Some(attached) = self.storage.writable_attached_drive() {
            bail!(
                "it has writable attached drive '{}'",
                attached.drive.drive_id()
            );
        }
        if self.profile.launch.envd_access_token.is_some() {
            if !self.profile.auth_mount {
                bail!(
                    "it is secure and was started before {restored} could take its own access \
                     token; recreate it"
                );
            }
            if !self.storage.tools_envd_has_patch(fork::ACCESS_TOKEN_PATCH) {
                bail!(
                    "it is secure, and its tools image's envd lacks the {} patch that hands \
                     {restored} its own access token (tools 0.1.2 or later)",
                    fork::ACCESS_TOKEN_PATCH
                );
            }
        }
        Ok(())
    }

    /// Runs a live CRIU pre-dump into `<criu_dir>/pre` when anonymous memory
    /// meets `container.pre_dump_min_mb`. Failures fall back to a full dump.
    async fn pre_dump(&self, criu_dir: &Path) -> Option<Duration> {
        let min = self
            .node
            .app_config
            .container
            .pre_dump_min_mb
            .saturating_mul(1 << 20);
        if min > 0 {
            match guest::anon_bytes(&self.cgroup_dir()) {
                Ok(anon) if anon >= min => {}
                Ok(_) => return None,
                Err(err) => {
                    debug!(
                        container = %self.container_id,
                        error = %format_args!("{err:#}"),
                        "cannot size the processes' memory; dumping without a pre-dump"
                    );
                    return None;
                }
            }
        }
        let started = Instant::now();
        let dir = criu_dir.join(PRE_DUMP_DIR);
        match self
            .node
            .runtime
            .pre_dump(
                &self.container_id,
                &dir,
                &self.criu_work_dir().join(PRE_DUMP_DIR),
            )
            .await
        {
            Ok(()) => Some(started.elapsed()),
            Err(err) => {
                warn!(
                    container = %self.container_id,
                    error = %format_args!("{err:#}"),
                    "pre-dump failed; dumping everything while frozen"
                );
                if let Err(err) = std::fs::remove_dir_all(&dir) {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        warn!(dump = %dir.display(), error = %err, "failed to remove a failed pre-dump");
                    }
                }
                None
            }
        }
    }

    /// Thaws frozen filesystems and resumes cgroup-paused container processes.
    /// Never resumes processes if thawing a filesystem failed.
    async fn thaw_paused(&mut self) -> Result<()> {
        self.storage.thaw_frozen()?;
        self.node.runtime.resume(&self.container_id).await
    }

    /// Dumps a cgroup-paused container into `root` and seals rootfs + drives
    /// into durable paused artifacts while processes stay frozen.
    async fn capture_paused(
        &mut self,
        root: &Path,
        parent: Option<&str>,
    ) -> SandboxCaptureResult<ContainerPausedState> {
        let tools_image_config = self.storage.tools_image_config()?;
        let criu_dir = root.join("criu");
        self.node
            .runtime
            .checkpoint(
                &self.container_id,
                &criu_dir,
                &self.criu_work_dir(),
                parent,
                self.criu_config().as_deref(),
            )
            .await
            .context("dump container processes")
            .map_err(SandboxCaptureError::recoverable)?;
        chain::materialize_parent(&criu_dir)
            .context("keep the dump's parent with it")
            .map_err(SandboxCaptureError::recoverable)?;
        self.node
            .restores
            .dumps
            .materialize_lazy(&criu_dir)
            .await
            .context("keep the dump's lazily fetched pages with it")
            .map_err(SandboxCaptureError::recoverable)?;
        super::failpoint::fail("container-pause-seal", None)
            .map_err(SandboxCaptureError::recoverable)?;

        let (rootfs_image_config, extra_drives) = self
            .storage
            .seal_paused_filesystems(&self.work_dir, &self.node.paths.layers_base, root)
            .await?;

        Ok(ContainerPausedState {
            version: paused::STATE_VERSION,
            runtime: self.node.runtime.binary().to_owned(),
            criu_dir,
            rootfs_image_config,
            rootfs_virtual_size: self.storage.rootfs_virtual_size,
            tools_image_config,
            extra_drives,
            resources: self.resources,
            context: self.profile.build_spec.context.clone(),
            snapshot_id: self.profile.launch.snapshot_id.clone(),
            env_vars: self.profile.launch.env_vars.clone(),
            network: self.network.policy.clone(),
            custom_extension_params: self.custom_extension_params.clone(),
            envd_port: self.envd_port(),
            auth_mount: self.profile.auth_mount,
            user_namespace: self.profile.user_namespace,
            dump_scope: self.profile.dump_scope.clone(),
        })
    }

    /// Captures processes, writable volumes, and rootfs in one frozen window
    /// for a full fork, then resumes the source sandbox.
    async fn capture_for_fork(&mut self) -> SandboxCaptureResult<fork::ContainerForkCapture> {
        let tools_image_config = self.storage.tools_image_config()?;
        let dir = fork::CaptureDir::create(&self.node.paths.captures_base)
            .map_err(SandboxCaptureError::recoverable)?;
        let (criu_dir, rootfs_image_config, _, _) = self
            .capture_frozen(dir.path(), "container-fork-seal", "a full fork", false)
            .await?;
        if self.lineage.shared_pages() {
            match self.node.restores.dumps.link(&criu_dir) {
                Ok(lease) => self.lineage.rebase(
                    &self.container_id,
                    &self.node,
                    self.profile.dump_scope.as_ref(),
                    lease,
                ),
                Err(err) => warn!(
                    container = %self.container_id,
                    error = %format_args!("{err:#}"),
                    "cannot build later dumps on the fork's; they write copied memory whole"
                ),
            }
        }
        let drives = self
            .storage
            .drives
            .iter()
            .map(|attached| {
                Ok(fork::CapturedDrive {
                    drive: attached
                        .drive
                        .try_with_virtual_size(attached.runtime.actual_virtual_size)?,
                    per_child: attached.drive.is_volume(),
                })
            })
            .collect::<Result<Vec<_>>>()
            .map_err(SandboxCaptureError::recoverable)?;
        Ok(fork::ContainerForkCapture {
            layers: std::sync::Mutex::new(self.storage.layers.inherit()),
            dir,
            criu_dir,
            rootfs_image_config,
            rootfs_virtual_size: self.storage.rootfs_virtual_size,
            tools_image_config,
            envd_port: self.envd_port(),
            auth_mount: self.profile.auth_mount,
            user_namespace: self.profile.user_namespace,
            dump_scope: self.profile.dump_scope.clone(),
            drives,
            build_spec: self.profile.build_spec.clone(),
            snapshot_id: self.profile.launch.snapshot_id.clone(),
            env_vars: self.profile.launch.env_vars.clone(),
            network: self.network.policy.clone(),
            custom_extension_params: self.custom_extension_params.clone(),
            node: Arc::clone(&self.node),
        })
    }

    /// Freezes processes, checkpoints with CRIU into `<dir>/criu`, and seals
    /// writable volumes + rootfs in the same frozen window, then thaws both.
    async fn capture_frozen(
        &mut self,
        dir: &Path,
        failpoint: &str,
        purpose: &str,
        collect_hot: bool,
    ) -> SandboxCaptureResult<(
        PathBuf,
        PathBuf,
        hotset::VirtualPages,
        Vec<(String, PathBuf)>,
    )> {
        self.storage.refuse_writable_attached_drives()?;
        if self.has_exited() {
            return Err(SandboxCaptureError::terminal(anyhow!(
                "container sandbox {} has exited",
                self.id
            )));
        }
        let criu_dir = dir.join("criu");
        self.lineage.adopt_merge(
            &self.container_id,
            &self.node,
            self.profile.dump_scope.as_ref(),
        );
        let shared_parent = self
            .lineage
            .shared_parent(&self.container_id, &criu_dir)
            .map_err(SandboxCaptureError::recoverable)?;
        let pre_dump = match shared_parent {
            Some(_) => None,
            None => self.pre_dump(&criu_dir).await,
        };
        let parent = shared_parent.as_deref().or(pre_dump.map(|_| PRE_DUMP_DIR));
        let criu_config = self.criu_config();

        #[derive(Default)]
        struct FrozenPhases {
            pause: Option<Duration>,
            checkpoint: Option<Duration>,
            filesystems: Option<Duration>,
            seal: Option<Duration>,
            restack: Option<Duration>,
            thaw: Option<Duration>,
        }

        let mut phases = FrozenPhases::default();
        let frozen_started = Instant::now();
        let mut dumped = None;
        let mut hot = hotset::VirtualPages::new();
        self.node
            .runtime
            .pause(&self.container_id)
            .await
            .map_err(SandboxCaptureError::recoverable)?;
        phases.pause = Some(frozen_started.elapsed());

        let sealed = async {
            let phase = Instant::now();
            self.node
                .runtime
                .checkpoint(
                    &self.container_id,
                    &criu_dir,
                    &self.criu_work_dir(),
                    parent,
                    criu_config.as_deref(),
                )
                .await
                .context("dump container processes")
                .map_err(SandboxCaptureError::recoverable)?;
            phases.checkpoint = Some(phase.elapsed());
            dumped = Some(frozen_started.elapsed());
            if collect_hot {
                let cgroup = self.cgroup_dir();
                let root = self.node.paths.dump_cache_base.clone();
                match tokio::task::spawn_blocking(move || hotset::collect_virtual(&cgroup, &root))
                    .await
                {
                    Ok(pages) => hot = pages,
                    Err(error) => {
                        warn!(container = %self.container_id, %error, "hot set collection failed")
                    }
                }
            }
            super::failpoint::fail(failpoint, None).map_err(SandboxCaptureError::recoverable)?;
            let phase = Instant::now();
            self.storage
                .freeze_mounts(&self.work_dir, FreezeTargets::VolumesAndRootfs)
                .map_err(SandboxCaptureError::recoverable)?;
            phases.filesystems = Some(phase.elapsed());
            let phase = Instant::now();
            let sealed_volumes = self
                .storage
                .seal_volumes()
                .await
                .map_err(SandboxCaptureError::from)?;
            phases.seal = Some(phase.elapsed());
            let phase = Instant::now();
            let restacked = self
                .storage
                .restack_rootfs(&self.node.paths.layers_base)
                .await;
            phases.restack = Some(phase.elapsed());
            restacked.map(|rootfs| (rootfs, sealed_volumes))
        }
        .await;

        let phase = Instant::now();
        let resumed = self.thaw_paused().await;
        phases.thaw = Some(phase.elapsed());
        let frozen = frozen_started.elapsed();
        let (rootfs_image_config, sealed_volumes) = match sealed {
            Ok(captured) => {
                resumed.map_err(SandboxCaptureError::terminal)?;
                captured
            }
            Err(err) => return Err(capture_failure(err, resumed)),
        };
        chain::materialize_parent(&criu_dir)
            .context("keep the dump's parent with it")
            .map_err(SandboxCaptureError::recoverable)?;
        info!(
            container = %self.container_id,
            capture = %dir.display(),
            shared_parent = shared_parent.is_some(),
            pre_dump = pre_dump.is_some(),
            pre_dump_ms = millis(pre_dump),
            frozen_ms = millis(Some(frozen)),
            dump_ms = millis(dumped),
            seal_ms = millis(dumped.map(|dumped| frozen.saturating_sub(dumped))),
            runtime_pause_ms = millis(phases.pause),
            checkpoint_ms = millis(phases.checkpoint),
            filesystems_ms = millis(phases.filesystems),
            seal_volumes_ms = millis(phases.seal),
            restack_ms = millis(phases.restack),
            thaw_ms = millis(phases.thaw),
            "container captured for {purpose}"
        );
        Ok((criu_dir, rootfs_image_config, hot, sealed_volumes))
    }

    fn snapshot_manifest(
        &self,
        archive: &Path,
        rootfs_image_config: PathBuf,
        dump_id: &str,
        dump_layers: Vec<crate::snapshot::DumpLayerRef>,
        hot: Vec<crate::snapshot::HotRuns>,
    ) -> Result<SandboxSnapshotManifest> {
        let rootfs_virtual_size = self
            .storage
            .rootfs_virtual_size
            .context("container rootfs size is unknown")?;
        let sized = self
            .storage
            .drives
            .iter()
            .map(|attached| {
                attached
                    .drive
                    .try_with_virtual_size(attached.runtime.actual_virtual_size)
            })
            .collect::<Result<Vec<_>>>()?;
        let attached: Vec<_> = sized
            .iter()
            .filter(|drive| !drive.is_volume())
            .cloned()
            .collect();
        let section = crate::snapshot::ContainerSnapshotSection {
            runtime: self.node.runtime.binary().to_owned(),
            tools_version: snapshot::tools_version(self.storage.tools_mount()?)?,
            envd_port: self.envd_port(),
            auth_mount: self.profile.auth_mount,
            user_namespace: self.profile.user_namespace,
            resources: self.resources,
            mounts: snapshot::mounts_of(&sized),
            dump_id: Some(dump_id.to_owned()),
            dump_layers,
            hot,
        };
        SandboxSnapshotManifest::new(
            crate::snapshot::CONTAINER_BACKEND,
            archive,
            PathBuf::new(),
            0,
            rootfs_image_config,
            rootfs_virtual_size,
            &attached,
        )?
        .with_container(section)
    }

    /// Filesystem-only fork child stacked on `image_config` with fresh processes.
    fn fork_child(&self, image_config: &Path, spec: &SandboxForkSpec) -> ContainerSandbox {
        let mut extra_drives: Vec<ExtraDrive> = self
            .profile
            .build_spec
            .extra_drives
            .iter()
            .filter(|drive| !drive.is_volume())
            .cloned()
            .collect();
        extra_drives.extend(spec.extra_drives.iter().cloned());
        let build_spec = FreshSandboxBuildSpec {
            backend: self.profile.build_spec.backend,
            image_config_path: image_config.to_path_buf(),
            context: self.profile.build_spec.context.clone(),
            resources: self.resources,
            extra_drives,
            extra_boot_args: None,
        };
        let launch = SandboxLaunchConfig {
            sandbox_id: spec.sandbox_id,
            snapshot_id: self.profile.launch.snapshot_id.clone(),
            env_vars: self.profile.launch.env_vars.clone(),
            network: self.network.policy.clone(),
            custom_extension_params: self.custom_extension_params.clone(),
            envd_access_token: spec.envd_access_token.clone(),
            ..Default::default()
        };
        let profile = SandboxProfile {
            build_spec,
            launch,
            auth_mount: true,
            user_namespace: self.node.fresh_user_namespace(),
            dump_scope: self.profile.dump_scope.clone(),
        };
        ContainerSandbox::from_profile(
            Arc::clone(&self.node),
            profile,
            StartMode::ColdStart,
            false,
            self.storage.layers.inherit(),
        )
    }

    async fn prepare_network(
        policy: Option<SandboxNetworkPolicy>,
        guest_netns: Option<PathBuf>,
    ) -> Result<(SlotLease, NetworkPhases)> {
        let manager = NetworkManager::global();
        let mut phases = NetworkPhases {
            warm_slots: manager.warm_slots(),
            ..Default::default()
        };
        let started = Instant::now();
        let slot = manager
            .allocate_configured(policy)
            .await
            .context("allocate network slot")?;
        phases.slot = started.elapsed();
        if let Some(path) = guest_netns {
            let started = Instant::now();
            tokio::task::spawn_blocking(move || netns::create_netns(&path))
                .await
                .context("join container namespace creation")??;
            phases.netns = started.elapsed();
        }
        Ok((slot, phases))
    }

    async fn attach_network(&mut self, slot: SlotLease, guest_netns: PathBuf) -> Result<GuestLink> {
        let link = GuestLink::for_slot(&slot, slot.has_tap());
        let slot_netns = slot.namespace_path();
        let slot_index = slot.idx;
        self.network.slot = Some(slot);

        if self.profile.user_namespace {
            let base = self.node.app_config.container.userns_base;
            self.network.userns = Some(UsernsRange::for_slot(base, slot_index)?);
            *self.network.late_link.get_mut().unwrap() = Some((slot_netns, link));
            return Ok(link);
        }
        tokio::task::spawn_blocking(move || netns::attach_guest(&slot_netns, &guest_netns, link))
            .await
            .context("join container network setup")??;
        Ok(link)
    }

    async fn attach_late_network(&self, restored_pid: Option<u32>) -> Result<()> {
        let Some((slot_netns, link)) = self.network.late_link.lock().unwrap().take() else {
            return Ok(());
        };
        let guest_netns = self
            .network
            .guest_netns
            .clone()
            .context("container has no netns path")?;
        let started = Instant::now();
        let pid = match restored_pid {
            Some(pid) => pid,
            None => loop {
                if let Some(pid) = self.node.runtime.init_pid(&self.container_id).await? {
                    break pid;
                }
                tokio::time::sleep(RESTORE_POLL).await;
            },
        };
        tokio::task::spawn_blocking(move || -> Result<()> {
            netns::bind_netns(Path::new(&format!("/proc/{pid}/ns/net")), &guest_netns)?;
            netns::attach_guest(&slot_netns, &guest_netns, link)
        })
        .await
        .context("join container network setup")??;
        debug!(
            container = %self.container_id,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "network attached to the runtime's namespace"
        );
        Ok(())
    }

    fn share_pages_options(&self) -> Result<bundle::SharePages> {
        let config = &self.node.app_config.container;
        let root = &self.node.paths.dump_cache_base;
        std::fs::create_dir_all(root).with_context(|| format!("create {}", root.display()))?;
        Ok(bundle::SharePages {
            stamp: self.work_dir.join(SHARE_STAMP),
            guard: config.shared_pages_discard == SharedPagesDiscard::Fail,
            min_vma_pages: config.shared_pages_min_vma_mb.saturating_mul(256),
            root_map: config.shared_pages_root_map,
            upper_map: config.shared_pages_upper_map,
            images_root: std::fs::canonicalize(root)
                .with_context(|| format!("resolve {}", root.display()))?,
        })
    }

    fn start_runtime(&mut self) -> Result<()> {
        let criu_work = self.criu_work_dir();
        let mut child = match self.mode.as_restore() {
            Some(restore) => {
                super::failpoint::fail("container-restore", None)?;
                if self.node.app_config.container.restore_pid_file && self.node.runtime.is_runc() {
                    self.process.restore_pid_dir = Some(
                        tempfile::Builder::new()
                            .prefix("restore-pid-")
                            .tempdir_in(&self.work_dir)
                            .context("create private directory for runc's restore PID file")?,
                    );
                }
                let pid_file = self
                    .process
                    .restore_pid_dir
                    .as_ref()
                    .map(|dir| dir.path().join("init.pid"));
                self.node.runtime.restore(
                    &self.work_dir,
                    &self.container_id,
                    &restore.criu_dir,
                    &criu_work,
                    pid_file.as_deref(),
                )?
            }
            None => self.node.runtime.run(&self.work_dir, &self.container_id)?,
        };
        let log = logfile::LogFile::new(self.log_path());
        if let Some(stdout) = child.stdout.take() {
            logfile::spawn_pump(stdout, Arc::clone(&log));
        }
        if let Some(stderr) = child.stderr.take() {
            logfile::spawn_pump(stderr, log);
        }
        let (tx, rx) = watch::channel(None);
        let container = self.container_id.clone();
        tokio::spawn(async move {
            let exit = match child.wait().await {
                Ok(status) => status.to_string(),
                Err(err) => format!("wait failed: {err}"),
            };
            debug!(container = %container, %exit, "container runtime exited");
            let _ = tx.send(Some(exit));
        });
        self.process.exited = Some(rx);
        Ok(())
    }

    fn hand_over_access_token(&self) -> Result<()> {
        if !self.profile.auth_mount {
            return Ok(());
        }
        let token = self
            .profile
            .launch
            .envd_access_token
            .as_ref()
            .map_or("", EnvdAccessToken::expose);
        use sha2::Digest;
        let hash = hex::encode(sha2::Sha512::digest(token.as_bytes()));
        std::fs::write(
            self.work_dir
                .join(bundle::AUTH_DIR)
                .join(bundle::ACCESS_TOKEN_HASH),
            hash,
        )
        .context("write the access token hash for a restored envd")
    }

    async fn prepare_restore_dump(&mut self, timings: &mut StartTimings) -> Result<()> {
        let shared_pages = self.lineage.shared_pages();
        let scope = self.profile.dump_scope.clone();
        let node = Arc::clone(&self.node);
        let container_id = self.container_id.clone();

        if let Some(restore) = self.mode.as_restore_mut() {
            if let Some(dump) = &restore.snapshot_dump {
                let phase = Instant::now();
                let dumps = &node.restores.dumps;
                let key = dumps::scoped(scope.as_ref(), &dump.key);
                let lease = if dump.layers.is_empty() {
                    dumps.acquire(&key, &dump.archive).await
                } else if let Some(kept) = dumps.existing(&key) {
                    Ok(kept)
                } else {
                    dumps
                        .acquire_chain(&dump.layers, &dump.hot, scope.as_ref())
                        .await
                }
                .context("unpack the snapshot's process dump")?;
                restore.criu_dir = lease.path().to_path_buf();
                timings.dump = Some((phase.elapsed(), lease.source()));
                self.lineage.set_initial_dump(lease);
                if shared_pages {
                    self.lineage
                        .start_flatten(&container_id, &node, scope.as_ref());
                }
            } else if shared_pages {
                let phase = Instant::now();
                let lease = node.restores.dumps.link(&restore.criu_dir)?;
                restore.criu_dir = lease.path().to_path_buf();
                timings.dump = Some((phase.elapsed(), lease.source()));
                self.lineage.set_initial_dump(lease);
                self.lineage
                    .start_flatten(&container_id, &node, scope.as_ref());
            }
        }
        Ok(())
    }

    async fn start_inner(&mut self) -> Result<()> {
        let node = Arc::clone(&self.node);
        let config = &node.app_config;
        if self.profile.user_namespace && !node.runtime.is_runc() {
            bail!(
                "this sandbox runs in a user namespace, which only runc supports; \
                 this node runs {}",
                node.runtime.binary()
            );
        }
        let mut timings = StartTimings::default();
        let is_restore = self.mode.is_restore();
        if is_restore {
            let queued = Instant::now();
            let permit = Arc::clone(&self.node.restores.gate)
                .acquire_owned()
                .await
                .context("the node's restore gate is closed")?;
            self.lineage.set_restore_permit(permit);
            timings.queued = Some(queued.elapsed());
        }
        std::fs::create_dir_all(&self.work_dir)
            .with_context(|| format!("create {}", self.work_dir.display()))?;
        let guest_netns = self.work_dir.join("netns");
        self.network.guest_netns = Some(guest_netns.clone());

        let network_fut = Self::prepare_network(
            self.network.policy.clone(),
            (!self.profile.user_namespace).then(|| guest_netns.clone()),
        );
        let storage_fut = self.storage.attach(
            &self.node,
            &self.work_dir,
            &self.profile.build_spec,
            self.mode.as_restore(),
        );
        let (storage, network) = tokio::join!(storage_fut, network_fut);
        timings.storage = Some(storage?);
        let (slot, mut phases) = network?;
        let phase = Instant::now();
        let link = self.attach_network(slot, guest_netns).await?;
        if !self.profile.user_namespace {
            phases.veth = phase.elapsed();
        }
        timings.network = Some(phases.slot + phases.netns + phases.veth);
        timings.network_phases = Some(phases);
        if let Some(range) = self.network.userns {
            self.storage.idmap_mounts(&self.work_dir, range)?;
        }

        let dns = self
            .network
            .slot
            .as_ref()
            .map(|slot| slot.guest_dns_server())
            .context("network slot missing")?;
        let cgroups_path = self.cgroups_path();
        let share_pages = (is_restore && self.lineage.shared_pages())
            .then(|| self.share_pages_options())
            .transpose()?;
        let block_devices = self.storage.block_devices()?;
        let envd_port = self.envd_port();
        bundle::write_bundle(&BundleSpec {
            work_dir: &self.work_dir,
            tools_mount: self.storage.tools_mount()?,
            hostname: HOSTNAME,
            guest_ip: link.guest_ip,
            nameservers: &[dns],
            resources: self.resources,
            pids_limit: DEFAULT_PIDS_LIMIT,
            envd_port,
            cgroups_path: &cgroups_path,
            drives: &self.storage.drive_binds(),
            restore: is_restore,
            share_pages: share_pages.as_ref(),
            auth: self.profile.auth_mount,
            userns: self.network.userns,
            apparmor_profile: config.container.apparmor_profile.as_deref(),
            io: bundle::IoLimits::from_config(&config.container),
            block_devices: &block_devices,
            lxcfs_root: config.container.lxcfs_root.as_deref(),
            network_lock_skip: self.node.caps.network_lock_skip,
        })?;
        if self.mode.as_restore().is_some_and(|r| r.new_identity) {
            self.hand_over_access_token()?;
        }
        self.prepare_restore_dump(&mut timings).await?;

        let phase = Instant::now();
        self.start_runtime()?;
        timings.spawn = Some(phase.elapsed());
        *self.process.timings.get_mut().unwrap() = timings;

        let host_ip = self.host_interaction_ip().context("network slot missing")?;
        self.process.envd = Some(EnvdInstance::new(
            format!("http://{host_ip}:{envd_port}"),
            self.profile.launch.envd_access_token.clone(),
        ));
        info!(
            container = %self.container_id,
            work_dir = %self.work_dir.display(),
            restored = is_restore,
            "container started"
        );
        Ok(())
    }

    async fn wait_restored(&self) -> Result<Option<u32>> {
        let pid_file = self
            .process
            .restore_pid_dir
            .as_ref()
            .map(|dir| dir.path().join("init.pid"));
        loop {
            if let Some(path) = &pid_file {
                if let Some(pid) = runtime::read_restore_pid(path).await? {
                    return Ok(Some(pid));
                }
            } else if self
                .node
                .runtime
                .status(&self.container_id)
                .await?
                .as_deref()
                == Some("running")
            {
                return Ok(None);
            }
            tokio::time::sleep(RESTORE_POLL).await;
        }
    }

    async fn ready_inner(&self) -> Result<()> {
        let config = &self.node.app_config;
        let envd = self
            .process
            .envd
            .as_ref()
            .context("container has not started")?;
        let mut exited = self
            .process
            .exited
            .clone()
            .context("container has not started")?;
        let timeout = Duration::from_secs(config.envd.init_timeout_secs);
        let started = Instant::now();
        let restored = Mutex::new(None);
        let is_restore = self.mode.is_restore();

        let ready = tokio::time::timeout(timeout, async {
            let poll = Duration::from_millis(config.envd.poll_ms);
            if !is_restore {
                self.attach_late_network(None).await?;
                return envd.wait_for_ready(timeout, poll).await;
            }
            let pid = self.wait_restored().await?;
            self.attach_late_network(pid).await?;
            self.lineage.finish_restore_turn();
            *restored.lock().unwrap() = Some(started.elapsed());
            let remaining = timeout.saturating_sub(started.elapsed());
            envd.wait_for_ready_probing(remaining, poll, RESTORE_FIRST_PROBE)
                .await
        });
        tokio::select! {
            result = ready => result.map_err(|_| {
                anyhow!("container was not ready within {}s", timeout.as_secs())
            })??,
            changed = exited.wait_for(Option::is_some) => {
                let exit = changed
                    .map(|exit| exit.clone().unwrap_or_default())
                    .unwrap_or_else(|_| "unknown".to_owned());
                let criu = if is_restore {
                    runtime::criu_errors(&self.criu_work_dir().join("restore.log"))
                } else {
                    String::new()
                };
                if !criu.is_empty() {
                    bail!("container restore failed ({exit}): criu: {criu}");
                }
                bail!(
                    "container exited before envd was ready ({exit}); see {}",
                    self.log_path().display()
                );
            }
        }
        self.storage.notify_devices_ready().await;

        let context = &self.profile.build_spec.context;
        let mut env_vars: HashMap<String, String> = context.env_vars.clone();
        if let Some(launch_env) = &self.profile.launch.env_vars {
            env_vars.extend(launch_env.clone());
        }
        let answered = started.elapsed();
        let init = envd
            .init(
                (!env_vars.is_empty()).then_some(env_vars),
                Some(context.workdir.clone()),
                context.user.clone(),
            )
            .await;
        if self.mode.as_restore().is_some_and(|r| r.new_identity) {
            const NEEDS_PATCH: &str = "envd must be built with the tools image's \
                                       access-token-hash-file patch";
            init.with_context(|| {
                format!("initialize the restored envd with this sandbox's token ({NEEDS_PATCH})")
            })?;
            envd.verify_access_token().await.with_context(|| {
                format!("hand the restored envd this sandbox's token ({NEEDS_PATCH})")
            })?;
        } else {
            init.context("initialize envd")?;
        }

        let restored = *restored.lock().unwrap();
        let timings = *self.process.timings.lock().unwrap();
        let (dump_ms, dump_cache) = timings.dump.map_or((-1, "none"), |(elapsed, source)| {
            (elapsed.as_millis() as i64, source.as_str())
        });
        let (lazy_fetched_bytes, lazy_demand_bytes) = self.lineage.lazy_counters();
        info!(
            container = %self.container_id,
            restored = is_restore,
            shared_pages = self.lineage.shared_pages(),
            queued_ms = millis(timings.queued),
            storage_ms = millis(timings.storage),
            network_ms = millis(timings.network),
            slot_ms = millis(timings.network_phases.map(|phases| phases.slot)),
            netns_ms = millis(timings.network_phases.map(|phases| phases.netns)),
            veth_ms = millis(timings.network_phases.map(|phases| phases.veth)),
            warm_slots = timings.network_phases.map_or(-1, |phases| phases.warm_slots as i64),
            dump_ms,
            dump_cache,
            spawn_ms = millis(timings.spawn),
            restore_ms = millis(restored),
            envd_ms = millis(Some(answered.saturating_sub(restored.unwrap_or_default()))),
            init_ms = millis(Some(started.elapsed().saturating_sub(answered))),
            lazy_fetched_bytes,
            lazy_demand_bytes,
            "container ready"
        );
        Ok(())
    }

    async fn wait_out_blocked_io(&self, exited: &mut watch::Receiver<ExitState>) -> bool {
        let started = Instant::now();
        let mut logged = false;
        while started.elapsed() < STOP_IO_GRACE {
            if exited.borrow().is_some() {
                return true;
            }
            let tasks = cgroup_task_states(&self.cgroup_dir());
            if tasks.is_empty() || tasks.iter().any(|task| !task.dying_or_blocked()) {
                return exited.borrow().is_some();
            }
            if !logged {
                logged = true;
                warn!(
                    container = %self.container_id,
                    tasks = ?tasks,
                    "killed container is blocked in I/O; waiting for it to exit"
                );
            }
            let _ = tokio::time::timeout(STOP_IO_POLL, exited.wait_for(Option::is_some)).await;
        }
        exited.borrow().is_some()
    }

    async fn stop_inner(&mut self) -> Result<()> {
        // Release the restore gate immediately, but keep mapped dump leases
        // alive until container processes have exited so live FUSE mmaps do
        // not fault on ENOENT during teardown.
        self.lineage.release_restore_permit();
        if let Some(envd) = self.process.envd.take() {
            envd.invalidate();
        }
        let mut failures = Vec::new();
        let mut processes_exited = true;
        if let Some(mut exited) = self.process.exited.take() {
            if exited.borrow().is_none() {
                // Thaw frozen volumes first so processes blocked in writeback can receive SIGKILL.
                if let Err(err) = self.storage.thaw_frozen() {
                    failures.push(format!("{err:#}"));
                }
                if let Err(err) = self.node.runtime.kill(&self.container_id, "KILL").await {
                    failures.push(format!("kill: {err:#}"));
                }
                if tokio::time::timeout(STOP_TIMEOUT, exited.wait_for(Option::is_some))
                    .await
                    .is_err()
                    && !self.wait_out_blocked_io(&mut exited).await
                {
                    processes_exited = false;
                    self.process.exited = Some(exited);
                    failures.push(format!(
                        "container did not exit within {}s",
                        STOP_TIMEOUT.as_secs()
                    ));
                }
            }
        }
        if let Err(err) = self.node.runtime.delete(&self.container_id).await {
            failures.push(format!("delete: {err:#}"));
        }
        if processes_exited {
            self.lineage.release_all();
        }
        if let Some(path) = self.network.guest_netns.take() {
            if let Err(err) = netns::remove_netns(&path) {
                failures.push(format!("{err:#}"));
            }
        }
        if let Some(slot) = self.network.slot.take() {
            // The slot's tap0 was replaced with a veth; destroy instead of pooling.
            match tokio::task::spawn_blocking(move || slot.destroy(false)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => failures.push(format!("destroy network slot: {err:#}")),
                Err(err) => failures.push(format!("join slot teardown: {err}")),
            }
        }
        self.storage.teardown(&mut failures).await;

        if failures.is_empty() {
            if let Some(restore) = self.mode.as_restore_mut() {
                restore.snapshot_hold = None;
            }
            if let Err(err) = std::fs::remove_dir_all(&self.work_dir) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    failures.push(format!("remove work directory: {err}"));
                }
            }
        }
        if failures.is_empty() {
            debug!(container = %self.container_id, "container stopped");
            Ok(())
        } else {
            Err(anyhow!(
                "stop container {}: {}",
                self.container_id,
                failures.join("; ")
            ))
        }
    }
}

/// A task of a container's cgroup, as `/proc/<pid>/stat` and `wchan` show it.
#[derive(Debug)]
#[allow(dead_code)] // Read through `Debug` in the log.
struct TaskState {
    pid: u32,
    state: char,
    wchan: String,
}

impl TaskState {
    fn dying_or_blocked(&self) -> bool {
        matches!(self.state, 'D' | 'Z' | 'X' | 'x')
    }
}

fn cgroup_task_states(cgroup: &Path) -> Vec<TaskState> {
    let Ok(pids) = std::fs::read_to_string(cgroup.join("cgroup.threads"))
        .or_else(|_| std::fs::read_to_string(cgroup.join("cgroup.procs")))
    else {
        return Vec::new();
    };
    pids.lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .filter_map(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            Some(TaskState {
                pid,
                state: stat_state(&stat)?,
                wchan: std::fs::read_to_string(format!("/proc/{pid}/wchan")).unwrap_or_default(),
            })
        })
        .collect()
}

/// Extracts the single-letter task state after the parenthesized command name in `/proc/<pid>/stat`.
fn stat_state(stat: &str) -> Option<char> {
    stat[stat.rfind(')')? + 1..].trim_start().chars().next()
}

fn millis(duration: Option<Duration>) -> i64 {
    duration.map_or(-1, |duration| duration.as_millis() as i64)
}

#[async_trait]
impl SandboxBackend for ContainerSandbox {
    fn envd(&self) -> Option<Arc<dyn EnvdApi>> {
        self.process.envd.as_ref()?;
        Some(Arc::new(guest::ContainerGuest {
            cgroup: self.cgroup_dir(),
            rootfs: self.work_dir.join("rootfs"),
            log: self.log_path(),
            cpu_count: self.resources.cpu_count,
            last_cpu: Arc::clone(&self.process.last_cpu),
        }))
    }

    async fn start(&mut self) -> Result<()> {
        self.start_nowait().await?;
        self.wait_for_ready().await
    }

    async fn start_nowait(&mut self) -> Result<()> {
        self.start_inner().await
    }

    async fn wait_for_ready(&self) -> Result<()> {
        self.ready_inner().await
    }

    async fn pause(
        &mut self,
        artifact_root: Option<&Path>,
    ) -> SandboxCaptureResult<Arc<dyn PausedSandboxState>> {
        let root = artifact_root
            .context("pausing a container sandbox needs an artifact root")
            .map_err(SandboxCaptureError::recoverable)?;
        if self.has_exited() {
            return Err(SandboxCaptureError::terminal(anyhow!(
                "container sandbox {} has exited",
                self.id
            )));
        }
        self.lineage.adopt_merge(
            &self.container_id,
            &self.node,
            self.profile.dump_scope.as_ref(),
        );
        let shared_parent = self
            .lineage
            .shared_parent(&self.container_id, &root.join("criu"))
            .map_err(SandboxCaptureError::recoverable)?;
        let frozen = Instant::now();
        self.node
            .runtime
            .pause(&self.container_id)
            .await
            .map_err(SandboxCaptureError::recoverable)?;
        match self.capture_paused(root, shared_parent.as_deref()).await {
            Ok(state) => {
                info!(
                    container = %self.container_id,
                    root = %root.display(),
                    shared_parent = shared_parent.is_some(),
                    pre_dump = false,
                    pre_dump_ms = millis(None),
                    capture_ms = millis(Some(frozen.elapsed())),
                    "container paused"
                );
                Ok(Arc::new(state))
            }
            Err(err) => {
                for dir in ["criu", "rootfs", "drives"] {
                    let _ = std::fs::remove_dir_all(root.join(dir));
                }
                let _ = std::fs::remove_dir(root);
                let resumed = self.thaw_paused().await;
                Err(capture_failure(err, resumed))
            }
        }
    }

    async fn resume(&mut self) -> Result<()> {
        self.thaw_paused().await
    }

    async fn snapshot(&mut self) -> SandboxCaptureResult<CapturedSandboxSnapshot> {
        self.snapshot_with(crate::sandbox::SnapshotOptions::default())
            .await
    }

    async fn snapshot_with(
        &mut self,
        options: crate::sandbox::SnapshotOptions,
    ) -> SandboxCaptureResult<CapturedSandboxSnapshot> {
        self.check_capture("a sandbox launched from it")
            .context("cannot snapshot this sandbox")
            .map_err(SandboxCaptureError::recoverable)?;
        let dir = fork::CaptureDir::create(&self.node.paths.captures_base)
            .map_err(SandboxCaptureError::recoverable)?;
        let (layout, remap_hot, compression) = {
            let config = &self.node.app_config.container;
            let layout = options.dump_layout.unwrap_or(config.snapshot_dump_layout);
            let remap_hot = self.lineage.shared_pages()
                && config.dump_lazy_hotset_remap
                && matches!(layout, SnapshotDumpLayout::Chain);
            (layout, remap_hot, config.dump_compression)
        };
        let (criu_dir, rootfs_image_config, hot_pages, sealed_volumes) = self
            .capture_frozen(
                dir.path(),
                "container-snapshot-seal",
                "a snapshot",
                remap_hot,
            )
            .await?;
        let captured_volumes =
            SandboxStorage::stage_volume_snapshots(&sealed_volumes, &dir.path().join("volumes"))
                .await?;
        let hold = layers::LayerHold::new(self.storage.layers.inherit());
        let archive = dir.path().join("criu.tar");
        let dump_id = uuid::Uuid::now_v7().simple().to_string();
        let mut hot = Vec::new();
        let manifest = async {
            let started = Instant::now();
            let dump_layers = match layout {
                SnapshotDumpLayout::SelfContained => {
                    self.node.restores.dumps.materialize_lazy(&criu_dir).await?;
                    let bytes =
                        snapshot::pack(criu_dir.clone(), archive.clone(), compression).await?;
                    info!(
                        container = %self.container_id,
                        pack_ms = started.elapsed().as_millis() as u64,
                        archive_bytes = bytes,
                        compression = ?compression,
                        "container snapshot dump archived"
                    );
                    Vec::new()
                }
                SnapshotDumpLayout::Chain => {
                    dumps::ensure_share_id(&criu_dir)?;
                    let layers = snapshot::dump_layers(
                        &criu_dir,
                        dir.path(),
                        compression == DumpCompression::Zstd,
                    )
                    .await?;
                    snapshot::write_chain_index(&archive, &layers)?;
                    hot = if remap_hot {
                        let dump = criu_dir.clone();
                        let remap_layers = layers.clone();
                        let remap_started = Instant::now();
                        let hot = match tokio::task::spawn_blocking(move || {
                            hotset::remap(&dump, &remap_layers, hot_pages)
                        })
                        .await
                        {
                            Ok(Ok(hot)) => hot,
                            Ok(Err(error)) => {
                                warn!(container = %self.container_id, %error, "hot set remap failed");
                                Vec::new()
                            }
                            Err(error) => {
                                warn!(container = %self.container_id, %error, "hot set remap worker failed");
                                Vec::new()
                            }
                        };
                        info!(
                            container = %self.container_id,
                            files = hot.len(),
                            runs = hot.iter().map(|file| file.runs.len()).sum::<usize>(),
                            pages = hot.iter().flat_map(|file| &file.runs).map(|(_, pages)| pages).sum::<u64>(),
                            elapsed_ms = remap_started.elapsed().as_millis() as u64,
                            remapped = true,
                            "hot set recorded"
                        );
                        hot
                    } else {
                        self.lineage
                            .collect_hot_set(
                                &self.container_id,
                                self.cgroup_dir(),
                                self.node.paths.dump_cache_base.clone(),
                            )
                            .await
                    };
                    let packed: Vec<_> =
                        layers.iter().filter(|l| l.archive_path().is_some()).collect();
                    info!(
                        container = %self.container_id,
                        pack_ms = started.elapsed().as_millis() as u64,
                        levels = layers.len(),
                        levels_packed = packed.len(),
                        packed_bytes = packed.iter().map(|l| l.bytes).sum::<u64>(),
                        chain_bytes = layers.iter().map(|l| l.bytes).sum::<u64>(),
                        compression = ?compression,
                        "container snapshot dump chain layered"
                    );
                    layers
                }
            };
            let manifest = self.snapshot_manifest(
                &archive,
                rootfs_image_config,
                &dump_id,
                dump_layers,
                std::mem::take(&mut hot),
            )?;
            let kept = dumps::scoped(self.profile.dump_scope.as_ref(), &dump_id);
            if self.lineage.shared_pages() {
                match self.node.restores.dumps.adopt_and_lease(&kept, &criu_dir) {
                    Ok(lease) => self.lineage.rebase(
                        &self.container_id,
                        &self.node,
                        self.profile.dump_scope.as_ref(),
                        lease,
                    ),
                    Err(err) => {
                        warn!(
                            dump = %criu_dir.display(),
                            error = %format_args!("{err:#}"),
                            "failed to keep the snapshot dump for launches or rebase; later dumps may write copied memory whole"
                        );
                        std::fs::remove_dir_all(&criu_dir)
                            .with_context(|| format!("remove {}", criu_dir.display()))?;
                    }
                }
            } else if let Err(err) = self.node.restores.dumps.adopt(&kept, &criu_dir) {
                warn!(
                    dump = %criu_dir.display(),
                    error = %format_args!("{err:#}"),
                    "failed to keep the snapshot dump for launches; they will unpack it"
                );
                std::fs::remove_dir_all(&criu_dir)
                    .with_context(|| format!("remove {}", criu_dir.display()))?;
            }
            Ok::<_, anyhow::Error>(manifest)
        }
        .await
        .map_err(SandboxCaptureError::recoverable)?;
        Ok(CapturedSandboxSnapshot::new(manifest, (dir, hold))
            .with_volume_image_configs(captured_volumes))
    }

    async fn snapshot_volumes(&mut self) -> SandboxCaptureResult<()> {
        self.storage.pending_fork_rootfs = None;
        let layers_base = self.node.paths.layers_base.clone();
        let outcome = async {
            self.storage
                .freeze_mounts(&self.work_dir, FreezeTargets::VolumesAndRootfs)
                .map_err(SandboxCaptureError::recoverable)?;
            self.storage
                .seal_volumes()
                .await
                .map(|_| ())
                .map_err(SandboxCaptureError::from)?;
            self.storage.restack_rootfs(&layers_base).await
        }
        .await;
        let image_config = self.storage.finish_frozen(outcome)?;
        self.storage.pending_fork_rootfs = Some(image_config);
        Ok(())
    }

    async fn fork(
        &mut self,
        spec: &[SandboxForkSpec],
    ) -> SandboxCaptureResult<Vec<SandboxForkResult>> {
        self.storage.refuse_writable_attached_drives()?;
        let image_config = match self.storage.pending_fork_rootfs.take() {
            Some(image_config) => image_config,
            None => {
                self.storage
                    .seal_rootfs(&self.work_dir, &self.node.paths.layers_base)
                    .await?
            }
        };
        let children: Vec<_> = spec
            .iter()
            .map(|child| self.fork_child(&image_config, child))
            .collect();
        let started = futures::future::join_all(children.into_iter().map(|mut child| async move {
            match child.start().await {
                Ok(()) => Ok(Box::new(child) as Box<dyn SandboxBackend>),
                Err(err) => {
                    let err = err.context("start forked container");
                    match child.stop().await {
                        Ok(()) => Err(err),
                        Err(stop_err) => {
                            warn!(error = %format_args!("{stop_err:#}"), "failed to stop fork child after start failure");
                            Err(UnstoppedForkChild::error(err, Some(Box::new(child)), &stop_err))
                        }
                    }
                }
            }
        }))
        .await;
        Ok(started)
    }

    fn check_fork(&self, mode: crate::types::SandboxForkMode) -> Result<()> {
        match mode {
            crate::types::SandboxForkMode::Full => self.check_capture("a fork child"),
            crate::types::SandboxForkMode::Filesystem => {
                match self.storage.writable_attached_drive() {
                    Some(attached) => bail!(
                        "it has writable attached drive '{}'",
                        attached.drive.drive_id()
                    ),
                    None => Ok(()),
                }
            }
        }
    }

    fn check_snapshot(&self) -> Result<()> {
        self.check_capture("a sandbox launched from it")
    }

    async fn capture_fork(&mut self) -> SandboxCaptureResult<Box<dyn SandboxForkCapture>> {
        self.storage.pending_fork_rootfs = None;
        Ok(Box::new(self.capture_for_fork().await?))
    }

    async fn capture_rootfs(&mut self) -> SandboxCaptureResult<CapturedRootfs> {
        let image_config = self
            .storage
            .seal_rootfs(&self.work_dir, &self.node.paths.layers_base)
            .await?;
        Ok(CapturedRootfs::new(
            image_config,
            layers::LayerHold::new(self.storage.layers.inherit()),
        ))
    }

    /// Firecracker-only legacy directory capture hook; container snapshots and
    /// template builds always go through [`SandboxBackend::snapshot`].
    async fn capture_to_dir(
        &mut self,
        _at: &Path,
    ) -> SandboxCaptureResult<(SandboxSnapshotManifest, Option<Box<dyn Any + Send>>)> {
        Err(SandboxCaptureError::recoverable(anyhow!(
            "directory-mode template capture is Firecracker-only; container snapshots use SandboxBackend::snapshot()"
        )))
    }

    async fn stop(&mut self) -> Result<()> {
        self.stop_inner().await
    }

    async fn freeze_and_snapshot_volumes(&mut self) -> SandboxCaptureResult<()> {
        let result = match self
            .storage
            .freeze_mounts(&self.work_dir, FreezeTargets::VolumesOnly)
        {
            Ok(()) => self
                .storage
                .seal_volumes()
                .await
                .map(|_| ())
                .map_err(SandboxCaptureError::from),
            Err(err) => Err(SandboxCaptureError::recoverable(err)),
        };
        if let Err(err) = result {
            let thawed = self.storage.thaw_frozen();
            return Err(capture_failure(err, thawed));
        }
        Ok(())
    }

    async fn thaw_volumes(&mut self) -> Result<()> {
        self.storage.thaw_frozen()
    }

    fn host_interaction_ip(&self) -> Option<std::net::Ipv4Addr> {
        self.network
            .slot
            .as_ref()
            .map(|slot| slot.host_interaction_ip)
    }

    fn runtime_info(&self) -> SandboxRuntimeInfo {
        SandboxRuntimeInfo {
            rootfs_virtual_size: self.storage.rootfs_virtual_size,
            runtime_artifacts: self.storage.runtime_artifacts(),
        }
    }

    fn startup_artifacts(&self) -> RuntimeArtifactSet {
        let mut paths = vec![self.profile.build_spec.image_config_path.clone()];
        paths.extend(
            self.profile
                .build_spec
                .extra_drives
                .iter()
                .map(|drive| drive.image_config_path().to_path_buf()),
        );
        RuntimeArtifactSet::from_overlaybd_image_configs(paths)
    }

    async fn update_network_policy(&mut self, policy: Option<SandboxNetworkPolicy>) -> Result<()> {
        match self.network.slot.as_mut() {
            Some(slot) => {
                slot.set_egress_policy(policy.as_ref())
                    .context("configure sandbox network policy")?;
            }
            None if policy.is_some() => bail!("sandbox has no active network slot"),
            None => {}
        }
        self.network.policy = policy;
        Ok(())
    }

    fn update_custom_extension_params(&mut self, params: Option<CustomExtensionParams>) {
        self.custom_extension_params = params;
    }
}

#[async_trait(?Send)]
impl SandboxExecutor for ContainerSandbox {
    fn executor(&self) -> Result<Executor> {
        let envd = self
            .process
            .envd
            .as_ref()
            .context("Sandbox is not running")?;
        Ok(Executor::new(envd.clone()))
    }
}

#[cfg(test)]
mod tests {
    use self::caps::{ContainerNodeCaps, ContainerPaths};
    use self::dumps::NodeRestores;
    use self::runtime::OciRuntime;
    use super::*;

    fn test_factory(root: &Path) -> ContainerSandboxFactory {
        let paths = ContainerPaths {
            work_base: root.join("sandboxes"),
            runtime_root: root.join("runtime"),
            tools_base: root.join("shared-tools"),
            layers_base: root.join("layers"),
            captures_base: root.join("captures"),
            dump_cache_base: root.join("dumps"),
        };
        let app_config = crate::cfg::ConfigManager::global_config().clone();
        let restores =
            NodeRestores::new(&app_config.container, paths.dump_cache_base.clone(), None);
        ContainerSandboxFactory {
            node: Arc::new(ContainerNodeContext {
                app_config,
                runtime: OciRuntime::new("runc", &paths.runtime_root),
                paths,
                caps: ContainerNodeCaps {
                    shared_pages: true,
                    network_lock_skip: false,
                    merge_criu: None,
                },
                restores,
            }),
        }
    }

    #[test]
    fn a_task_state_is_read_past_its_command_name() {
        assert_eq!(stat_state("42 (genlog) D 1 42 42 0 -1"), Some('D'));
        assert_eq!(stat_state("7 (a) b (c)) S 1 7"), Some('S'));
        assert_eq!(stat_state("garbage"), None);
        let blocked = TaskState {
            pid: 1,
            state: 'D',
            wchan: String::new(),
        };
        assert!(blocked.dying_or_blocked());
        let running = TaskState {
            state: 'R',
            ..blocked
        };
        assert!(!running.dying_or_blocked());
    }

    #[tokio::test]
    async fn reconcile_without_state_is_a_no_op() -> Result<()> {
        let temp = tempfile::tempdir()?;
        test_factory(temp.path()).reconcile().await
    }

    #[tokio::test]
    async fn reconcile_removes_leftover_work_directories() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let factory = test_factory(temp.path());
        let leftover = factory
            .node
            .paths
            .work_base
            .join("01a20000-0000-7000-8000-000000000000");
        std::fs::create_dir_all(leftover.join("rootfs"))?;
        std::fs::write(leftover.join("config.json"), "{}")?;
        std::fs::create_dir_all(temp.path().join("shared-tools/old"))?;
        std::fs::create_dir_all(temp.path().join("layers/old"))?;
        std::fs::create_dir_all(temp.path().join("captures/old/criu"))?;
        std::fs::create_dir_all(temp.path().join("dumps/old"))?;

        factory.reconcile().await?;
        assert!(!leftover.exists());
        assert!(!temp.path().join("shared-tools/old").exists());
        assert!(!temp.path().join("layers").exists());
        assert!(!temp.path().join("captures").exists());
        assert!(!temp.path().join("dumps").exists());
        Ok(())
    }

    #[test]
    fn resuming_paused_sandbox_preserves_tenant_dump_scope_and_isolation_flags() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let factory = test_factory(temp.path());
        let criu_dir = temp.path().join("paused/criu");
        let rootfs_cfg = temp.path().join("paused/rootfs/image.json");
        let tools_cfg = temp.path().join("paused/tools.json");
        std::fs::create_dir_all(&criu_dir)?;
        std::fs::create_dir_all(rootfs_cfg.parent().unwrap())?;
        std::fs::write(criu_dir.join("inventory.img"), b"")?;
        std::fs::write(&rootfs_cfg, b"{}")?;
        std::fs::write(&tools_cfg, b"{}")?;

        let scope = DumpScope::from_share_label("tenant-alpha");
        let paused = ContainerPausedState {
            version: paused::STATE_VERSION,
            runtime: "runc".into(),
            criu_dir: criu_dir.clone(),
            rootfs_image_config: rootfs_cfg,
            rootfs_virtual_size: Some(64 << 20),
            tools_image_config: tools_cfg,
            extra_drives: Vec::new(),
            resources: SandboxResources::default(),
            context: Default::default(),
            snapshot_id: "snap-1".into(),
            env_vars: None,
            network: None,
            custom_extension_params: None,
            envd_port: 49983,
            auth_mount: true,
            user_namespace: true,
            dump_scope: Some(scope.clone()),
        };
        let decoded = factory.decode_paused_state(
            crate::types::SandboxBackendKind::Container,
            temp.path().join("paused"),
            paused.encode()?,
        )?;
        let resumed = factory.sandbox_from_paused_state_unchecked(
            SandboxId::new(),
            decoded.as_ref(),
            None,
        )?;
        assert_eq!(resumed.profile.dump_scope, Some(scope));
        assert!(resumed.profile.auth_mount);
        assert!(resumed.profile.user_namespace);
        assert!(resumed.lineage.shared_pages());
        assert!(resumed.mode.is_restore());
        Ok(())
    }
}
