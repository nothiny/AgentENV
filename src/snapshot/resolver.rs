//! Resolving committed snapshots into node-local runnable paths. One resolver
//! serves every repository: files a backend can read in place are used where
//! they are; everything else is fetched, P2P-first, into the node-local cache.
//! A missing in-place file is an error, never a reason to fetch it from peers.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use futures::{stream, StreamExt, TryStreamExt};
use tracing::debug;

use super::artifact_cache::{CacheArtifactLease, CacheHandle, LocalArtifactCache};
use super::dump_layer::{DumpLayerSource, LayerRangeReader};
use super::p2p;
use super::runtime_support::{
    hydrate_runtime_manifest, load_firecracker_manifest_from_path, materialize_image_config_error,
    parse_firecracker_manifest, runtime_image_cache_key, RuntimeImageMaterializer,
};
use super::{
    CommittedAttachedDrive, CommittedSnapshot, OverlaybdLayerRef, ResolvedAttachedDrive,
    RunnableSnapshot, RuntimeArtifactLease, SnapshotId, SnapshotRecord,
};
use crate::image::cache::OverlaybdLayerStore;
use crate::p2p::P2pTransport;
use crate::repository::{
    managed_layer_config, BlobKey, BlobLocation, LayerRole, Repository, RepositoryError,
    RepositoryResult, SnapshotFile,
};
use crate::snapshot::{DumpLayerBinding, DumpLayerRef, SandboxSnapshotManifest};

const LAYER_EXISTS_CONCURRENCY: usize = 16;

#[async_trait]
/// Resolves committed snapshot records into node-local runnable paths.
///
/// This trait sits at the boundary between repository truth and launch-time derived state.
/// Implementations consume a committed [`SnapshotRecord`] and may materialize node-local helper files
/// such as runnable overlaybd `image.json` configs for the current node.
///
/// Contract:
///
/// - consumes a [`SnapshotRecord`] whose committed payload is present
/// - returns paths that are directly usable by sandbox / firecracker launch code on the current node
/// - may materialize node-local derived files such as runnable `image.json`
/// - must not mutate committed repository truth when generating node-local cache files
///
/// Backend guidance:
///
/// - runtime cache directories should be treated as node-local derived state
/// - shared repository storage and node-local runtime cache should be separated whenever possible
/// - concurrent resolves on one node should prefer atomic cache writes so readers never observe
///   partially written derived configs
pub trait SnapshotRuntimeResolver: Send + Sync {
    /// Resolves one committed snapshot record into a runtime-ready view for the current node.
    async fn resolve(&self, snapshot: Arc<SnapshotRecord>) -> RepositoryResult<RunnableSnapshot>;
}

/// Resolves committed snapshots stored in one repository.
pub(crate) struct RepositoryRuntimeResolver {
    repository: Arc<dyn Repository>,
    cache: Arc<LocalArtifactCache>,
    image_materializer: RuntimeImageMaterializer,
    p2p_transport: Option<Arc<dyn P2pTransport>>,
    #[cfg(test)]
    test_consume_enabled: Option<bool>,
}

/// A failed peer must not cost another timeout on every subsequent page fault.
struct RepositoryRange {
    repository: Arc<dyn Repository>,
    key: BlobKey,
    peer: Option<p2p::DumpLayerPeer>,
    peer_failed: AtomicBool,
}

#[async_trait]
impl LayerRangeReader for RepositoryRange {
    async fn read(&self, offset: u64, len: u64) -> anyhow::Result<Vec<u8>> {
        if let Some(peer) = self
            .peer
            .as_ref()
            .filter(|_| !self.peer_failed.load(Ordering::Relaxed))
        {
            match peer.read(offset, len).await {
                Ok(data) => return Ok(data),
                Err(error) => {
                    self.peer_failed.store(true, Ordering::Relaxed);
                    debug!(key = ?self.key, %error, "P2P dump range failed; using repository fallback");
                }
            }
        }
        Ok(self
            .repository
            .read_blob_range(&self.key, offset, len)
            .await?)
    }
}

impl RepositoryRuntimeResolver {
    pub(crate) fn new(
        repository: Arc<dyn Repository>,
        cache: Arc<LocalArtifactCache>,
        runtime_root: PathBuf,
        store: Arc<dyn OverlaybdLayerStore>,
        p2p_transport: Option<Arc<dyn P2pTransport>>,
    ) -> Self {
        Self {
            repository,
            cache,
            image_materializer: RuntimeImageMaterializer::new(runtime_root, store),
            p2p_transport,
            #[cfg(test)]
            test_consume_enabled: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_consume_enabled(mut self, enabled: bool) -> Self {
        self.test_consume_enabled = Some(enabled);
        self
    }
}

#[async_trait]
impl SnapshotRuntimeResolver for RepositoryRuntimeResolver {
    async fn resolve(&self, snapshot: Arc<SnapshotRecord>) -> RepositoryResult<RunnableSnapshot> {
        let id = &snapshot.id;
        let committed =
            snapshot
                .committed
                .as_ref()
                .ok_or_else(|| RepositoryError::InvalidRequest {
                    reason: format!("snapshot '{id}' is not ready"),
                })?;
        let mut handles: Vec<CacheHandle> = Vec::new();
        let started = Instant::now();
        // Both fixed artifacts are independent. Let both finish even if one
        // fails, so a cache fill is never cancelled by its sibling.
        let ((state, vm_state_ms), (manifest, manifest_ms)) = tokio::join!(
            async {
                let state = self.vm_state_path(id, &mut handles).await;
                (state, started.elapsed().as_millis() as u64)
            },
            async {
                let manifest = self.load_firecracker_manifest(id).await;
                (manifest, started.elapsed().as_millis() as u64)
            }
        );
        let vm_state_path = state?;
        let mut committed_manifest = manifest?;
        let dumps_started = Instant::now();
        self.fetch_dump_layers(id, &mut committed_manifest, &mut handles)
            .await?;
        let dump_layers_ms = dumps_started.elapsed().as_millis() as u64;
        let materialize_started = Instant::now();

        let memory_layers = committed
            .memory_layers
            .iter()
            .cloned()
            .map(OverlaybdLayerRef::Managed)
            .collect::<Vec<_>>();
        let mem_image_config_path = self
            .materialize_and_pin(
                &memory_layers,
                &self.image_materializer.memory_image_config_path(id),
                &format!("memory for snapshot '{id}'"),
                &runtime_image_cache_key(id, "memory/image.json"),
                LayerRole::Memory,
                &mut handles,
            )
            .await?;
        let rootfs_image_config_path = self
            .materialize_and_pin(
                &committed.rootfs_layers,
                &self.image_materializer.rootfs_image_config_path(id),
                &format!("rootfs for snapshot '{id}'"),
                &runtime_image_cache_key(id, "rootfs/image.json"),
                LayerRole::Rootfs,
                &mut handles,
            )
            .await?;
        let attached_drives = self
            .resolve_attached_drives(id, committed, &mut handles)
            .await?;

        let mut runtime_manifest = hydrate_runtime_manifest(
            committed_manifest,
            vm_state_path,
            mem_image_config_path,
            rootfs_image_config_path,
            &attached_drives,
        )?;
        runtime_manifest.memory_startup_pack = self.startup_pack(id, committed).await;

        // Runtime artifacts are protected by the sandbox start-window lease (over
        // local-only commits) + the orchestrator running set; the resolved-handle
        // needs no separate local image ref pin.
        let cache_lease: Arc<dyn RuntimeArtifactLease> =
            Arc::new(CacheArtifactLease { _handles: handles });
        debug!(
            snapshot_id = %id, vm_state_ms, manifest_ms, dump_layers_ms,
            materialize_ms = materialize_started.elapsed().as_millis() as u64,
            resolve_ms = started.elapsed().as_millis() as u64,
            "resolved snapshot to local runnable paths"
        );
        Ok(RunnableSnapshot::new(
            (*snapshot).clone(),
            runtime_manifest,
            cache_lease,
        ))
    }
}

impl RepositoryRuntimeResolver {
    async fn vm_state_path(
        &self,
        id: &SnapshotId,
        handles: &mut Vec<CacheHandle>,
    ) -> RepositoryResult<PathBuf> {
        let key = BlobKey::Snapshot(id.clone(), SnapshotFile::VmState);
        let name = SnapshotFile::VmState.name();
        if let BlobLocation::Local(path) = self.repository.locate_blob(&key)? {
            if !path.exists() {
                return Err(RepositoryError::ArtifactNotFound {
                    artifact: format!("vm state at {}", path.display()),
                });
            }
            return Ok(path);
        }
        let cache_key = format!("artifacts/{id}/{name}");
        let p2p_key = p2p::fixed_artifact_key(id, name);
        let handle = self
            .cache
            .ensure_cached(&cache_key, |dest| {
                let p2p_key = p2p_key.clone();
                let key = &key;
                async move {
                    if let Some(transport) = self.p2p_transport.as_ref() {
                        match p2p::fetch_artifact(transport, &p2p_key, &dest).await {
                            Ok(size) => return Ok(size),
                            Err(error) => {
                                debug!(
                                    key = %p2p_key,
                                    error = %error,
                                    "P2P vm_state fetch failed; using repository fallback"
                                );
                            }
                        }
                    }
                    Ok(self.repository.fetch_blob(key, &dest).await?)
                }
            })
            .await
            .map_err(|error| RepositoryError::ArtifactNotFound {
                artifact: format!("vm state artifact for snapshot '{id}': {error}"),
            })?;
        let path = handle.path().to_path_buf();
        handles.push(handle);
        Ok(path)
    }

    /// Fetches the levels of a chain-referenced container dump to this
    /// node, through the artifact cache unless the repository has them
    /// here; levels another snapshot's launch fetched cost nothing again.
    async fn fetch_dump_layers(
        &self,
        id: &SnapshotId,
        manifest: &mut SandboxSnapshotManifest,
        handles: &mut Vec<CacheHandle>,
    ) -> RepositoryResult<()> {
        let lazy = crate::cfg::ConfigManager::global_config()
            .container
            .dump_lazy_fetch
            && self.repository.reads_blob_ranges();
        self.resolve_dump_layers(id, manifest, handles, lazy).await
    }

    async fn resolve_dump_layers(
        &self,
        id: &SnapshotId,
        manifest: &mut SandboxSnapshotManifest,
        handles: &mut Vec<CacheHandle>,
        lazy: bool,
    ) -> RepositoryResult<()> {
        let Some(section) = manifest.container.as_mut() else {
            return Ok(());
        };
        for layer in &mut section.dump_layers {
            let key = BlobKey::Layer {
                digest: layer.digest.clone(),
                role: LayerRole::Dump,
            };
            let local_path = match self.repository.locate_blob(&key)? {
                BlobLocation::Local(path) => {
                    if !path.exists() {
                        return Err(RepositoryError::ArtifactNotFound {
                            artifact: format!("dump layer at {}", path.display()),
                        });
                    }
                    Some(path)
                }
                BlobLocation::Remote(_) => None,
            };
            if lazy && !layer.compressed && !layer.files.is_empty() {
                // POSIX repositories locate blobs locally and must never look
                // up P2P peers, while still supporting ranged FUSE reads.
                let peer = if local_path.is_some() {
                    None
                } else {
                    p2p::DumpLayerPeer::lookup(self.p2p_transport.as_ref(), layer).await
                };
                layer.binding = Some(DumpLayerBinding::LazyRange(DumpLayerSource(Arc::new(
                    RepositoryRange {
                        repository: Arc::clone(&self.repository),
                        key,
                        peer,
                        peer_failed: AtomicBool::new(false),
                    },
                ))));
                continue;
            }
            if let Some(path) = local_path {
                layer.binding = Some(DumpLayerBinding::Archive(path));
                continue;
            }
            let cache_key = format!("dump-layers/{}", layer.hex());
            let handle = self
                .cache
                .ensure_cached(&cache_key, |dest| self.fetch_dump_layer(layer, &key, dest))
                .await
                .map_err(|error| RepositoryError::ArtifactNotFound {
                    artifact: format!("dump layer {} of snapshot '{id}': {error}", layer.digest),
                })?;
            layer.binding = Some(DumpLayerBinding::Archive(handle.path().to_path_buf()));
            handles.push(handle);
        }
        Ok(())
    }

    async fn fetch_dump_layer(
        &self,
        layer: &DumpLayerRef,
        key: &BlobKey,
        dest: PathBuf,
    ) -> anyhow::Result<u64> {
        if let Some(peer) = p2p::DumpLayerPeer::lookup(self.p2p_transport.as_ref(), layer).await {
            match peer.fetch(layer, &dest).await {
                Ok(size) => return Ok(size),
                Err(error) => {
                    debug!(digest = %layer.digest, %error, "P2P dump layer fetch failed; using repository fallback");
                }
            }
        }
        let started = Instant::now();
        let size = self.repository.fetch_blob(key, &dest).await?;
        debug!(digest = %layer.digest, size, fetch_ms = started.elapsed().as_millis() as u64,
            "fetched snapshot dump layer from repository");
        Ok(size)
    }

    async fn load_firecracker_manifest(
        &self,
        id: &SnapshotId,
    ) -> RepositoryResult<SandboxSnapshotManifest> {
        let key = BlobKey::Snapshot(id.clone(), SnapshotFile::FirecrackerManifest);
        let name = SnapshotFile::FirecrackerManifest.name();
        if let BlobLocation::Local(path) = self.repository.locate_blob(&key)? {
            return load_firecracker_manifest_from_path(&path).await;
        }
        if let Some(transport) = self.p2p_transport.as_ref() {
            let p2p_key = p2p::fixed_artifact_key(id, name);
            match p2p::fetch_artifact_bytes(transport, &p2p_key).await {
                Ok(bytes) => match parse_firecracker_manifest(&bytes, &p2p_key) {
                    Ok(manifest) => return Ok(manifest),
                    Err(error) => {
                        debug!(
                            key = %p2p_key,
                            error = %error,
                            "P2P firecracker manifest parse failed; using repository fallback"
                        );
                    }
                },
                Err(error) => {
                    debug!(
                        key = %p2p_key,
                        error = %error,
                        "P2P firecracker manifest fetch failed; using repository fallback"
                    );
                }
            }
        }
        let bytes = self.repository.read_blob(&key).await?;
        parse_firecracker_manifest(&bytes, format!("{name} of snapshot '{id}'"))
    }

    /// The startup manifest is used only when this node consumes it and the
    /// snapshot has one: in place when readable here, otherwise by URL.
    async fn startup_pack(
        &self,
        id: &SnapshotId,
        committed: &CommittedSnapshot,
    ) -> Option<crate::snapshot::ResolvedStartupPack> {
        let consume_enabled = crate::cfg::ConfigManager::global_config()
            .snapshot
            .memory_startup_pack
            .consume_enabled;
        #[cfg(test)]
        let consume_enabled = self.test_consume_enabled.unwrap_or(consume_enabled);
        let info = committed.memory_startup.as_ref();
        let key = BlobKey::Snapshot(id.clone(), SnapshotFile::StartupManifest);
        let url = match self.repository.locate_blob(&key).ok()? {
            BlobLocation::Remote(url) => url,
            BlobLocation::Local(path) => {
                let present = tokio::fs::metadata(&path)
                    .await
                    .is_ok_and(|metadata| metadata.is_file());
                return present
                    .then(|| {
                        crate::snapshot::startup_pack::resolve_local_startup_pack_ref(
                            info,
                            consume_enabled,
                            path,
                        )
                    })
                    .flatten();
            }
        };
        crate::snapshot::startup_pack::resolve_startup_pack_ref(info, consume_enabled, || url)
    }

    async fn resolve_attached_drives(
        &self,
        id: &SnapshotId,
        committed: &CommittedSnapshot,
        handles: &mut Vec<CacheHandle>,
    ) -> RepositoryResult<Vec<ResolvedAttachedDrive>> {
        let mut drives = Vec::with_capacity(committed.attached_drives.len());
        for drive in &committed.attached_drives {
            let CommittedAttachedDrive::Overlaybd {
                drive_id,
                layers,
                read_only,
                virtual_size,
                mount_path,
                sub_path,
            } = drive;
            if *virtual_size == 0 {
                return Err(RepositoryError::InvalidRequest {
                    reason: format!("attached drive '{drive_id}' virtual_size must be non-zero"),
                });
            }
            let image_config_path = self
                .materialize_and_pin(
                    layers,
                    &self
                        .image_materializer
                        .drive_image_config_path(id, drive_id),
                    &format!("attached drive '{drive_id}' for snapshot '{id}'"),
                    &runtime_image_cache_key(id, &format!("drives/{drive_id}/image.json")),
                    LayerRole::AttachedDrive,
                    handles,
                )
                .await?;
            drives.push(ResolvedAttachedDrive::Overlaybd {
                drive_id: drive_id.clone(),
                image_config_path,
                read_only: *read_only,
                virtual_size: *virtual_size,
                mount_path: crate::types::normalize_mount_path_for_drive(
                    drive_id,
                    mount_path.clone(),
                )
                .unwrap_or_else(|_| crate::types::ExtraDrive::default_mount_path(drive_id)),
                sub_path: sub_path.clone(),
            });
        }
        Ok(drives)
    }

    /// Materializes an image config from `layers` into the node-local cache
    /// and pins it for the sandbox's lifetime.
    async fn materialize_and_pin(
        &self,
        layers: &[OverlaybdLayerRef],
        destination: &Path,
        label: &str,
        cache_key: &str,
        role: LayerRole,
        handles: &mut Vec<CacheHandle>,
    ) -> RepositoryResult<PathBuf> {
        // Snapshots without a persisted memory dump still get a stable
        // runtime config path.
        if role != LayerRole::Memory && layers.is_empty() {
            return Err(RepositoryError::InvalidRequest {
                reason: format!("{label} has no layers"),
            });
        }
        let handle = self
            .cache
            .ensure_cached_at(cache_key, destination.to_path_buf(), |dest| async move {
                let path = self
                    .materialize_image_config(layers, &dest, label, role)
                    .await
                    .map_err(anyhow::Error::new)?;
                tokio::fs::metadata(&path)
                    .await
                    .map(|metadata| metadata.len())
                    .map_err(|error| {
                        anyhow::Error::new(RepositoryError::backend(
                            format!("stat {label} image config '{}'", path.display()),
                            error,
                        ))
                    })
            })
            .await
            .map_err(|error| materialize_image_config_error(label, error))?;
        let path = handle.path().to_path_buf();
        handles.push(handle);
        Ok(path)
    }

    /// Checks that every managed layer is stored, then writes the config.
    async fn materialize_image_config(
        &self,
        layers: &[OverlaybdLayerRef],
        destination: &Path,
        label: &str,
        role: LayerRole,
    ) -> RepositoryResult<PathBuf> {
        let managed_layers = layers
            .iter()
            .enumerate()
            .filter_map(|(index, layer)| match layer {
                OverlaybdLayerRef::Managed(layer) => Some((index, layer.digest.clone())),
                OverlaybdLayerRef::External(_) => None,
            })
            .collect::<Vec<_>>();
        let repository = Arc::clone(&self.repository);
        validate_managed_layers(&managed_layers, label, move |digest| {
            let repository = Arc::clone(&repository);
            async move { repository.has_blob(&BlobKey::Layer { digest, role }).await }
        })
        .await?;

        let managed_repo_blob_url = self.repository.managed_layers_repo_blob_url();
        self.image_materializer
            .materialize_image_config(
                layers,
                destination,
                label,
                managed_repo_blob_url.as_deref(),
                None,
                |_, layer| async move { managed_layer_config(self.repository.as_ref(), layer, role) },
            )
            .await
    }
}

async fn validate_managed_layers<F, Fut>(
    layers: &[(usize, String)],
    label: &str,
    exists: F,
) -> RepositoryResult<()>
where
    F: Fn(String) -> Fut + Clone,
    Fut: Future<Output = RepositoryResult<bool>>,
{
    stream::iter(layers.iter().cloned())
        .map(|(index, digest)| {
            let exists = exists.clone();
            async move {
                if !exists(digest.clone()).await? {
                    return Err(RepositoryError::ArtifactNotFound {
                        artifact: format!("{label}: managed layer {index} '{digest}' is missing"),
                    });
                }
                Ok(())
            }
        })
        .buffer_unordered(LAYER_EXISTS_CONCURRENCY)
        .try_for_each(|()| async { Ok(()) })
        .await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tokio::sync::Barrier;

    use super::*;
    use crate::p2p::mock::MockTransport;

    struct DumpRepository;

    #[async_trait]
    impl Repository for DumpRepository {
        async fn fetch_blob(&self, _: &BlobKey, dest: &Path) -> RepositoryResult<u64> {
            assert!(!dest.exists(), "unverified peer bytes reached the cache");
            std::fs::write(dest, b"repository").unwrap();
            Ok(10)
        }

        async fn read_blob_range(
            &self,
            _: &BlobKey,
            offset: u64,
            len: u64,
        ) -> RepositoryResult<Vec<u8>> {
            Ok(vec![offset as u8; len as usize])
        }
    }

    async fn publish_dump(transport: &Arc<dyn P2pTransport>) -> (DumpLayerRef, BlobKey) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let data = vec![42; 4096];
        std::fs::write(file.path(), &data).unwrap();
        let layer = DumpLayerRef {
            digest: crate::digest::sha256_digest(&data),
            bytes: data.len() as u64,
            ..Default::default()
        };
        p2p::SnapshotP2pArtifact::dump_layer(&layer, file.path())
            .publish(transport)
            .await
            .unwrap();
        let key = BlobKey::Layer {
            digest: layer.digest.clone(),
            role: LayerRole::Dump,
        };
        (layer, key)
    }

    #[tokio::test]
    async fn dump_layer_checks_peer_bytes_before_cache_and_falls_back_on_miss_or_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockTransport::default());
        let transport: Arc<dyn P2pTransport> = mock.clone();
        let (layer, key) = publish_dump(&transport).await;
        let resolver = RepositoryRuntimeResolver::new(
            Arc::new(DumpRepository),
            LocalArtifactCache::new(dir.path().join("cache"), None).unwrap(),
            dir.path().join("runtime"),
            crate::image::cache::local_image_services_from_global_config().overlaybd_layers,
            Some(transport),
        );
        let fetch = |name| resolver.fetch_dump_layer(&layer, &key, dir.path().join(name));
        assert_eq!(fetch("hit").await.unwrap(), 4096);
        assert_eq!(
            std::fs::read(dir.path().join("hit")).unwrap(),
            vec![42; 4096]
        );
        *mock.blobs.write().await.values_mut().next().unwrap() = vec![43; 4096].into();
        fetch("corrupt").await.unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("corrupt")).unwrap(),
            b"repository"
        );
        mock.descriptors.write().await.clear();
        fetch("miss").await.unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("miss")).unwrap(),
            b"repository"
        );
        assert_eq!(mock.fetch_count.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn dump_ranges_discard_partial_peer_stream_and_stop_retrying_failed_peer() {
        let mock = Arc::new(MockTransport::default());
        let transport: Arc<dyn P2pTransport> = mock.clone();
        let (layer, key) = publish_dump(&transport).await;
        let reader = RepositoryRange {
            repository: Arc::new(DumpRepository),
            key,
            peer: p2p::DumpLayerPeer::lookup(Some(&transport), &layer).await,
            peer_failed: AtomicBool::new(false),
        };
        assert_eq!(reader.read(1, 2048).await.unwrap(), vec![42; 2048]);
        mock.fail_fetch_range_stream_after_first_chunk
            .store(true, Ordering::Relaxed);
        assert_eq!(reader.read(2, 2048).await.unwrap(), vec![2; 2048]);
        assert_eq!(reader.read(3, 50).await.unwrap(), vec![3; 50]);
        assert_eq!(mock.fetch_range_count.load(Ordering::Relaxed), 2);
        assert_eq!(mock.lookup_count.load(Ordering::Relaxed), 1);
    }

    struct LocalDumpRepository {
        blob_path: PathBuf,
    }

    #[async_trait]
    impl Repository for LocalDumpRepository {
        fn locate_blob(&self, _: &BlobKey) -> RepositoryResult<BlobLocation> {
            Ok(BlobLocation::Local(self.blob_path.clone()))
        }

        fn reads_blob_ranges(&self) -> bool {
            true
        }

        async fn read_blob_range(
            &self,
            _: &BlobKey,
            offset: u64,
            len: u64,
        ) -> RepositoryResult<Vec<u8>> {
            let bytes = tokio::fs::read(&self.blob_path).await.unwrap();
            Ok(bytes[offset as usize..(offset + len) as usize].to_vec())
        }
    }

    #[tokio::test]
    async fn local_repository_supports_lazy_dump_ranges_without_consulting_peers() {
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockTransport::default());
        let transport: Arc<dyn P2pTransport> = mock.clone();
        let (mut layer, _) = publish_dump(&transport).await;
        layer.files = vec![crate::snapshot::DumpLayerFile {
            name: "pages-1.img".to_string(),
            offset: 0,
            size: 4096,
        }];

        let blob_path = dir.path().join("layer.tar");
        let resolver = RepositoryRuntimeResolver::new(
            Arc::new(LocalDumpRepository {
                blob_path: blob_path.clone(),
            }),
            LocalArtifactCache::new(dir.path().join("cache"), None).unwrap(),
            dir.path().join("runtime"),
            crate::image::cache::local_image_services_from_global_config().overlaybd_layers,
            Some(transport),
        );

        let manifest_with = |layer: DumpLayerRef| {
            let vm = dir.path().join("vm_state");
            let rootfs = dir.path().join("rootfs.json");
            std::fs::write(&vm, b"{}").unwrap();
            std::fs::write(&rootfs, b"{}").unwrap();
            SandboxSnapshotManifest::new(
                crate::snapshot::CONTAINER_BACKEND,
                &vm,
                PathBuf::new(),
                0,
                rootfs,
                4096,
                &[],
            )
            .unwrap()
            .with_container(crate::snapshot::ContainerSnapshotSection {
                runtime: "runc".to_string(),
                tools_version: "0.1.2".to_string(),
                envd_port: 49983,
                auth_mount: true,
                user_namespace: false,
                resources: Default::default(),
                mounts: Vec::new(),
                dump_id: Some("d1".to_string()),
                dump_layers: vec![layer],
                hot: Vec::new(),
            })
            .unwrap()
        };

        // Missing POSIX file must fail immediately without falling back to P2P.
        let mut missing_manifest = manifest_with(layer.clone());
        let mut handles = Vec::new();
        let err = resolver
            .resolve_dump_layers(
                &SnapshotId::generate(),
                &mut missing_manifest,
                &mut handles,
                true,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, RepositoryError::ArtifactNotFound { .. }));
        assert_eq!(mock.lookup_count.load(Ordering::Relaxed), 0);

        // Present POSIX file with lazy=true populates `source` for FUSE ranged reads
        // without consulting P2P peers; lazy=false populates `path` directly.
        std::fs::write(&blob_path, vec![7u8; 4096]).unwrap();
        let mut lazy_manifest = manifest_with(layer.clone());
        resolver
            .resolve_dump_layers(
                &SnapshotId::generate(),
                &mut lazy_manifest,
                &mut handles,
                true,
            )
            .await
            .unwrap();
        let resolved_lazy = &lazy_manifest.container.as_ref().unwrap().dump_layers[0];
        assert!(resolved_lazy.archive_path().is_none());
        let reader = resolved_lazy.lazy_source().expect("lazy source");
        assert_eq!(reader.0.read(128, 64).await.unwrap(), vec![7u8; 64]);
        assert_eq!(mock.lookup_count.load(Ordering::Relaxed), 0);

        let mut eager_manifest = manifest_with(layer);
        resolver
            .resolve_dump_layers(
                &SnapshotId::generate(),
                &mut eager_manifest,
                &mut handles,
                false,
            )
            .await
            .unwrap();
        let resolved_eager = &eager_manifest.container.as_ref().unwrap().dump_layers[0];
        assert_eq!(resolved_eager.archive_path(), Some(blob_path.as_path()));
        assert!(resolved_eager.lazy_source().is_none());
    }

    fn digest(index: usize) -> String {
        format!("sha256:{index:064x}")
    }

    #[tokio::test]
    async fn validate_managed_layers_reports_missing_layer() {
        let indexed_layers = [(3, digest(3)), (7, digest(7)), (11, digest(11))];
        let missing = indexed_layers[2].1.clone();
        let expected_artifact = format!("rootfs: managed layer 11 '{missing}' is missing");

        let error = validate_managed_layers(&indexed_layers, "rootfs", move |digest| {
            let missing = missing.clone();
            async move { Ok(digest != missing) }
        })
        .await
        .unwrap_err();

        assert!(matches!(
            error,
            RepositoryError::ArtifactNotFound { artifact } if artifact == expected_artifact
        ));
    }

    #[tokio::test]
    async fn validate_managed_layers_limits_concurrency_to_sixteen() {
        let indexed_layers = (0..32)
            .map(|index| (index, digest(index)))
            .collect::<Vec<_>>();
        let in_flight = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(LAYER_EXISTS_CONCURRENCY));

        validate_managed_layers(&indexed_layers, "memory", {
            let in_flight = Arc::clone(&in_flight);
            let maximum = Arc::clone(&maximum);
            let barrier = Arc::clone(&barrier);
            move |_| {
                let in_flight = Arc::clone(&in_flight);
                let maximum = Arc::clone(&maximum);
                let barrier = Arc::clone(&barrier);
                async move {
                    let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    maximum.fetch_max(current, Ordering::SeqCst);
                    tokio::time::timeout(Duration::from_secs(1), barrier.wait())
                        .await
                        .map_err(|_| RepositoryError::Backend {
                            message: "concurrency barrier timed out".to_owned(),
                            source: None,
                        })?;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    Ok(true)
                }
            }
        })
        .await
        .unwrap();

        assert_eq!(LAYER_EXISTS_CONCURRENCY, 16);
        assert_eq!(maximum.load(Ordering::SeqCst), LAYER_EXISTS_CONCURRENCY);
    }
}
