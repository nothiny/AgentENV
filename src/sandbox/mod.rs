mod docker;
pub use docker::{DockerSandboxFactory, DOCKER_BACKEND};
mod access;
mod backend;
#[cfg(test)]
mod contract;
pub(crate) mod custom_extension;
mod envd;
mod extra_drive;
mod firecracker;
mod guest_volumes;
pub(crate) mod logs;
mod metrics;
#[cfg(test)]
pub(crate) mod mock;
mod network;
mod process;
mod registry;
mod runtime_versions;
mod tools_image;
mod ublk;

use std::{collections::HashMap, path::PathBuf};

pub(crate) use custom_extension::{
    custom_extension_params_is_empty, CustomExtensionClient, CustomExtensionParams,
};

pub use crate::types::RuntimeArtifactSet;
use crate::types::{ImageConfigs, SandboxId};

pub use crate::snapshot::{SandboxSnapshotManifest, FIRECRACKER_BACKEND};
pub use crate::types::{
    normalize_mount_path, normalize_mount_path_for_drive, validate_drive_id, validate_mount_path,
    validate_sub_path, ExtraDrive, ExtraDriveKind,
};
pub use ::envd::process::Signal;
pub use access::{EnvdAccessToken, SandboxAccessTokenGenerator};
pub use backend::{
    publish_captured, BackendCapability, CapturedSandboxSnapshot, ForkCapability, PauseCapability,
    PausedSandboxState, PreparedSandboxImage, ResidentCapability, ResidentIdentity, ResidentStatus,
    SandboxBackend, SandboxBackendFactory, SandboxCaptureError, SandboxCaptureResult,
    SandboxExecutor, SandboxForkResult, SandboxForkSpec, SandboxInteraction, SandboxRuntimeInfo,
    SnapshotCapability, UnsupportedCapability, VolumeCapability,
};
pub(crate) use firecracker::record_startup_pack;
pub use firecracker::{
    FirecrackerCaptureArtifacts, FirecrackerCommonConfig, FirecrackerPausedState, FirecrackerPool,
    FirecrackerRuntimePolicy, FirecrackerSandbox, FirecrackerSandboxConfig,
    FirecrackerSandboxFactory, FirecrackerSnapshotConfig,
};
pub use logs::SandboxLogEntry;
pub use metrics::SandboxMetric;
pub(crate) use network::{prepare_runtime as prepare_network_runtime, NetworkManager};
pub use network::{
    BaseSandboxNetworkPolicy, SandboxNetworkEgressPolicy, SandboxNetworkPolicy,
    ALL_INTERNET_TRAFFIC_CIDR,
};
pub use process::{Executor, ProcessHandle, ProcessOpts, ProcessOutput};
pub use registry::{
    BackendAvailability, BackendDescriptor, BackendId, BackendRegistry, BackendRegistryError,
};
pub use runtime_versions::probe_runtime_versions;
pub(crate) use tools_image::resolve_tools_image;
pub use ublk::{OverlaybdConfig, UblkBackend, UblkConfig, UblkDaemonConfig, UblkDeviceManager};

#[derive(Clone, Debug)]
pub struct FreshSandboxBuildSpec {
    pub backend_options: Option<BackendOptions>,
    pub context: crate::snapshot::CommandContext,
    pub resources: crate::types::SandboxResources,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirecrackerFreshOptions {
    pub image_config_path: PathBuf,
    #[serde(default)]
    pub extra_drives: Vec<ExtraDrive>,
    pub extra_boot_args: Option<String>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirecrackerImageOptions {
    pub extra_boot_args: Option<String>,
}

impl BackendOptions {
    pub fn firecracker(settings: impl serde::Serialize) -> Self {
        Self {
            backend: FIRECRACKER_BACKEND.into(),
            version: 1,
            settings: serde_json::to_value(settings).expect("Firecracker options serialize"),
        }
    }

    pub(crate) fn decode_firecracker<T: serde::de::DeserializeOwned>(&self) -> anyhow::Result<T> {
        anyhow::ensure!(
            self.backend == FIRECRACKER_BACKEND,
            "options backend does not match Firecracker"
        );
        anyhow::ensure!(
            self.version == 1,
            "unsupported Firecracker options version {}",
            self.version
        );
        Ok(serde_json::from_value(self.settings.clone())?)
    }
}

/// High-level launch request consumed by sandbox backend factories.
///
/// Carries launch-time inputs from upper layers (for example orchestrator)
/// into backend construction.
#[derive(Clone, Debug, Default)]
pub struct SandboxLaunchConfig {
    /// Stable sandbox identity
    pub sandbox_id: SandboxId,
    /// Snapshot/template identity
    pub snapshot_id: String,
    /// One-off environment variable overrides to apply on top of snapshot defaults.
    pub env_vars: Option<HashMap<String, String>>,
    /// Per-sandbox egress policy.
    pub network: Option<SandboxNetworkPolicy>,
    /// Versioned options interpreted by the selected backend.
    pub backend_options: Option<BackendOptions>,
    /// Opaque user-provided JSON passed through to the custom extension hooks.
    /// Takes precedence over any value persisted in the source snapshot.
    pub custom_extension_params: Option<CustomExtensionParams>,
    /// Runtime-only credential used by envd. The token is never serialized and
    /// its Debug representation is redacted.
    pub envd_access_token: Option<EnvdAccessToken>,
}

impl SandboxLaunchConfig {
    pub(crate) fn new(sandbox_id: SandboxId, snapshot_id: impl Into<String>) -> Self {
        Self {
            sandbox_id,
            snapshot_id: snapshot_id.into(),
            env_vars: None,
            network: None,
            backend_options: None,
            custom_extension_params: None,
            envd_access_token: None,
        }
    }

    pub(crate) fn with_image_configs(self, image_configs: &ImageConfigs) -> Self {
        self.with_firecracker_options(FirecrackerLaunchOptions::from_image_configs(image_configs))
    }

    pub fn with_firecracker_options(mut self, options: FirecrackerLaunchOptions) -> Self {
        self.backend_options = Some(BackendOptions::firecracker(options));
        self
    }

    pub(crate) fn firecracker_options(&self) -> anyhow::Result<FirecrackerLaunchOptions> {
        let Some(options) = &self.backend_options else {
            return Ok(FirecrackerLaunchOptions::default());
        };
        options.decode_firecracker()
    }
}

#[derive(Clone, Debug)]
pub struct BackendOptions {
    pub backend: String,
    pub version: u32,
    pub settings: serde_json::Value,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FirecrackerLaunchOptions {
    pub extra_mmds: serde_json::Map<String, serde_json::Value>,
    pub extra_drives: Vec<ExtraDrive>,
    pub extra_drives_in_snapshot: bool,
}

impl FirecrackerLaunchOptions {
    pub(crate) fn from_image_configs(image_configs: &ImageConfigs) -> Self {
        let mut options = Self::default();
        if !image_configs.is_empty() {
            options
                .extra_mmds
                .insert("imageConfigs".to_string(), image_configs.to_value());
        }
        options
    }
}

#[cfg(test)]
mod backend_options_tests {
    use super::*;

    #[test]
    fn rejects_incompatible_firecracker_launch_options() {
        let mut config = SandboxLaunchConfig::default()
            .with_firecracker_options(FirecrackerLaunchOptions::default());
        assert!(config.firecracker_options().is_ok());
        config.backend_options.as_mut().unwrap().settings["unknown"] = serde_json::json!(true);
        assert!(config.firecracker_options().is_err());
        config.backend_options.as_mut().unwrap().settings = serde_json::json!({});
        config.backend_options.as_mut().unwrap().version = 2;
        assert!(config.firecracker_options().is_err());
        config.backend_options.as_mut().unwrap().version = 1;
        config.backend_options.as_mut().unwrap().backend = "mock".into();
        assert!(config.firecracker_options().is_err());
    }
}
