use std::collections::{hash_map::Entry, HashMap};
use std::path::PathBuf;

use anyhow::Result;
use serde_json::Value;
use thiserror::Error;

use super::{
    BackendCapability, EnvdAccessToken, FreshSandboxBuildSpec, PausedSandboxState, SandboxBackend,
    SandboxBackendFactory, SandboxLaunchConfig,
};
use crate::snapshot::RunnableSnapshot;
use crate::types::SandboxId;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct BackendId(String);

impl BackendId {
    pub fn new(value: &str) -> Result<Self, BackendRegistryError> {
        let mut bytes = value.bytes();
        if value.len() > 64
            || !bytes.next().is_some_and(|first| first.is_ascii_lowercase())
            || !bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(BackendRegistryError::InvalidId(value.to_owned()));
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for BackendId {
    fn default() -> Self {
        Self(crate::snapshot::FIRECRACKER_BACKEND.to_owned())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendAvailability {
    Disabled,
    Unready,
    Ready,
}

pub struct BackendDescriptor<'a> {
    pub id: &'a BackendId,
    pub availability: BackendAvailability,
    pub capability_limit: &'static [BackendCapability],
}

impl BackendDescriptor<'_> {
    pub fn ready_capabilities(&self) -> &'static [BackendCapability] {
        if self.availability == BackendAvailability::Ready {
            self.capability_limit
        } else {
            &[]
        }
    }
}

#[derive(Debug, Error)]
pub enum BackendRegistryError {
    #[error("invalid backend identifier {0:?}")]
    InvalidId(String),
    #[error("backend {0} already registered")]
    Duplicate(String),
    #[error("unknown backend {0}")]
    Unknown(String),
    #[error("backend {0} is disabled")]
    Disabled(String),
    #[error("backend {0} is not ready")]
    Unready(String),
}

#[derive(Default)]
pub struct BackendRegistry {
    entries: HashMap<BackendId, (BackendAvailability, Box<dyn SandboxBackendFactory>)>,
}

impl BackendRegistry {
    pub fn requires_firecracker_host(&self) -> bool {
        self.entries.values().any(|(availability, factory)| {
            *availability != BackendAvailability::Disabled && factory.requires_firecracker_host()
        })
    }

    pub fn register(
        &mut self,
        id: BackendId,
        availability: BackendAvailability,
        factory: impl SandboxBackendFactory,
    ) -> Result<(), BackendRegistryError> {
        match self.entries.entry(id) {
            Entry::Occupied(entry) => Err(BackendRegistryError::Duplicate(entry.key().0.clone())),
            Entry::Vacant(entry) => {
                entry.insert((availability, Box::new(factory)));
                Ok(())
            }
        }
    }

    pub fn descriptor(
        &self,
        id: &BackendId,
    ) -> Result<BackendDescriptor<'_>, BackendRegistryError> {
        let Some((registered_id, (availability, factory))) = self.entries.get_key_value(id) else {
            return Err(BackendRegistryError::Unknown(id.0.clone()));
        };
        Ok(BackendDescriptor {
            id: registered_id,
            availability: *availability,
            capability_limit: factory.capability_limit(),
        })
    }

    pub fn build_for(
        &self,
        id: &BackendId,
        build_spec: FreshSandboxBuildSpec,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        Self::validate_options(id, build_spec.backend_options.as_ref())?;
        Self::validate_options(id, launch_config.backend_options.as_ref())?;
        let runtime = self.ready_factory(id)?.build(build_spec, launch_config)?;
        self.validate_runtime(id, runtime)
    }

    fn validate_options(id: &BackendId, options: Option<&super::BackendOptions>) -> Result<()> {
        if let Some(options) = options {
            anyhow::ensure!(
                options.backend == id.as_str(),
                "options backend does not match {}",
                id.as_str()
            );
        }
        Ok(())
    }

    fn validate_runtime(
        &self,
        id: &BackendId,
        mut runtime: Box<dyn SandboxBackend>,
    ) -> Result<Box<dyn SandboxBackend>> {
        let descriptor = self.descriptor(id)?;
        for &capability in BackendCapability::ALL {
            anyhow::ensure!(
                !runtime.supports(capability)
                    || descriptor.ready_capabilities().contains(&capability),
                "backend {} returned an instance with undeclared capability {capability:?}",
                id.as_str()
            );
        }
        Ok(runtime)
    }

    pub fn ready_factory(
        &self,
        id: &BackendId,
    ) -> Result<&dyn SandboxBackendFactory, BackendRegistryError> {
        let Some((availability, factory)) = self.entries.get(id) else {
            return Err(BackendRegistryError::Unknown(id.0.clone()));
        };
        match availability {
            BackendAvailability::Ready => Ok(factory.as_ref()),
            BackendAvailability::Disabled => Err(BackendRegistryError::Disabled(id.0.clone())),
            BackendAvailability::Unready => Err(BackendRegistryError::Unready(id.0.clone())),
        }
    }
}

#[async_trait::async_trait]
impl SandboxBackendFactory for BackendRegistry {
    async fn check_backend(&self, id: &BackendId) -> Result<()> {
        self.ready_factory(id)?
            .check_ready()
            .await
            .map_err(|_| BackendRegistryError::Unready(id.as_str().to_owned()).into())
    }

    async fn ready_backends(&self) -> Vec<(String, &'static [BackendCapability])> {
        let probes = self.entries.iter().filter_map(|(id, (status, provider))| {
            (*status == BackendAvailability::Ready).then_some(async move {
                provider.check_ready().await.ok()?;
                Some((id.as_str().to_owned(), provider.capability_limit()))
            })
        });
        let mut ready: Vec<_> = futures::future::join_all(probes)
            .await
            .into_iter()
            .flatten()
            .collect();
        ready.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        ready
    }

    async fn reconnect_resident(
        &self,
        id: SandboxId,
        identity: &super::ResidentIdentity,
        token: Option<EnvdAccessToken>,
    ) -> Result<Option<Box<dyn SandboxBackend>>> {
        let backend = BackendId::new(&identity.backend)?;
        let Some(mut runtime) = self
            .ready_factory(&backend)?
            .reconnect_resident(id, identity, token)
            .await?
        else {
            return Ok(None);
        };
        anyhow::ensure!(
            runtime
                .resident_ops()
                .is_some_and(|ops| ops.resident_identity() == *identity),
            "provider returned a different resident instance"
        );
        Ok(Some(self.validate_runtime(&backend, runtime)?))
    }

    async fn reconcile_residents(&self, retained: &[super::ResidentIdentity]) -> Result<()> {
        for (availability, provider) in self.entries.values() {
            if *availability == BackendAvailability::Ready {
                provider.reconcile_residents(retained).await?;
            }
        }
        Ok(())
    }

    fn decode_checkpoint(
        &self,
        backend: &str,
        version: u32,
        root: PathBuf,
        payload: Value,
    ) -> Result<std::sync::Arc<dyn PausedSandboxState>> {
        self.ready_factory(&BackendId::new(backend)?)?
            .decode_checkpoint(backend, version, root, payload)
    }

    async fn prepare_image(
        &self,
        resolver: &crate::image::ImageResolver,
        image: &str,
        options: Option<&crate::sandbox::BackendOptions>,
    ) -> crate::image::ImageResult<crate::sandbox::PreparedSandboxImage> {
        let id = match options {
            Some(options) => BackendId::new(&options.backend).map_err(anyhow::Error::from)?,
            None => BackendId::default(),
        };
        self.ready_factory(&id)
            .map_err(anyhow::Error::from)?
            .prepare_image(resolver, image, options)
            .await
    }

    fn build(
        &self,
        build_spec: FreshSandboxBuildSpec,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        let id = match &build_spec.backend_options {
            Some(options) => BackendId::new(&options.backend)?,
            None => BackendId::default(),
        };
        self.build_for(&id, build_spec, launch_config)
    }

    fn build_from_snapshot(
        &self,
        snapshot: &RunnableSnapshot,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        let id = BackendId::new(&snapshot.manifest().backend)?;
        Self::validate_options(&id, launch_config.backend_options.as_ref())?;
        let runtime = self
            .ready_factory(&id)?
            .build_from_snapshot(snapshot, launch_config)?;
        self.validate_runtime(&id, runtime)
    }

    fn decode_paused_state(
        &self,
        artifact_root: PathBuf,
        state: Value,
    ) -> Result<std::sync::Arc<dyn PausedSandboxState>> {
        // Legacy paused records carry only Firecracker payloads.
        self.ready_factory(&BackendId::default())?
            .decode_paused_state(artifact_root, state)
    }

    fn build_from_paused_state(
        &self,
        sandbox_id: SandboxId,
        state: &dyn PausedSandboxState,
        envd_access_token: Option<EnvdAccessToken>,
    ) -> Result<Box<dyn SandboxBackend>> {
        let id = BackendId::new(state.backend())?;
        let runtime = self.ready_factory(&id)?.build_from_paused_state(
            sandbox_id,
            state,
            envd_access_token,
        )?;
        self.validate_runtime(&id, runtime)
    }
}

impl From<super::FirecrackerSandboxFactory> for BackendRegistry {
    fn from(factory: super::FirecrackerSandboxFactory) -> Self {
        let mut registry = Self::default();
        registry
            .register(BackendId::default(), BackendAvailability::Ready, factory)
            .expect("the default registry is empty");
        registry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::mock::MockBackendFactory;

    #[test]
    fn backend_ids_validate_stable_names() {
        assert_eq!(BackendId::default().as_str(), "firecracker");
        assert!(BackendId::new("mock-v2").is_ok());
        for invalid in ["", "Docker", "1docker", "docker/other", " docker"] {
            assert!(matches!(
                BackendId::new(invalid),
                Err(BackendRegistryError::InvalidId(_))
            ));
        }
    }

    #[test]
    fn registered_factory_builds_instances_with_its_effective_capabilities() {
        use crate::sandbox::mock::MockBehavior;
        use std::sync::Arc;

        let mut registry = BackendRegistry::from(super::super::FirecrackerSandboxFactory::new());
        let id = BackendId::new("mock").unwrap();
        let behavior = Arc::new(MockBehavior::without_capabilities(vec![
            BackendCapability::Fork,
        ]));
        registry
            .register(
                id.clone(),
                BackendAvailability::Ready,
                MockBackendFactory::with_behavior(behavior),
            )
            .unwrap();
        assert_eq!(
            registry
                .descriptor(&BackendId::default())
                .unwrap()
                .ready_capabilities(),
            &[
                BackendCapability::Pause,
                BackendCapability::Snapshot,
                BackendCapability::Fork,
                BackendCapability::Volumes,
            ]
        );
        assert!(registry
            .descriptor(&id)
            .unwrap()
            .ready_capabilities()
            .contains(&BackendCapability::Fork));
        let mut runtime = registry
            .build_for(
                &id,
                FreshSandboxBuildSpec {
                    backend_options: None,
                    context: Default::default(),
                    resources: Default::default(),
                },
                SandboxLaunchConfig::default(),
            )
            .unwrap();
        assert!(runtime.supports(BackendCapability::Pause));
        assert!(!runtime.supports(BackendCapability::Fork));
    }

    #[test]
    fn mock_only_registry_skips_firecracker_host_dependencies() {
        let mut registry = BackendRegistry::default();
        registry
            .register(
                BackendId::new("mock").unwrap(),
                BackendAvailability::Ready,
                MockBackendFactory::new(),
            )
            .unwrap();
        assert!(!registry.requires_firecracker_host());
        registry
            .register(
                BackendId::default(),
                BackendAvailability::Disabled,
                super::super::FirecrackerSandboxFactory::new(),
            )
            .unwrap();
        assert!(!registry.requires_firecracker_host());
        assert!(
            BackendRegistry::from(super::super::FirecrackerSandboxFactory::new())
                .requires_firecracker_host()
        );
    }

    #[test]
    fn registry_distinguishes_unknown_disabled_unready_and_ready() {
        let mut registry = BackendRegistry::default();
        let id = BackendId::new("mock").unwrap();
        assert!(matches!(
            registry.ready_factory(&id),
            Err(BackendRegistryError::Unknown(_))
        ));
        registry
            .register(
                id.clone(),
                BackendAvailability::Disabled,
                MockBackendFactory::new(),
            )
            .unwrap();
        assert!(matches!(
            registry.ready_factory(&id),
            Err(BackendRegistryError::Disabled(_))
        ));
        assert!(matches!(
            registry.register(
                id.clone(),
                BackendAvailability::Ready,
                MockBackendFactory::new()
            ),
            Err(BackendRegistryError::Duplicate(_))
        ));
        assert!(matches!(
            registry.ready_factory(&id),
            Err(BackendRegistryError::Disabled(_))
        ));
        let unready = BackendId::new("mock-unready").unwrap();
        registry
            .register(
                unready.clone(),
                BackendAvailability::Unready,
                MockBackendFactory::new(),
            )
            .unwrap();
        assert!(matches!(
            registry.ready_factory(&unready),
            Err(BackendRegistryError::Unready(_))
        ));
        let ready = BackendId::new("mock-ready").unwrap();
        registry
            .register(
                ready.clone(),
                BackendAvailability::Ready,
                MockBackendFactory::new(),
            )
            .unwrap();
        assert!(registry.ready_factory(&ready).is_ok());
    }
}
