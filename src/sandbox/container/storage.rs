//! Container sandbox block devices, host mounts, idmapped mount clones, and
//! unified freeze-seal-thaw transactions.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use uvm_ublk_daemon::CreateOverlaybdRuntimeDeviceRequest;

use super::bundle::{self, DriveBind};
use super::caps::ContainerNodeContext;
use super::fs::{freeze, mount_ext4, sync_filesystem, thaw, unmount};
use super::userns::{self, UsernsRange};
use super::{layers, subpath, RestoreSpec, RestoreTools};
use crate::sandbox::backend::{SandboxCaptureError, SandboxCaptureResult};
use crate::sandbox::extra_drive::{prepare_extra_drives, ExtraDrivePrepareMode};
use crate::sandbox::firecracker::{
    capture_overlaybd_device, restack_snapshot_overlaybd_device,
    stage_overlaybd_snapshot_from_live_runtime, OverlaybdCapture,
};
use crate::sandbox::ublk::{
    OverlaybdRuntimeHandle, SharedReadOnlyDevice, UblkCreateSpec, UblkDevice,
};
use crate::sandbox::{resolve_tools_image, FreshSandboxBuildSpec, UblkDeviceManager};
use crate::types::{ExtraDrive, RuntimeArtifactSet};

pub(super) struct MountedTools {
    pub device: SharedReadOnlyDevice,
    pub path: PathBuf,
}

/// One volume or extra drive attached to a container sandbox.
pub(super) struct AttachedDrive {
    pub drive: ExtraDrive,
    pub runtime: OverlaybdRuntimeHandle,
    /// Block device attachment path in the sandbox work directory.
    pub device: PathBuf,
    /// Host ext4 mount point under `drives/`, once mounted.
    pub host_mount: Option<PathBuf>,
    /// Pinned `subPath` bind mount under `binds/`, once bound.
    pub bind: Option<PathBuf>,
    /// Idmapped mount clone under `drives-id/`, when running in a user namespace.
    pub idmap: Option<PathBuf>,
    /// Whether the underlying ublk device has been released.
    pub released: bool,
}

impl AttachedDrive {
    /// Persistent writable volumes, which volume snapshots seal in place.
    pub(super) fn is_writable_volume(&self) -> bool {
        !self.drive.read_only() && self.drive.snapshot_output_dir().is_some()
    }

    /// Host mount source bound into the container: the pinned `subPath` staging
    /// mount when configured, otherwise the drive's root mount.
    pub(super) fn bind_source(&self) -> Option<PathBuf> {
        match (&self.bind, self.drive.sub_path()) {
            (Some(bind), Some(_)) => Some(bind.clone()),
            (None, Some(_)) => None,
            (_, None) => self.host_mount.clone(),
        }
    }

    async fn release(&mut self) -> Result<()> {
        if let Some(idmap) = &self.idmap {
            unmount(idmap)?;
            self.idmap = None;
        }
        if let Some(bind) = &self.bind {
            unmount(bind)?;
            self.bind = None;
        }
        if let Some(host_mount) = &self.host_mount {
            unmount(host_mount)?;
            self.host_mount = None;
        }
        if !self.released {
            UblkDeviceManager::global()
                .release_device(&self.runtime.device)
                .await
                .with_context(|| format!("release drive '{}'", self.drive.drive_id()))?;
            self.released = true;
        }
        Ok(())
    }
}

/// Which mounted writable filesystems a capture transaction freezes before sealing.
#[derive(Clone, Copy, Debug)]
pub(super) enum FreezeTargets {
    /// Only the container rootfs (`capture_rootfs`, filesystem-only `fork`).
    RootfsOnly,
    /// Only writable managed volumes (`freeze_and_snapshot_volumes`).
    VolumesOnly,
    /// Writable managed volumes plus the container rootfs (`snapshot`, `capture_for_fork`, `snapshot_volumes`).
    VolumesAndRootfs,
    /// Every writable drive (volumes + writable attached drives) plus the rootfs (`pause`).
    AllWritableDrivesAndRootfs,
}

/// Promotes any capture error to [`SandboxCaptureError::Terminal`] if thawing
/// failed, because writes cannot safely resume on a still-frozen filesystem.
pub(super) fn capture_failure(err: SandboxCaptureError, thawed: Result<()>) -> SandboxCaptureError {
    match thawed {
        Ok(()) => err,
        Err(thaw_err) => SandboxCaptureError::terminal(anyhow!("{err}; {thaw_err:#}")),
    }
}

/// Stages a copy of a sealed OverlayBD stack into `output_dir` via hard links
/// so it outlives the node's transient sealed-layer directory.
async fn stage_into(sealed: &Path, output_dir: &Path) -> SandboxCaptureResult<PathBuf> {
    stage_overlaybd_snapshot_from_live_runtime(sealed, output_dir, None)
        .await
        .with_context(|| format!("stage {} into {}", sealed.display(), output_dir.display()))
        .map_err(SandboxCaptureError::recoverable)
}

/// Owns all block devices, host mounts, idmap clones, and sealed-layer pins of
/// one [`super::ContainerSandbox`].
pub(super) struct SandboxStorage {
    pub tools: Option<MountedTools>,
    pub rootfs: Option<UblkDevice>,
    pub rootfs_image_config: Option<PathBuf>,
    /// Pinned by `self.layers` until the live rootfs device is released.
    pub last_sealed_rootfs: Option<PathBuf>,
    pub rootfs_virtual_size: Option<u64>,
    pub mounts: Vec<PathBuf>,
    pub drives: Vec<AttachedDrive>,
    /// Host mount points currently frozen by `FIFREEZE`, thawed in LIFO order.
    pub frozen: Vec<PathBuf>,
    /// Reference-counted sealed rootfs layer directories under `layers_base`.
    pub layers: layers::LayerRefs,
    /// Rootfs image config sealed alongside volumes for an upcoming filesystem fork.
    pub pending_fork_rootfs: Option<PathBuf>,
}

impl SandboxStorage {
    pub(super) fn new(layers: layers::LayerRefs) -> Self {
        Self {
            tools: None,
            rootfs: None,
            rootfs_image_config: None,
            last_sealed_rootfs: None,
            rootfs_virtual_size: None,
            mounts: Vec::new(),
            drives: Vec::new(),
            frozen: Vec::new(),
            layers,
            pending_fork_rootfs: None,
        }
    }

    pub(super) fn tools_mount(&self) -> Result<&Path> {
        self.tools
            .as_ref()
            .map(|tools| tools.path.as_path())
            .context("container has no tools mount")
    }

    pub(super) fn tools_image_config(&self) -> SandboxCaptureResult<PathBuf> {
        self.tools
            .as_ref()
            .map(|tools| tools.device.image_config_path().to_path_buf())
            .context("container has no tools drive")
            .map_err(SandboxCaptureError::recoverable)
    }

    /// Whether the mounted tools image lists `patch` in `/agentenv/envd-patches`.
    pub(super) fn tools_envd_has_patch(&self, patch: &str) -> bool {
        let Some(tools) = &self.tools else {
            return false;
        };
        std::fs::read_to_string(tools.path.join("agentenv/envd-patches"))
            .is_ok_and(|patches| patches.lines().any(|line| line.trim() == patch))
    }

    pub(super) fn writable_attached_drive(&self) -> Option<&AttachedDrive> {
        self.drives
            .iter()
            .find(|attached| !attached.drive.read_only() && !attached.drive.is_volume())
    }

    pub(super) fn refuse_writable_attached_drives(&self) -> SandboxCaptureResult<()> {
        match self.writable_attached_drive() {
            Some(attached) => Err(SandboxCaptureError::recoverable(anyhow!(
                "cannot fork a container sandbox with writable attached drive '{}'",
                attached.drive.drive_id()
            ))),
            None => Ok(()),
        }
    }

    /// Attaches and mounts the shared read-only tools image, writable rootfs,
    /// and any extra drives / volumes.
    pub(super) async fn attach(
        &mut self,
        node: &ContainerNodeContext,
        work_dir: &Path,
        build_spec: &FreshSandboxBuildSpec,
        restore: Option<&RestoreSpec>,
    ) -> Result<Duration> {
        let started = Instant::now();
        let config = &node.app_config;
        let is_restore = restore.is_some();
        let restored_rootfs_size = restore.and_then(|r| r.rootfs_virtual_size);
        let global_config = config.ublk.overlaybd.global_config_path.clone();
        let tools_config = match restore.map(|r| &r.tools) {
            Some(RestoreTools::Config(path)) => path.clone(),
            Some(RestoreTools::Release(version)) => resolve_tools_image(config, version)
                .await?
                .with_context(|| format!("tools image {version} is not an OverlayBD image"))?,
            None => resolve_tools_image(config, config.resolved_tools_version())
                .await?
                .context("the container backend needs an OverlayBD tools image")?,
        };
        let tools = UblkDeviceManager::global()
            .get_or_create_shared_tools(&UblkCreateSpec::Overlaybd {
                image_config: tools_config,
                global_config: global_config.clone(),
            })
            .await
            .context("attach tools drive")?;
        let base = node.paths.tools_base.clone();
        self.tools = Some(
            tokio::task::spawn_blocking(move || {
                let path = tools.mount_tools_once(|device| {
                    let target = base.join(uuid::Uuid::now_v7().simple().to_string());
                    if let Err(error) = mount_ext4(device, &target, true) {
                        let _ = std::fs::remove_dir(&target);
                        return Err(error);
                    }
                    Ok(target)
                })?;
                Ok::<_, anyhow::Error>(MountedTools {
                    device: tools,
                    path,
                })
            })
            .await
            .context("join shared tools mount")??,
        );

        let requested_virtual_size = match (is_restore, build_spec.resources.disk_size_mib) {
            (true, _) => restored_rootfs_size,
            (false, 0) => None,
            (false, mib) => Some(
                u64::from(mib)
                    .checked_mul(1024 * 1024)
                    .context("requested rootfs size overflows bytes")?,
            ),
        };
        let known_source_virtual_size = is_restore.then_some(restored_rootfs_size).flatten();
        let rootfs = UblkDeviceManager::global()
            .create_overlaybd_runtime_device(CreateOverlaybdRuntimeDeviceRequest {
                source_image_config: &build_spec.image_config_path,
                global_config: &global_config,
                runtime_dir: &work_dir.join("overlaybd"),
                read_only: false,
                runtime_upper_mode: config.ublk.overlaybd.runtime_upper_mode,
                requested_virtual_size,
                known_source_virtual_size,
                allow_shrink: !is_restore && config.ublk.overlaybd.allow_shrink,
            })
            .await
            .context("create rootfs device")?;
        let rootfs_device = rootfs.device.device_path().to_path_buf();
        self.rootfs_virtual_size = Some(rootfs.actual_virtual_size);
        self.last_sealed_rootfs = None;
        self.rootfs_image_config = Some(rootfs.image_config_path);
        self.rootfs = Some(rootfs.device);

        let rootfs_dir = work_dir.join("rootfs");
        mount_ext4(&rootfs_device, &rootfs_dir, false)?;
        self.mounts.push(rootfs_dir);
        self.attach_drives(
            node,
            work_dir,
            &build_spec.extra_drives,
            &global_config,
            is_restore,
        )
        .await?;
        Ok(started.elapsed())
    }

    async fn attach_drives(
        &mut self,
        node: &ContainerNodeContext,
        work_dir: &Path,
        extra_drives: &[ExtraDrive],
        global_config: &Path,
        is_restore: bool,
    ) -> Result<()> {
        if extra_drives.is_empty() {
            return Ok(());
        }
        let config = &node.app_config;
        let mode = if is_restore {
            ExtraDrivePrepareMode::Resume
        } else {
            ExtraDrivePrepareMode::Fresh {
                allow_shrink: config.ublk.overlaybd.allow_shrink,
            }
        };
        let (attachments, runtimes) = prepare_extra_drives(
            extra_drives,
            global_config,
            work_dir,
            config.ublk.overlaybd.runtime_upper_mode,
            |_| mode,
        )
        .await
        .context("prepare drives")?
        .into_parts();
        // Record every device before mounting any so `teardown` releases all of them on failure.
        for ((drive, attachment), runtime) in
            extra_drives.iter().cloned().zip(attachments).zip(runtimes)
        {
            self.drives.push(AttachedDrive {
                device: work_dir.join(&attachment.attachment_path),
                drive,
                runtime,
                host_mount: None,
                bind: None,
                idmap: None,
                released: false,
            });
        }
        for index in 0..self.drives.len() {
            let drive_id = self.drives[index].drive.drive_id().to_owned();
            crate::sandbox::failpoint::fail("container-mount-drive", Some(&drive_id))?;
            let host_mount = work_dir.join("drives").join(&drive_id);
            let attached = &mut self.drives[index];
            mount_ext4(&attached.device, &host_mount, attached.drive.read_only())?;
            attached.host_mount = Some(host_mount.clone());
            if let Some(sub_path) = attached.drive.sub_path().map(Path::to_path_buf) {
                let pinned = subpath::open_beneath(&host_mount, &sub_path)
                    .with_context(|| format!("drive '{drive_id}' subPath"))?;
                let target = work_dir.join("binds").join(&drive_id);
                subpath::pin(&pinned, &target)?;
                attached.bind = Some(target);
            }
        }
        Ok(())
    }

    /// Creates idmapped mount clones for rootfs, tools, and drives when running in a user namespace.
    pub(super) fn idmap_mounts(&mut self, work_dir: &Path, range: UsernsRange) -> Result<()> {
        let userns = userns::mapping_namespace(range)?;
        let tools_source = self.tools_mount()?.to_path_buf();
        for (source, clone, read_only) in [
            (work_dir.join("rootfs"), bundle::ROOTFS_IDMAP, false),
            (tools_source, bundle::TOOLS_IDMAP, true),
        ] {
            let target = work_dir.join(clone);
            userns::idmap_clone(&source, &target, &userns, read_only)?;
            self.mounts.push(target);
        }
        let clones = work_dir.join(bundle::DRIVES_IDMAP);
        for (index, attached) in self.drives.iter_mut().enumerate() {
            let Some(source) = attached.bind_source() else {
                continue;
            };
            let target = clones.join(index.to_string());
            userns::idmap_clone(&source, &target, &userns, attached.drive.read_only())?;
            attached.idmap = Some(target);
        }
        Ok(())
    }

    pub(super) fn drive_binds(&self) -> Vec<DriveBind> {
        self.drives
            .iter()
            .filter_map(|attached| {
                let source = attached.idmap.clone().or_else(|| attached.bind_source())?;
                Some(DriveBind {
                    source,
                    destination: attached.drive.mount_path().to_path_buf(),
                    read_only: attached.drive.read_only(),
                })
            })
            .collect()
    }

    /// `(major, minor)` device numbers of rootfs and drives for cgroup `io.max` limits.
    pub(super) fn block_devices(&self) -> Result<Vec<(u64, u64)>> {
        use std::os::unix::fs::MetadataExt;
        let rootfs = self
            .rootfs
            .iter()
            .map(|device| device.device_path().to_path_buf());
        let drives = self.drives.iter().map(|attached| attached.device.clone());
        rootfs
            .chain(drives)
            .map(|path| {
                let rdev = std::fs::metadata(&path)
                    .with_context(|| format!("stat {}", path.display()))?
                    .rdev();
                Ok((nix::sys::stat::major(rdev), nix::sys::stat::minor(rdev)))
            })
            .collect()
    }

    pub(super) async fn notify_devices_ready(&self) {
        for device_key in [
            self.tools
                .as_ref()
                .map(|tools| tools.device.image_config_path().to_path_buf()),
            self.rootfs_image_config.clone(),
        ]
        .into_iter()
        .flatten()
        {
            UblkDeviceManager::global()
                .notify_sandbox_ready(&device_key)
                .await;
        }
    }

    pub(super) fn runtime_artifacts(&self) -> RuntimeArtifactSet {
        let paths = [
            self.tools
                .as_ref()
                .map(|tools| tools.device.image_config_path().to_path_buf()),
            self.rootfs_image_config.clone(),
        ]
        .into_iter()
        .flatten()
        .chain(
            self.drives
                .iter()
                .map(|attached| attached.runtime.image_config_path.clone()),
        )
        .collect();
        RuntimeArtifactSet::from_overlaybd_image_configs(paths)
    }

    /// Syncs and freezes the requested mounts, recording each in `self.frozen`
    /// as soon as it freezes so [`Self::thaw_frozen`] can unwind partial freezes.
    pub(super) fn freeze_mounts(&mut self, work_dir: &Path, targets: FreezeTargets) -> Result<()> {
        let drive_mounts: Vec<PathBuf> = match targets {
            FreezeTargets::RootfsOnly => Vec::new(),
            FreezeTargets::VolumesOnly | FreezeTargets::VolumesAndRootfs => self
                .drives
                .iter()
                .filter(|attached| attached.is_writable_volume())
                .filter_map(|attached| attached.host_mount.clone())
                .collect(),
            FreezeTargets::AllWritableDrivesAndRootfs => self
                .drives
                .iter()
                .filter(|attached| !attached.drive.read_only())
                .filter_map(|attached| attached.host_mount.clone())
                .collect(),
        };
        for mount in drive_mounts {
            sync_filesystem(&mount)?;
            freeze(&mount)?;
            self.frozen.push(mount);
        }
        if !matches!(targets, FreezeTargets::VolumesOnly) {
            let rootfs_mount = work_dir.join("rootfs");
            sync_filesystem(&rootfs_mount)?;
            freeze(&rootfs_mount)?;
            self.frozen.push(rootfs_mount);
        }
        Ok(())
    }

    pub(super) fn thaw_frozen(&mut self) -> Result<()> {
        while let Some(mount) = self.frozen.last() {
            if !thaw(mount) {
                bail!("thaw {}", mount.display());
            }
            self.frozen.pop();
        }
        Ok(())
    }

    /// Completes a filesystem-frozen window (`syncfs` -> `FIFREEZE` -> work -> `FITHAW`),
    /// promoting any error to [`SandboxCaptureError::Terminal`] if thawing fails.
    pub(super) fn finish_frozen<T>(
        &mut self,
        outcome: SandboxCaptureResult<T>,
    ) -> SandboxCaptureResult<T> {
        let thawed = self.thaw_frozen();
        match outcome {
            Ok(value) => {
                thawed.map_err(SandboxCaptureError::terminal)?;
                Ok(value)
            }
            Err(err) => Err(capture_failure(err, thawed)),
        }
    }

    /// Freezes, restacks, and thaws the container rootfs.
    pub(super) async fn seal_rootfs(
        &mut self,
        work_dir: &Path,
        layers_base: &Path,
    ) -> SandboxCaptureResult<PathBuf> {
        let outcome = async {
            self.freeze_mounts(work_dir, FreezeTargets::RootfsOnly)
                .map_err(SandboxCaptureError::recoverable)?;
            self.restack_rootfs(layers_base).await
        }
        .await;
        self.finish_frozen(outcome)
    }

    /// Restacks an already-frozen rootfs onto a new sealed layer.
    pub(super) async fn restack_rootfs(
        &mut self,
        layers_base: &Path,
    ) -> SandboxCaptureResult<PathBuf> {
        let device = self
            .rootfs
            .clone()
            .context("container has no rootfs device")
            .map_err(SandboxCaptureError::recoverable)?;
        let live_config = self
            .rootfs_image_config
            .clone()
            .context("container has no rootfs image config")
            .map_err(SandboxCaptureError::recoverable)?;
        let previous = self.last_sealed_rootfs.clone();
        let sealed = self
            .seal_layer(
                layers_base,
                &device,
                &live_config,
                "snapshot.commit",
                "rootfs",
                OverlaybdCapture::ReuseIfClean(previous.as_deref()),
            )
            .await?;
        self.last_sealed_rootfs = Some(sealed.clone());
        Ok(sealed)
    }

    async fn seal_layer(
        &mut self,
        layers_base: &Path,
        device: &UblkDevice,
        live_config: &Path,
        layer_file: &str,
        kind: &'static str,
        capture: OverlaybdCapture<'_>,
    ) -> SandboxCaptureResult<PathBuf> {
        let layer_dir = layers_base.join(uuid::Uuid::now_v7().simple().to_string());
        let sealed =
            capture_overlaybd_device(device, capture, live_config, &layer_dir, layer_file, kind)
                .await;
        match sealed {
            Ok(Cow::Owned(image_config)) => {
                self.layers.add(layer_dir);
                Ok(image_config)
            }
            Ok(Cow::Borrowed(previous)) => {
                let _ = std::fs::remove_dir(&layer_dir);
                Ok(previous.to_path_buf())
            }
            Err(err) => {
                let err = SandboxCaptureError::from(err);
                if err.is_terminal() {
                    // The live device may already stack on the new layer: keep it pinned.
                    self.layers.add(layer_dir);
                } else {
                    let _ = std::fs::remove_dir_all(&layer_dir);
                }
                Err(err)
            }
        }
    }

    /// Seals already-frozen writable volumes in place, returning `(volume_id, sealed_image_config)`.
    pub(super) async fn seal_volumes(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut sealed = Vec::new();
        for attached in self
            .drives
            .iter()
            .filter(|attached| attached.is_writable_volume())
        {
            let output_dir = attached
                .drive
                .snapshot_output_dir()
                .expect("writable volumes have an output directory");
            let layer = format!("snapshot-{}.commit", uuid::Uuid::now_v7().simple());
            let image_config = restack_snapshot_overlaybd_device(
                &attached.runtime.device,
                false,
                &attached.runtime.image_config_path,
                output_dir,
                &layer,
                "volume",
            )
            .await
            .with_context(|| format!("snapshot volume '{}'", attached.drive.drive_id()))?;
            sealed.push((attached.drive.drive_id().to_owned(), image_config));
        }
        Ok(sealed)
    }

    /// Stages immutable per-capture hard-linked copies of sealed volume configs
    /// under `output_dir/<volume_id>` so a concurrent snapshot cannot overwrite
    /// `<volume_dir>/image.json` before volume publication reads it.
    pub(super) async fn stage_volume_snapshots(
        sealed: &[(String, PathBuf)],
        output_dir: &Path,
    ) -> SandboxCaptureResult<std::collections::HashMap<String, PathBuf>> {
        let mut staged = std::collections::HashMap::with_capacity(sealed.len());
        for (volume_id, image_config) in sealed {
            let path = stage_into(image_config, &output_dir.join(volume_id)).await?;
            staged.insert(volume_id.clone(), path);
        }
        Ok(staged)
    }

    /// Freezes and seals rootfs + drives into a paused sandbox's `artifact_root`.
    pub(super) async fn seal_paused_filesystems(
        &mut self,
        work_dir: &Path,
        layers_base: &Path,
        artifact_root: &Path,
    ) -> SandboxCaptureResult<(PathBuf, Vec<ExtraDrive>)> {
        let outcome = async {
            self.freeze_mounts(work_dir, FreezeTargets::AllWritableDrivesAndRootfs)
                .map_err(SandboxCaptureError::recoverable)?;
            let sealed_rootfs = self.restack_rootfs(layers_base).await?;
            let rootfs = stage_into(&sealed_rootfs, &artifact_root.join("rootfs")).await?;
            let drives = self
                .seal_drives_into(layers_base, &artifact_root.join("drives"))
                .await?;
            Ok((rootfs, drives))
        }
        .await;
        self.finish_frozen(outcome)
    }

    async fn seal_drives_into(
        &mut self,
        layers_base: &Path,
        output_dir: &Path,
    ) -> SandboxCaptureResult<Vec<ExtraDrive>> {
        let mut sealed = Vec::with_capacity(self.drives.len());
        for index in 0..self.drives.len() {
            let drive = self.drives[index].drive.clone();
            let device = self.drives[index].runtime.device.clone();
            let live_config = self.drives[index].runtime.image_config_path.clone();
            let virtual_size = self.drives[index].runtime.actual_virtual_size;
            let image_config = if let Some(volume_dir) = drive.snapshot_output_dir() {
                let layer = format!("snapshot-{}.commit", uuid::Uuid::now_v7().simple());
                Some(
                    restack_snapshot_overlaybd_device(
                        &device,
                        drive.read_only(),
                        &live_config,
                        volume_dir,
                        &layer,
                        "volume",
                    )
                    .await
                    .map_err(SandboxCaptureError::from),
                )
            } else if drive.read_only() {
                None
            } else {
                let sealed_layer = self
                    .seal_layer(
                        layers_base,
                        &device,
                        &live_config,
                        "drive.commit",
                        "drive",
                        OverlaybdCapture::Seal,
                    )
                    .await;
                Some(match sealed_layer {
                    Ok(sealed_layer) => {
                        stage_into(&sealed_layer, &output_dir.join(drive.drive_id())).await
                    }
                    Err(err) => Err(err),
                })
            };
            let drive = match image_config {
                Some(Ok(image_config)) => drive.with_image_config_path(image_config),
                Some(Err(err)) => {
                    return Err(match err {
                        SandboxCaptureError::Terminal(err) => SandboxCaptureError::terminal(
                            err.context(format!("seal drive '{}'", drive.drive_id())),
                        ),
                        SandboxCaptureError::Recoverable(err) => SandboxCaptureError::recoverable(
                            err.context(format!("seal drive '{}'", drive.drive_id())),
                        ),
                    });
                }
                None => drive,
            };
            sealed.push(
                drive
                    .try_with_virtual_size(virtual_size)
                    .map_err(SandboxCaptureError::recoverable)?,
            );
        }
        Ok(sealed)
    }

    /// Unmounts and releases drives, mounts, rootfs, tools, and sealed layers in
    /// reverse acquisition order, retaining failed devices so retries can finish.
    pub(super) async fn teardown(&mut self, failures: &mut Vec<String>) {
        if let Err(err) = self.thaw_frozen() {
            failures.push(format!("{err:#}"));
        }
        let mut kept = Vec::new();
        while let Some(mut attached) = self.drives.pop() {
            if let Err(err) = attached.release().await {
                failures.push(format!("{err:#}"));
                kept.push(attached);
            }
        }
        kept.reverse();
        self.drives = kept;
        let mut kept_mounts = Vec::new();
        while let Some(path) = self.mounts.pop() {
            if let Err(err) = unmount(&path) {
                failures.push(format!("{err:#}"));
                kept_mounts.push(path);
            }
        }
        kept_mounts.reverse();
        self.mounts = kept_mounts;
        if let Some(device) = self.rootfs.take() {
            if let Err(err) = UblkDeviceManager::global().release_device(&device).await {
                failures.push(format!("release rootfs device: {err:#}"));
                self.rootfs = Some(device);
            }
        }
        if let Some(tools) = self.tools.take() {
            if let Err(err) = tools.device.release().await {
                failures.push(format!("release tools drive: {err:#}"));
            }
        }
        if self.rootfs.is_none() && self.drives.is_empty() {
            self.layers.release();
        }
    }
}
