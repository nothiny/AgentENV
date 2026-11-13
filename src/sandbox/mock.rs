//! In-process mock sandbox backend for unit testing.
//!
//! [`MockSandboxBackend`] immediately completes all lifecycle operations
//! without starting any real process. It is used by
//! [`MockBackendFactory`] to power Orchestrator unit tests that do not
//! need a real VM.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use std::{sync::Mutex, thread};

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use tokio::time::sleep;

use super::backend::{
    CapturedSandboxSnapshot, ForkCapability, PauseCapability, PausedSandboxState, SandboxBackend,
    SandboxBackendFactory, SandboxCaptureResult, SandboxForkResult, SandboxForkSpec,
    SandboxRuntimeInfo, SnapshotCapability, VolumeCapability,
};
use super::{FreshSandboxBuildSpec, SandboxCaptureError, SandboxLaunchConfig};
use crate::sandbox::CustomExtensionParams;
use crate::snapshot::RunnableSnapshot;
use crate::types::RuntimeArtifactSet;

#[derive(Debug)]
pub struct MockSnapshot;

impl PausedSandboxState for MockSnapshot {
    fn encode(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }

    fn runtime_artifacts(&self) -> RuntimeArtifactSet {
        RuntimeArtifactSet::empty()
    }
}

#[derive(Debug)]
struct MockCheckpoint;

impl PausedSandboxState for MockCheckpoint {
    fn backend(&self) -> &str {
        "mock"
    }

    fn schema_version(&self) -> u32 {
        2
    }

    fn encode(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({"mockCheckpoint": true}))
    }

    fn runtime_artifacts(&self) -> RuntimeArtifactSet {
        RuntimeArtifactSet::empty()
    }
}

#[derive(Debug)]
pub struct MockCapturedSnapshot;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum MockOperation {
    Build,
    BuildFromSnapshot,
    Start,
    StartNowait,
    SetFrozen,
    InspectResident,
    WaitForReady,
    Pause,
    Resume,
    Snapshot,
    CaptureToDir,
    SnapshotVolumes,
    ThawVolumes,
    Fork,
    ForkChild,
    Stop,
    UpdateNetwork,
}

#[derive(Clone, Debug)]
pub enum MockAction {
    Succeed,
    SucceedAfter(Duration),
    Fail { message: String },
    FailTerminal { message: String },
    FailAfter { delay: Duration, message: String },
}

#[derive(Default)]
pub struct MockBehavior {
    actions: Mutex<HashMap<MockOperation, VecDeque<MockAction>>>,
    on_operation: Mutex<HashMap<MockOperation, Arc<dyn Fn() + Send + Sync>>>,
    runtime_info: Mutex<SandboxRuntimeInfo>,
    envd: Mutex<Option<Arc<dyn super::SandboxInteraction>>>,
    source_config_paths: Mutex<Vec<std::path::PathBuf>>,
    stop_calls: AtomicUsize,
    update_network_calls: AtomicUsize,
    resident: Option<(super::ResidentIdentity, Mutex<super::ResidentStatus>)>,
    disabled_capabilities: Vec<crate::sandbox::BackendCapability>,
    service_proxy_disabled: bool,
    private_checkpoint: bool,
}

impl MockBehavior {
    pub fn set_envd(&self, envd: Arc<dyn super::SandboxInteraction>) {
        *self.envd.lock().unwrap() = Some(envd);
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn resident() -> Self {
        Self {
            resident: Some((
                super::ResidentIdentity {
                    backend: "mock".into(),
                    instance: uuid::Uuid::new_v4(),
                    fingerprint: None,
                },
                Mutex::new(super::ResidentStatus::Missing),
            )),
            ..Self::default()
        }
    }

    pub fn without_capabilities(
        disabled_capabilities: Vec<crate::sandbox::BackendCapability>,
    ) -> Self {
        Self {
            disabled_capabilities,
            ..Self::default()
        }
    }

    pub fn without_service_proxy(mut self) -> Self {
        self.service_proxy_disabled = true;
        self
    }

    pub fn with_private_checkpoint(mut self) -> Self {
        self.private_checkpoint = true;
        self
    }

    pub fn push_action(&self, operation: MockOperation, action: MockAction) {
        let mut actions = self.actions.lock().expect("mock behavior mutex poisoned");
        actions.entry(operation).or_default().push_back(action);
    }

    pub fn set_on_operation(&self, operation: MockOperation, hook: Arc<dyn Fn() + Send + Sync>) {
        self.on_operation
            .lock()
            .expect("on_operation mutex poisoned")
            .insert(operation, hook);
    }

    pub fn set_runtime_info(&self, runtime_info: SandboxRuntimeInfo) {
        *self
            .runtime_info
            .lock()
            .expect("runtime_info mutex poisoned") = runtime_info;
    }

    fn runtime_info(&self) -> SandboxRuntimeInfo {
        self.runtime_info
            .lock()
            .expect("runtime_info mutex poisoned")
            .clone()
    }

    pub fn set_source_config_paths(&self, paths: Vec<std::path::PathBuf>) {
        *self
            .source_config_paths
            .lock()
            .expect("source_config_paths mutex poisoned") = paths;
    }

    fn source_config_paths(&self) -> Vec<std::path::PathBuf> {
        self.source_config_paths
            .lock()
            .expect("source_config_paths mutex poisoned")
            .clone()
    }

    pub fn stop_calls(&self) -> usize {
        self.stop_calls.load(Ordering::Relaxed)
    }

    pub fn update_network_calls(&self) -> usize {
        self.update_network_calls.load(Ordering::Relaxed)
    }

    fn pop_action(&self, operation: MockOperation) -> MockAction {
        let mut actions = self.actions.lock().expect("mock behavior mutex poisoned");
        actions
            .get_mut(&operation)
            .and_then(VecDeque::pop_front)
            .unwrap_or(MockAction::Succeed)
    }

    fn run_operation_hook(&self, operation: MockOperation) {
        if let Some(hook) = self
            .on_operation
            .lock()
            .expect("on_operation mutex poisoned")
            .get(&operation)
            .cloned()
        {
            hook();
        }
    }

    async fn run_async_action<E, F, G>(
        action: MockAction,
        fail: F,
        fail_terminal: G,
    ) -> std::result::Result<(), E>
    where
        F: FnOnce(String) -> E,
        G: FnOnce(String) -> E,
    {
        match action {
            MockAction::Succeed => Ok(()),
            MockAction::SucceedAfter(delay) => {
                sleep(delay).await;
                Ok(())
            }
            MockAction::Fail { message } => Err(fail(message)),
            MockAction::FailTerminal { message } => Err(fail_terminal(message)),
            MockAction::FailAfter { delay, message } => {
                sleep(delay).await;
                Err(fail(message))
            }
        }
    }

    fn run_sync_action<E, F, G>(
        action: MockAction,
        fail: F,
        fail_terminal: G,
    ) -> std::result::Result<(), E>
    where
        F: FnOnce(String) -> E,
        G: FnOnce(String) -> E,
    {
        match action {
            MockAction::Succeed => Ok(()),
            MockAction::SucceedAfter(delay) => {
                thread::sleep(delay);
                Ok(())
            }
            MockAction::Fail { message } => Err(fail(message)),
            MockAction::FailTerminal { message } => Err(fail_terminal(message)),
            MockAction::FailAfter { delay, message } => {
                thread::sleep(delay);
                Err(fail(message))
            }
        }
    }

    async fn apply_capture_result(&self, operation: MockOperation) -> SandboxCaptureResult<()> {
        self.run_operation_hook(operation);
        Self::run_async_action(
            self.pop_action(operation),
            |message| SandboxCaptureError::recoverable(anyhow!(message)),
            |message| SandboxCaptureError::terminal(anyhow!(message)),
        )
        .await
    }

    async fn apply_async(&self, operation: MockOperation) -> Result<()> {
        self.run_operation_hook(operation);
        match operation {
            MockOperation::Stop => {
                self.stop_calls.fetch_add(1, Ordering::Relaxed);
            }
            MockOperation::UpdateNetwork => {
                self.update_network_calls.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }

        Self::run_async_action(
            self.pop_action(operation),
            |message| anyhow!(message),
            |message| anyhow!(message),
        )
        .await
    }

    fn apply_sync(&self, operation: MockOperation) -> Result<()> {
        Self::run_sync_action(
            self.pop_action(operation),
            |message| anyhow!(message),
            |message| anyhow!(message),
        )
    }
}

// ── MockSandboxBackend ────────────────────────────────────────────────────────

/// A no-op sandbox backend for unit tests.
///
/// All lifecycle operations succeed immediately; no real processes are spawned.
pub struct MockSandboxBackend {
    behavior: Arc<MockBehavior>,
    host_ip: Option<std::net::Ipv4Addr>,
    volumes_frozen: bool,
}

impl MockSandboxBackend {
    pub fn new(behavior: Arc<MockBehavior>) -> Self {
        Self::new_with_host_ip(behavior, Some(std::net::Ipv4Addr::new(127, 0, 0, 1)))
    }

    pub fn new_with_host_ip(
        behavior: Arc<MockBehavior>,
        host_ip: Option<std::net::Ipv4Addr>,
    ) -> Self {
        Self {
            behavior,
            host_ip,
            volumes_frozen: false,
        }
    }
}

#[async_trait]
impl SandboxBackend for MockSandboxBackend {
    fn interaction(&self) -> Option<Arc<dyn super::SandboxInteraction>> {
        self.behavior.envd.lock().unwrap().clone()
    }

    async fn start(&mut self) -> Result<()> {
        self.behavior.apply_async(MockOperation::Start).await
    }

    async fn start_nowait(&mut self) -> Result<()> {
        self.behavior
            .apply_async(MockOperation::StartNowait)
            .await?;
        if let Some((_, status)) = &self.behavior.resident {
            *status.lock().unwrap() = super::ResidentStatus::Running;
        }
        Ok(())
    }

    async fn wait_for_ready(&self) -> Result<()> {
        self.behavior.apply_async(MockOperation::WaitForReady).await
    }

    async fn stop(&mut self) -> Result<()> {
        self.behavior.apply_async(MockOperation::Stop).await?;
        if let Some((_, status)) = &self.behavior.resident {
            *status.lock().unwrap() = super::ResidentStatus::Missing;
        }
        self.volumes_frozen = false;
        Ok(())
    }

    fn service_proxy_ip(&self) -> Result<Option<std::net::Ipv4Addr>> {
        if self.behavior.service_proxy_disabled {
            return Ok(None);
        }
        self.host_ip
            .map(Some)
            .context("sandbox missing host interaction IP after start")
    }

    fn runtime_info(&self) -> SandboxRuntimeInfo {
        self.behavior.runtime_info()
    }

    fn startup_artifacts(&self) -> RuntimeArtifactSet {
        RuntimeArtifactSet::from_overlaybd_image_configs(self.behavior.source_config_paths())
    }

    async fn update_network_policy(
        &mut self,
        _policy: Option<super::SandboxNetworkPolicy>,
    ) -> Result<()> {
        self.behavior
            .apply_async(MockOperation::UpdateNetwork)
            .await
    }

    fn update_custom_extension_params(&mut self, _params: Option<CustomExtensionParams>) {}
    fn resident_ops(&mut self) -> Option<&mut dyn super::ResidentCapability> {
        if self.behavior.resident.is_some() {
            Some(self)
        } else {
            None
        }
    }

    fn pause_ops(&mut self) -> Option<&mut dyn PauseCapability> {
        if self
            .behavior
            .disabled_capabilities
            .contains(&crate::sandbox::BackendCapability::Pause)
        {
            return None;
        }
        Some(self)
    }
    fn snapshot_ops(&mut self) -> Option<&mut dyn SnapshotCapability> {
        if self
            .behavior
            .disabled_capabilities
            .contains(&crate::sandbox::BackendCapability::Snapshot)
        {
            return None;
        }
        Some(self)
    }
    fn fork_ops(&mut self) -> Option<&mut dyn ForkCapability> {
        if self
            .behavior
            .disabled_capabilities
            .contains(&crate::sandbox::BackendCapability::Fork)
        {
            return None;
        }
        Some(self)
    }
    fn volume_ops(&mut self) -> Option<&mut dyn VolumeCapability> {
        if self
            .behavior
            .disabled_capabilities
            .contains(&crate::sandbox::BackendCapability::Volumes)
        {
            return None;
        }
        Some(self)
    }
}

#[async_trait]
impl super::ResidentCapability for MockSandboxBackend {
    fn resident_identity(&self) -> super::ResidentIdentity {
        self.behavior.resident.as_ref().unwrap().0.clone()
    }

    async fn set_frozen(&mut self, frozen: bool) -> Result<()> {
        self.behavior.apply_async(MockOperation::SetFrozen).await?;
        *self.behavior.resident.as_ref().unwrap().1.lock().unwrap() = if frozen {
            super::ResidentStatus::Frozen
        } else {
            super::ResidentStatus::Running
        };
        Ok(())
    }

    async fn resident_status(&mut self) -> Result<super::ResidentStatus> {
        self.behavior
            .apply_async(MockOperation::InspectResident)
            .await?;
        Ok(*self.behavior.resident.as_ref().unwrap().1.lock().unwrap())
    }
}

#[async_trait]
impl PauseCapability for MockSandboxBackend {
    async fn perform_pause(
        &mut self,
        _artifact_root: Option<&Path>,
    ) -> SandboxCaptureResult<Arc<dyn PausedSandboxState>> {
        let pause_result = self
            .behavior
            .apply_capture_result(MockOperation::Pause)
            .await;
        if let Err(pause_err) = pause_result {
            if pause_err.is_terminal() {
                return Err(pause_err);
            }
            if let Err(resume_err) = self.behavior.apply_async(MockOperation::Resume).await {
                return Err(SandboxCaptureError::terminal(anyhow!(
                    "pause failed and sandbox could not be resumed: pause error: {pause_err}; resume error: {resume_err:#}"
                )));
            }
            return Err(pause_err);
        }
        if self.behavior.private_checkpoint {
            Ok(Arc::new(MockCheckpoint))
        } else {
            Ok(Arc::new(MockSnapshot))
        }
    }

    async fn perform_resume(&mut self) -> Result<()> {
        self.behavior.apply_async(MockOperation::Resume).await
    }
}

#[async_trait]
impl SnapshotCapability for MockSandboxBackend {
    async fn perform_snapshot(&mut self) -> SandboxCaptureResult<CapturedSandboxSnapshot> {
        self.behavior
            .apply_capture_result(MockOperation::Snapshot)
            .await?;
        Ok(CapturedSandboxSnapshot::new(
            crate::snapshot::SandboxSnapshotManifest::for_test(4096, &[]),
            MockCapturedSnapshot,
        ))
    }

    async fn perform_capture_to_dir(
        &mut self,
        _at: &std::path::Path,
    ) -> SandboxCaptureResult<(
        crate::sandbox::SandboxSnapshotManifest,
        Option<Box<dyn std::any::Any + Send>>,
    )> {
        self.behavior
            .apply_capture_result(MockOperation::CaptureToDir)
            .await?;
        Ok((
            crate::sandbox::SandboxSnapshotManifest::for_test(4096, &[]),
            None,
        ))
    }
}

#[async_trait]
impl ForkCapability for MockSandboxBackend {
    async fn perform_fork(
        &mut self,
        spec: &[SandboxForkSpec],
    ) -> SandboxCaptureResult<Vec<SandboxForkResult>> {
        self.behavior
            .apply_capture_result(MockOperation::Fork)
            .await?;
        Ok(spec
            .iter()
            .map(|_| {
                self.behavior
                    .apply_sync(MockOperation::ForkChild)
                    .map(|()| {
                        Box::new(Self::new_with_host_ip(
                            Arc::clone(&self.behavior),
                            self.host_ip,
                        )) as Box<dyn SandboxBackend>
                    })
            })
            .collect())
    }
}

#[async_trait]
impl VolumeCapability for MockSandboxBackend {
    async fn perform_snapshot_volumes(&mut self) -> SandboxCaptureResult<()> {
        self.behavior
            .apply_capture_result(MockOperation::SnapshotVolumes)
            .await
    }

    async fn perform_freeze_and_snapshot_volumes(&mut self) -> SandboxCaptureResult<()> {
        assert!(!self.volumes_frozen, "volumes already frozen");
        let result = self.snapshot_volumes().await;
        self.volumes_frozen = result
            .as_ref()
            .err()
            .is_none_or(|error| error.is_terminal());
        result
    }

    async fn perform_thaw_volumes(&mut self) -> Result<()> {
        anyhow::ensure!(self.volumes_frozen, "volumes are not frozen");
        self.behavior
            .apply_async(MockOperation::ThawVolumes)
            .await?;
        self.volumes_frozen = false;
        Ok(())
    }
}

// ── MockBackendFactory ────────────────────────────────────────────────────────

/// Factory that produces [`MockSandboxBackend`] instances.
///
/// Produced backends use deterministic placeholder values suitable for
/// asserting against in tests.
pub struct MockBackendFactory {
    behavior: Arc<MockBehavior>,
    host_ip: Option<std::net::Ipv4Addr>,
}

impl MockBackendFactory {
    pub fn new() -> Self {
        Self::with_behavior(Arc::new(MockBehavior::new()))
    }

    pub fn with_behavior(behavior: Arc<MockBehavior>) -> Self {
        Self::with_behavior_and_host_ip(behavior, Some(std::net::Ipv4Addr::new(127, 0, 0, 1)))
    }

    pub fn with_behavior_and_host_ip(
        behavior: Arc<MockBehavior>,
        host_ip: Option<std::net::Ipv4Addr>,
    ) -> Self {
        Self { behavior, host_ip }
    }
}

impl Default for MockBackendFactory {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl SandboxBackendFactory for MockBackendFactory {
    async fn reconnect_resident(
        &self,
        _id: crate::types::SandboxId,
        identity: &super::ResidentIdentity,
        _token: Option<super::EnvdAccessToken>,
    ) -> Result<Option<Box<dyn SandboxBackend>>> {
        let Some((expected, status)) = &self.behavior.resident else {
            return Ok(None);
        };
        anyhow::ensure!(identity == expected, "incorrect resident identity");
        if *status.lock().unwrap() == super::ResidentStatus::Missing {
            return Ok(None);
        }
        Ok(Some(Box::new(MockSandboxBackend::new_with_host_ip(
            self.behavior.clone(),
            self.host_ip,
        ))))
    }

    fn capability_limit(&self) -> &'static [crate::sandbox::BackendCapability] {
        crate::sandbox::BackendCapability::ALL
    }

    fn build(
        &self,
        _build_spec: FreshSandboxBuildSpec,
        _launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        self.behavior.apply_sync(MockOperation::Build)?;
        Ok(Box::new(MockSandboxBackend::new_with_host_ip(
            Arc::clone(&self.behavior),
            self.host_ip,
        )))
    }

    fn build_from_snapshot(
        &self,
        _snapshot: &RunnableSnapshot,
        _launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        self.behavior.apply_sync(MockOperation::Build)?;
        Ok(Box::new(MockSandboxBackend::new_with_host_ip(
            Arc::clone(&self.behavior),
            self.host_ip,
        )))
    }

    fn build_from_paused_state(
        &self,
        _sandbox_id: crate::types::SandboxId,
        state: &dyn PausedSandboxState,
        _envd_access_token: Option<super::EnvdAccessToken>,
    ) -> Result<Box<dyn SandboxBackend>> {
        if self.behavior.private_checkpoint {
            anyhow::ensure!(
                state.downcast_ref::<MockCheckpoint>().is_some(),
                "expected a private mock checkpoint"
            );
        }
        self.behavior.apply_sync(MockOperation::BuildFromSnapshot)?;
        Ok(Box::new(MockSandboxBackend::new_with_host_ip(
            Arc::clone(&self.behavior),
            self.host_ip,
        )))
    }

    fn decode_paused_state(
        &self,
        _artifact_root: std::path::PathBuf,
        _state: serde_json::Value,
    ) -> Result<Arc<dyn PausedSandboxState>> {
        Ok(Arc::new(MockSnapshot))
    }

    fn decode_checkpoint(
        &self,
        backend: &str,
        version: u32,
        root: std::path::PathBuf,
        payload: serde_json::Value,
    ) -> Result<Arc<dyn PausedSandboxState>> {
        if self.behavior.private_checkpoint {
            let checkpoint = MockCheckpoint;
            anyhow::ensure!(
                backend == checkpoint.backend()
                    && version == checkpoint.schema_version()
                    && payload == checkpoint.encode()?,
                "invalid private mock checkpoint"
            );
            return Ok(Arc::new(checkpoint));
        }
        anyhow::ensure!(
            backend == crate::snapshot::FIRECRACKER_BACKEND && version == 1,
            "unsupported checkpoint backend or schema"
        );
        self.decode_paused_state(root, payload)
    }
}
