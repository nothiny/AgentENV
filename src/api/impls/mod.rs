mod admin;
mod attached_drives;
pub(crate) mod auth;
pub(crate) mod image_build;
mod pagination;
mod sandbox;
mod snapshots;
mod template;
mod template_helpers;
mod volumes;

use std::sync::Arc;

use anyhow::Error as AnyhowError;
use async_trait::async_trait;

use super::proxy::{build_proxy_client, ProxyClient};
use crate::api_key::ApiKey;
use crate::cfg::ConfigManager;
use crate::image::ImageResolver;
use crate::observability::ObservabilityService;
use crate::orchestrator::Orchestrator;
use crate::repository::RepositoryError;
use crate::snapshot::SnapshotManager;
use crate::template::TemplateBuilder;
use crate::types::SandboxBackendKind;
use crate::volume::VolumeManager;
use agentenv_http_server::{apis, models};

#[derive(Clone, Debug)]
pub struct Claims;

impl From<models::LogLevel> for crate::logging::LogLevel {
    fn from(level: models::LogLevel) -> Self {
        match level {
            models::LogLevel::Debug => Self::Debug,
            models::LogLevel::Info => Self::Info,
            models::LogLevel::Warn => Self::Warn,
            models::LogLevel::Error => Self::Error,
        }
    }
}

impl From<crate::logging::LogLevel> for models::LogLevel {
    fn from(level: crate::logging::LogLevel) -> Self {
        match level {
            crate::logging::LogLevel::Debug => Self::Debug,
            crate::logging::LogLevel::Info => Self::Info,
            crate::logging::LogLevel::Warn => Self::Warn,
            crate::logging::LogLevel::Error => Self::Error,
        }
    }
}

#[derive(Clone)]
pub struct ApiImpl {
    orchestrator: Arc<Orchestrator>,
    snapshot_manager: Arc<SnapshotManager>,
    template_builder: Arc<TemplateBuilder>,
    image_resolver: Arc<ImageResolver>,
    volume_manager: Arc<VolumeManager>,
    observability: Option<Arc<ObservabilityService>>,
    proxy_client: ProxyClient,
    sandbox_proxy_domains: Vec<String>,
    api_key: ApiKey,
    build_sessions: Arc<image_build::BuildSessions>,
    build_logs: crate::template::logs::BuildLogs,
}

impl ApiImpl {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        orchestrator: Arc<Orchestrator>,
        snapshot_manager: Arc<SnapshotManager>,
        template_builder: Arc<TemplateBuilder>,
        image_resolver: Arc<ImageResolver>,
        volume_manager: Arc<VolumeManager>,
        observability: Option<Arc<ObservabilityService>>,
        sandbox_proxy_domains: Vec<String>,
        api_key: ApiKey,
    ) -> Self {
        Self {
            orchestrator,
            snapshot_manager,
            template_builder,
            image_resolver,
            volume_manager,
            observability,
            proxy_client: build_proxy_client(),
            sandbox_proxy_domains,
            api_key,
            build_sessions: Arc::new(image_build::BuildSessions::default()),
            build_logs: Default::default(),
        }
    }

    pub(crate) fn orchestrator(&self) -> Arc<Orchestrator> {
        Arc::clone(&self.orchestrator)
    }

    pub(crate) fn proxy_client(&self) -> &ProxyClient {
        &self.proxy_client
    }

    pub(crate) fn sandbox_proxy_domains(&self) -> &[String] {
        &self.sandbox_proxy_domains
    }

    pub(crate) fn image_resolver(&self) -> Arc<ImageResolver> {
        Arc::clone(&self.image_resolver)
    }

    /// Returns the optional observability service backing node/admin
    /// observability endpoints. This is `None` when the server is configured
    /// with `observability.enabled = false`.
    pub(crate) fn observability(&self) -> Option<Arc<ObservabilityService>> {
        self.observability.as_ref().map(Arc::clone)
    }

    fn error(code: i32, message: impl Into<String>) -> models::Error {
        models::Error::new(code, message.into())
    }

    /// Template builds run on Firecracker, or on the container backend
    /// where it can capture snapshots.
    fn require_template_build_backend() -> Result<(), models::Error> {
        let config = ConfigManager::global_config();
        if config.backend_enabled(SandboxBackendKind::Firecracker)
            || (config.backend_enabled(SandboxBackendKind::Container)
                && SandboxBackendKind::Container
                    .supports(crate::types::BackendCapability::Snapshot))
        {
            return Ok(());
        }
        let mut error = Self::error(
            400,
            "template builds need the firecracker backend, or a container backend that can capture snapshots (CRIU)",
        );
        error.reason = Some("backend_not_enabled".to_owned());
        Err(error)
    }

    /// Dockerfile (BuildKit) and image-only builds run in Firecracker builder sandboxes.
    fn require_firecracker_for_builds() -> Result<(), models::Error> {
        if ConfigManager::global_config().backend_enabled(SandboxBackendKind::Firecracker) {
            return Ok(());
        }
        let mut error = Self::error(
            400,
            "template and image builds run in Firecracker sandboxes, and this node does not enable the firecracker backend",
        );
        error.reason = Some("backend_not_enabled".to_owned());
        Err(error)
    }

    fn internal_error(err: &dyn std::error::Error) -> models::Error {
        let mut message = err.to_string();
        let mut current = err.source();
        while let Some(source) = current {
            let cause = source.to_string();
            if cause != message {
                message.push_str(": ");
                message.push_str(&cause);
            }
            current = source.source();
        }
        Self::error(500, message)
    }

    fn repository_error(err: &RepositoryError) -> models::Error {
        match err {
            RepositoryError::InvalidRequest { .. } => Self::error(400, err.to_string()),
            RepositoryError::SnapshotNotFound { .. }
            | RepositoryError::VolumeNotFound { .. }
            | RepositoryError::AliasNotFound { .. }
            | RepositoryError::ArtifactNotFound { .. }
            | RepositoryError::ManagedLayerNotFound { .. } => Self::error(404, err.to_string()),
            RepositoryError::AliasConflict { .. }
            | RepositoryError::VolumeNameConflict { .. }
            | RepositoryError::IntegrityMismatch { .. } => Self::error(409, err.to_string()),
            RepositoryError::Unsupported { .. } => Self::error(500, err.to_string()),
            RepositoryError::Backend { .. } => Self::internal_error(err),
        }
    }

    fn snapshot_manager_error(err: &AnyhowError) -> models::Error {
        if let Some(repo_err) = err
            .chain()
            .find_map(|e| e.downcast_ref::<RepositoryError>())
        {
            Self::repository_error(repo_err)
        } else {
            Self::internal_error(err.as_ref())
        }
    }

    /// Maps repository errors produced by build/publish flows to a client-facing
    /// error. `AliasConflict`, `InvalidRequest`, and `IntegrityMismatch` are
    /// treated as client-side input problems and returned as 400; any other
    /// variant falls back to `None` so the caller can choose a 500 default.
    fn bad_request_for_repository_build_error(err: &RepositoryError) -> Option<models::Error> {
        match err {
            RepositoryError::InvalidRequest { .. }
            | RepositoryError::AliasConflict { .. }
            | RepositoryError::IntegrityMismatch { .. } => Some(Self::error(400, err.to_string())),
            _ => None,
        }
    }

    /// Dispatches a built-up `models::Error` into either a 400 or 500 response
    /// variant based on its `code`. Keeps build/publish endpoints consistent
    /// across templates and snapshots.
    fn client_or_server_response<R>(
        err: models::Error,
        bad_request: impl FnOnce(models::Error) -> R,
        server_error: impl FnOnce(models::Error) -> R,
    ) -> R {
        if err.code == 400 {
            bad_request(err)
        } else {
            server_error(err)
        }
    }
}

#[async_trait]
impl apis::ErrorHandler<()> for ApiImpl {}

#[async_trait]
impl apis::default::Default<()> for ApiImpl {
    async fn health_get(
        &self,
        _method: &http::Method,
        _host: &headers::Host,
        _cookies: &axum_extra::extract::CookieJar,
    ) -> Result<apis::default::HealthGetResponse, ()> {
        Ok(apis::default::HealthGetResponse::Status204_TheServiceIsHealthy)
    }
}
