mod engine;

use std::{net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use self::engine::Engine;
use super::{
    BackendOptions, EnvdAccessToken, FreshSandboxBuildSpec, PausedSandboxState,
    PreparedSandboxImage, ResidentCapability, ResidentIdentity, ResidentStatus, SandboxBackend,
    SandboxBackendFactory, SandboxInteraction, SandboxLaunchConfig, SandboxMetric,
    SandboxRuntimeInfo,
};
use crate::{
    cfg::DockerSandboxConfig,
    image::{ImageError, ImageResolver, ImageResult},
    snapshot::{CommandContext, RunnableSnapshot},
    types::{RuntimeArtifactSet, SandboxId, SandboxResources},
};

pub const DOCKER_BACKEND: &str = "docker";
const OWNER: &str = "io.agentenv.owner";
const INSTANCE: &str = "io.agentenv.instance";
const SANDBOX: &str = "io.agentenv.sandbox";
const DISABLE_IPV6: &str = "net.ipv6.conf.all.disable_ipv6";
const DISABLE_DEFAULT_IPV6: &str = "net.ipv6.conf.default.disable_ipv6";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DockerImage {
    id: String,
}

pub struct DockerSandboxFactory {
    engine: Engine,
    config: Arc<DockerSandboxConfig>,
    owner: Arc<str>,
    engine_id: Arc<str>,
    network_id: Arc<str>,
    port: u16,
    admission: Arc<tokio::sync::Mutex<()>>,
}

fn required_string<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|value| !value.is_empty())
        .with_context(|| format!("missing Docker {key}"))
}

fn image_id(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

impl DockerSandboxFactory {
    pub async fn connect(config: &DockerSandboxConfig, owner: String, port: u16) -> Result<Self> {
        ensure!(
            !owner.is_empty(),
            "Docker sandbox owner must be stable and nonempty"
        );
        ensure!(
            port == 49983,
            "Docker envd images require control plane port 49983"
        );
        let engine = Engine::new(&config.socket)?;
        let info = engine.info().await?;
        ensure!(
            info["OSType"] == "linux" && info["CgroupVersion"] == "2",
            "Docker sandboxes require Linux and cgroup v2"
        );
        ensure!(
            info["MemoryLimit"] == true && info["CpuCfsQuota"] == true && info["PidsLimit"] == true,
            "Docker Engine must enforce memory, CPU and PID limits"
        );
        ensure!(
            config.max_sandboxes > 0,
            "Docker sandbox limit must be positive"
        );
        let security = info["SecurityOptions"]
            .as_array()
            .context("Docker security options unavailable")?;
        ensure!(
            security
                .iter()
                .any(|item| item.as_str().is_some_and(|v| v.starts_with("name=seccomp")))
                && !security.iter().any(|item| item
                    .as_str()
                    .is_some_and(|v| v.starts_with("name=rootless"))),
            "Docker sandbox requires a rootful Engine with seccomp"
        );
        let network = engine
            .inspect("networks", &config.network)
            .await?
            .context("Docker sandbox network is missing")?;
        validate_network(&network)?;
        Ok(Self {
            engine,
            config: Arc::new(config.clone()),
            owner: owner.into(),
            engine_id: required_string(&info, "ID")?.into(),
            network_id: required_string(&network, "Id")?.into(),
            port,
            admission: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    fn runtime(&self, id: SandboxId, identity: ResidentIdentity) -> DockerSandbox {
        DockerSandbox {
            engine: self.engine.clone(),
            owner: self.owner.clone(),
            network_id: self.network_id.clone(),
            engine_id: self.engine_id.clone(),
            port: self.port,
            id,
            identity,
            prepared: None,
            initialized: tokio::sync::OnceCell::new(),
            container: None,
            ip: None,
            envd: None,
            token: None,
            resources: SandboxResources::default(),
            max_sandboxes: self.config.max_sandboxes,
            admission: self.admission.clone(),
        }
    }
}

fn validate_network(network: &Value) -> Result<()> {
    ensure!(
        network["Driver"] == "bridge" && network["Scope"] == "local"
        && network["Internal"] == true && network["EnableIPv6"] == false
        && network["Options"]["com.docker.network.bridge.gateway_mode_ipv4"] == "isolated"
        && network["Options"]["com.docker.network.bridge.enable_icc"] == "false",
        "Docker network must be an internal IPv4-only isolated bridge with inter-container communication disabled"
    );
    Ok(())
}

#[async_trait]
impl SandboxBackendFactory for DockerSandboxFactory {
    fn capability_limit(&self) -> &'static [super::BackendCapability] {
        &[super::BackendCapability::Freeze]
    }

    async fn check_ready(&self) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(2), async {
            let info = self.engine.info().await?;
            ensure!(
                info["ID"] == self.engine_id.as_ref(),
                "Docker Engine identity changed"
            );
            let network = self
                .engine
                .inspect("networks", &self.network_id)
                .await?
                .context("Docker sandbox network is missing")?;
            validate_network(&network)
        })
        .await
        .context("Docker readiness probe timed out")?
    }

    async fn prepare_image(
        &self,
        _resolver: &ImageResolver,
        reference: &str,
        options: Option<&BackendOptions>,
    ) -> ImageResult<PreparedSandboxImage> {
        if !self
            .config
            .allowed_images
            .iter()
            .any(|allowed| allowed == reference)
            || !reference
                .rsplit_once('@')
                .is_some_and(|(name, digest)| !name.is_empty() && image_id(digest))
        {
            return Err(ImageError::InvalidReference {
                reason: "Docker sandbox requires an allowlisted digest reference".into(),
            });
        }
        if !options.is_some_and(|options| {
            options.backend == DOCKER_BACKEND
                && options.version == 1
                && options.settings == json!({})
        }) {
            return Err(ImageError::InvalidReference {
                reason: "unsupported Docker image options".into(),
            });
        }
        let socket = format!("unix://{}", self.config.socket.display());
        // Docker CLI is used only for pull so the runtime user's credential
        // helpers and DOCKER_CONFIG are handled by Docker itself.
        if self.engine.inspect("images", reference).await?.is_none() {
            let status = tokio::process::Command::new("docker")
                .args(["--host", &socket, "image", "pull", "--", reference])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .status()
                .await
                .context("run Docker image pull")?;
            ensure_image(status.success(), "Docker image pull failed")?;
        }
        let image = self
            .engine
            .inspect("images", reference)
            .await?
            .context("pulled Docker image is missing")?;
        ensure_image(
            image["Os"] == "linux",
            "Docker sandbox image must target Linux",
        )?;
        let config = &image["Config"];
        if !config["Volumes"].is_null()
            && config["Volumes"].as_object().is_none_or(|v| !v.is_empty())
        {
            return Err(ImageError::UnsupportedImage {
                reason: "Docker sandbox images may not declare VOLUME".into(),
            });
        }
        let pinned = required_string(&image, "Id")?;
        ensure_image(
            image_id(pinned),
            "Docker Engine returned an invalid image ID",
        )?;
        let env: Vec<String> = serde_json::from_value(config["Env"].clone()).unwrap_or_default();
        let mut context = CommandContext::new(
            crate::image::env_vars_from_entries(&env),
            config["WorkingDir"]
                .as_str()
                .filter(|dir| !dir.is_empty())
                .unwrap_or("/"),
        );
        context.user = Some("nobody".into());
        Ok(PreparedSandboxImage {
            image_ref: pinned.into(),
            context,
            raw_config: None,
            backend_options: Some(BackendOptions {
                backend: DOCKER_BACKEND.into(),
                version: 1,
                settings: serde_json::to_value(DockerImage { id: pinned.into() })
                    .map_err(anyhow::Error::from)?,
            }),
        })
    }

    fn build(
        &self,
        spec: FreshSandboxBuildSpec,
        launch: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        let options = spec
            .backend_options
            .context("missing prepared Docker image")?;
        ensure!(
            options.backend == DOCKER_BACKEND && options.version == 1,
            "unsupported Docker image options"
        );
        let image: DockerImage = serde_json::from_value(options.settings)?;
        ensure!(
            image_id(&image.id),
            "Docker sandbox requires a pinned image ID"
        );
        ensure!(
            launch.backend_options.is_none(),
            "Docker does not accept VM launch options"
        );
        ensure!(
            launch
                .custom_extension_params
                .as_ref()
                .is_none_or(|params| params.is_empty()),
            "Docker does not support custom extensions"
        );
        ensure!(
            launch
                .network
                .as_ref()
                .is_some_and(
                    |policy| policy.base_policy == super::BaseSandboxNetworkPolicy::Deny
                        && !policy.has_explicit_egress_rules()
                ),
            "Docker requires deny-all egress with no custom network rules"
        );
        ensure!(
            spec.resources.disk_size_mib == 0,
            "Docker sandbox disk quotas are unsupported"
        );
        ensure!(
            spec.resources.cpu_count > 0 && spec.resources.memory_mib >= 128,
            "invalid Docker resource limits"
        );
        let mut runtime = self.runtime(
            launch.sandbox_id,
            ResidentIdentity {
                backend: DOCKER_BACKEND.into(),
                instance: Uuid::now_v7(),
                fingerprint: None,
            },
        );
        runtime.resources = spec.resources;
        runtime.token = launch.envd_access_token;
        let mut env = spec.context.env_vars;
        env.extend(launch.env_vars.unwrap_or_default());
        runtime.prepared = Some(PreparedContainer {
            image: image.id,
            env,
            workdir: spec.context.workdir,
        });
        Ok(Box::new(runtime))
    }

    async fn reconnect_resident(
        &self,
        id: SandboxId,
        identity: &ResidentIdentity,
        token: Option<EnvdAccessToken>,
    ) -> Result<Option<Box<dyn SandboxBackend>>> {
        let mut runtime = self.runtime(id, identity.clone());
        runtime.token = token;
        let Some(inspect) = runtime.inspect().await? else {
            return Ok(None);
        };
        if runtime.status(&inspect)? == ResidentStatus::Missing {
            if inspect["State"]["Running"] != true {
                runtime.remove_owned(&inspect).await?;
            }
            return Ok(None);
        }
        runtime.container = Some(required_string(&inspect, "Id")?.into());
        let host = &inspect["HostConfig"];
        runtime.resources.cpu_count = u32::try_from(
            host["NanoCpus"]
                .as_u64()
                .context("missing Docker CPU limit")?
                / 1_000_000_000,
        )?;
        runtime.resources.memory_mib = u32::try_from(
            host["Memory"]
                .as_u64()
                .context("missing Docker memory limit")?
                >> 20,
        )?;
        if runtime.status(&inspect)? == ResidentStatus::Running {
            runtime.attach_envd(&inspect)?;
        }
        Ok(Some(Box::new(runtime)))
    }

    async fn reconcile_residents(&self, retained: &[ResidentIdentity]) -> Result<()> {
        let filters = json!({"label": [format!("{OWNER}={}", self.owner)]}).to_string();
        let containers: Vec<Value> = self
            .engine
            .request(
                Method::GET,
                "/containers/json",
                &[("all", "true"), ("filters", &filters)],
                None,
            )
            .await?
            .error_for_status()?
            .json()
            .await?;
        for container in containers {
            let labels = &container["Labels"];
            if labels[OWNER] != self.owner.as_ref() {
                continue;
            }
            let (Some(instance), Some(id)) = (
                labels[INSTANCE]
                    .as_str()
                    .and_then(|raw| Uuid::parse_str(raw).ok()),
                labels[SANDBOX]
                    .as_str()
                    .and_then(|raw| SandboxId::parse_str(raw).ok()),
            ) else {
                continue;
            };
            if retained
                .iter()
                .any(|identity| identity.backend == DOCKER_BACKEND && identity.instance == instance)
            {
                continue;
            }
            let mut runtime = self.runtime(
                id,
                ResidentIdentity {
                    backend: DOCKER_BACKEND.into(),
                    instance,
                    fingerprint: None,
                },
            );
            runtime.stop().await?;
        }
        Ok(())
    }

    fn build_from_snapshot(
        &self,
        _: &RunnableSnapshot,
        _: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        bail!("Docker does not support VM snapshots")
    }
    fn decode_paused_state(&self, _: PathBuf, _: Value) -> Result<Arc<dyn PausedSandboxState>> {
        bail!("Docker does not support checkpoint pause")
    }
    fn build_from_paused_state(
        &self,
        _: SandboxId,
        _: &dyn PausedSandboxState,
        _: Option<EnvdAccessToken>,
    ) -> Result<Box<dyn SandboxBackend>> {
        bail!("Docker does not support checkpoint resume")
    }
}

fn ensure_image(ok: bool, reason: &str) -> ImageResult<()> {
    if !ok {
        return Err(ImageError::UnsupportedImage {
            reason: reason.into(),
        });
    }
    Ok(())
}

struct PreparedContainer {
    image: String,
    env: std::collections::HashMap<String, String>,
    workdir: String,
}

struct DockerSandbox {
    engine: Engine,
    owner: Arc<str>,
    network_id: Arc<str>,
    engine_id: Arc<str>,
    port: u16,
    id: SandboxId,
    identity: ResidentIdentity,
    prepared: Option<PreparedContainer>,
    initialized: tokio::sync::OnceCell<()>,
    container: Option<String>,
    ip: Option<Ipv4Addr>,
    envd: Option<Arc<DockerInteraction>>,
    token: Option<EnvdAccessToken>,
    resources: SandboxResources,
    max_sandboxes: u32,
    admission: Arc<tokio::sync::Mutex<()>>,
}

impl DockerSandbox {
    fn name(&self) -> String {
        format!("agentenv-{}", self.identity.instance)
    }

    async fn inspect(&self) -> Result<Option<Value>> {
        let Some(value) = self.engine.inspect("containers", &self.name()).await? else {
            return Ok(None);
        };
        let labels = &value["Config"]["Labels"];
        ensure!(
            labels[OWNER] == self.owner.as_ref()
                && labels[INSTANCE] == self.identity.instance.to_string()
                && labels[SANDBOX] == self.id.to_string(),
            "Docker container ownership mismatch"
        );
        Ok(Some(value))
    }

    async fn remove_owned(&self, inspect: &Value) -> Result<()> {
        let id = required_string(inspect, "Id")?;
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid Docker container ID"
        );
        let response = self
            .engine
            .request(
                Method::DELETE,
                &format!("/containers/{id}"),
                &[("force", "true"), ("v", "true")],
                None,
            )
            .await?;
        if response.status() != StatusCode::NOT_FOUND {
            response.error_for_status()?;
        }
        Ok(())
    }

    fn fingerprint(&self, inspect: &Value) -> Result<String> {
        Ok(format!(
            "{}:{}:{}",
            self.engine_id,
            required_string(inspect, "Id")?,
            required_string(&inspect["State"], "StartedAt")?
        ))
    }

    fn status(&self, inspect: &Value) -> Result<ResidentStatus> {
        if self.identity.fingerprint.as_ref().is_some_and(|saved| {
            self.fingerprint(inspect)
                .as_ref()
                .map_or(true, |actual| actual != saved)
        }) {
            return Ok(ResidentStatus::Missing);
        }
        if inspect["State"]["Paused"] == true {
            Ok(ResidentStatus::Frozen)
        } else if inspect["State"]["Running"] == true {
            Ok(ResidentStatus::Running)
        } else {
            Ok(ResidentStatus::Missing)
        }
    }

    fn invalidate(&mut self) {
        if let Some(adapter) = self.envd.take() {
            adapter.envd.invalidate();
        }
        self.ip = None;
    }

    fn attach_envd(&mut self, inspect: &Value) -> Result<()> {
        let networks = inspect["NetworkSettings"]["Networks"]
            .as_object()
            .context("missing Docker networks")?;
        ensure!(networks.len() == 1, "unexpected Docker networks");
        let network = networks.values().next().context("missing Docker network")?;
        ensure!(
            network["NetworkID"] == self.network_id.as_ref(),
            "Docker network identity changed"
        );
        let ip: Ipv4Addr = required_string(network, "IPAddress")?.parse()?;
        ensure!(
            !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast(),
            "invalid Docker sandbox address"
        );
        let id = required_string(inspect, "Id")?.to_owned();
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid Docker container ID"
        );
        self.ip = Some(ip);
        self.envd = Some(Arc::new(DockerInteraction {
            envd: super::envd::EnvdInstance::new(
                format!("http://{ip}:{}", self.port),
                self.token.clone(),
            ),
            engine: self.engine.clone(),
            id,
            resources: self.resources,
        }));
        Ok(())
    }
}

#[async_trait]
impl SandboxBackend for DockerSandbox {
    fn interaction(&self) -> Option<Arc<dyn SandboxInteraction>> {
        self.envd
            .clone()
            .map(|adapter| adapter as Arc<dyn SandboxInteraction>)
    }
    async fn start(&mut self) -> Result<()> {
        self.start_nowait().await?;
        self.wait_for_ready().await
    }
    async fn start_nowait(&mut self) -> Result<()> {
        let prepared = self
            .prepared
            .as_ref()
            .context("Docker runtime cannot be restarted from a resident handle")?;
        let network = self
            .engine
            .inspect("networks", &self.network_id)
            .await?
            .context("Docker sandbox network disappeared")?;
        validate_network(&network)?;
        let admission = self.admission.lock().await;
        if self.inspect().await?.is_none() {
            let filters = json!({"label": [format!("{OWNER}={}", self.owner)]}).to_string();
            let owned: Vec<Value> = self
                .engine
                .request(
                    Method::GET,
                    "/containers/json",
                    &[("all", "true"), ("filters", &filters)],
                    None,
                )
                .await?
                .error_for_status()?
                .json()
                .await?;
            ensure!(
                owned.len() < self.max_sandboxes as usize,
                "Docker sandbox admission limit reached"
            );
            let body = json!({
                "Image": prepared.image, "Entrypoint": ["/agentenv/envd"], "Cmd": ["-isnotfc"],
                "User": "0:0", "WorkingDir": prepared.workdir, "Healthcheck": {"Test": ["NONE"]},
                "Labels": { (OWNER): self.owner.as_ref(), (INSTANCE): self.identity.instance.to_string(), (SANDBOX): self.id.to_string() },
                "HostConfig": {
                    "NetworkMode": self.network_id.as_ref(), "Privileged": false,
                    "CapDrop": ["ALL"], "CapAdd": ["CHOWN", "SETUID", "SETGID"], "SecurityOpt": ["no-new-privileges"],
                    "NanoCpus": u64::from(self.resources.cpu_count) * 1_000_000_000,
                    "Memory": u64::from(self.resources.memory_mib) << 20,
                    "MemorySwap": u64::from(self.resources.memory_mib) << 20,
                    "PidsLimit": 256, "Init": true,
                    "RestartPolicy": {"Name":"no"},
                    "LogConfig": {"Type": "json-file", "Config": {"max-size":"8m", "max-file":"2"}},
                    "Sysctls": { (DISABLE_IPV6): "1", (DISABLE_DEFAULT_IPV6): "1" },
                    "Dns": ["127.0.0.1"]
                }
            });
            let created = self
                .engine
                .request(
                    Method::POST,
                    "/containers/create",
                    &[("name", &self.name())],
                    Some(&body),
                )
                .await;
            match created {
                Ok(response) if response.status().is_success() => {}
                result => {
                    if self.inspect().await?.is_none() {
                        result?.error_for_status()?;
                        bail!("Docker create did not return an owned container");
                    }
                }
            }
        }
        drop(admission);
        let inspect = self
            .inspect()
            .await?
            .context("Docker container disappeared")?;
        let id = required_string(&inspect, "Id")?.to_owned();
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid Docker container ID"
        );
        self.container = Some(id.clone());
        if inspect["State"]["Running"] != true {
            if let Err(error) = self.engine.action(&id, "start").await {
                if !self
                    .inspect()
                    .await?
                    .is_some_and(|value| value["State"]["Running"] == true)
                {
                    return Err(error);
                }
            }
        }
        let inspect = self
            .inspect()
            .await?
            .context("Docker container disappeared after start")?;
        ensure!(
            self.status(&inspect)? == ResidentStatus::Running,
            "Docker container is not running"
        );
        self.identity.fingerprint = Some(self.fingerprint(&inspect)?);
        self.attach_envd(&inspect)
    }
    async fn wait_for_ready(&self) -> Result<()> {
        let envd = &self
            .envd
            .as_ref()
            .context("missing Docker envd adapter")?
            .envd;
        envd.wait_for_ready(Duration::from_secs(30), Duration::from_millis(100))
            .await?;
        if let Some(prepared) = &self.prepared {
            self.initialized
                .get_or_try_init(|| async {
                    tokio::time::timeout(
                        Duration::from_secs(30),
                        envd.init(
                            Some(prepared.env.clone()),
                            Some(prepared.workdir.clone()),
                            Some("nobody".into()),
                        ),
                    )
                    .await
                    .context("initialize Docker envd timed out")?
                })
                .await?;
        }
        Ok(())
    }
    async fn stop(&mut self) -> Result<()> {
        self.invalidate();
        let Some(inspect) = self.inspect().await? else {
            return Ok(());
        };
        if let Some(saved) = self.identity.fingerprint.as_ref() {
            ensure!(
                self.fingerprint(&inspect)? == *saved,
                "Docker process identity changed"
            );
        }
        match self.remove_owned(&inspect).await {
            Ok(()) => Ok(()),
            Err(_) if matches!(self.inspect().await, Ok(None)) => Ok(()),
            Err(error) => Err(error),
        }
    }
    fn service_proxy_ip(&self) -> Result<Option<Ipv4Addr>> {
        self.ip
            .map(Some)
            .context("sandbox missing host interaction IP after start")
    }
    fn runtime_info(&self) -> SandboxRuntimeInfo {
        SandboxRuntimeInfo::default()
    }
    fn startup_artifacts(&self) -> RuntimeArtifactSet {
        RuntimeArtifactSet::empty()
    }
    async fn update_network_policy(
        &mut self,
        _: Option<super::SandboxNetworkPolicy>,
    ) -> Result<()> {
        bail!("Docker sandbox network policy is fixed at creation")
    }
    fn update_custom_extension_params(&mut self, _: Option<super::CustomExtensionParams>) {}
    fn resident_ops(&mut self) -> Option<&mut dyn ResidentCapability> {
        Some(self)
    }
}

#[async_trait]
impl ResidentCapability for DockerSandbox {
    fn resident_identity(&self) -> ResidentIdentity {
        self.identity.clone()
    }
    async fn set_frozen(&mut self, frozen: bool) -> Result<()> {
        self.invalidate();
        let inspect = self
            .inspect()
            .await?
            .context("Docker container disappeared")?;
        let status = self.status(&inspect)?;
        ensure!(
            status != ResidentStatus::Missing,
            "original Docker process is absent"
        );
        if (status == ResidentStatus::Frozen) != frozen {
            let id = self
                .container
                .as_deref()
                .context("missing Docker container ID")?;
            self.engine
                .action(id, if frozen { "pause" } else { "unpause" })
                .await?;
        }
        Ok(())
    }
    async fn resident_status(&mut self) -> Result<ResidentStatus> {
        let Some(inspect) = self.inspect().await? else {
            return Ok(ResidentStatus::Missing);
        };
        let status = self.status(&inspect)?;
        if status == ResidentStatus::Missing && inspect["State"]["Running"] != true {
            self.remove_owned(&inspect).await?;
        }
        if status == ResidentStatus::Running && self.envd.is_none() {
            self.attach_envd(&inspect)?;
        }
        Ok(status)
    }
}

struct DockerInteraction {
    envd: super::envd::EnvdInstance,
    engine: Engine,
    id: String,
    resources: SandboxResources,
}

#[async_trait]
impl SandboxInteraction for DockerInteraction {
    async fn run_command(
        &self,
        command: &str,
        args: &[&str],
        options: &super::ProcessOpts,
    ) -> Result<super::ProcessOutput> {
        self.envd.run_command(command, args, options).await
    }
    async fn metrics(&self) -> Result<SandboxMetric> {
        self.envd.ensure_live()?;
        let stats: Value = self
            .engine
            .request(
                Method::GET,
                &format!("/containers/{}/stats", self.id),
                &[("stream", "false")],
                None,
            )
            .await?
            .error_for_status()?
            .json()
            .await?;
        let cpu = |key: &str, counter: &str| {
            stats[key]
                .pointer(counter)
                .and_then(Value::as_u64)
                .unwrap_or_default()
        };
        let usage = cpu("cpu_stats", "/cpu_usage/total_usage")
            .saturating_sub(cpu("precpu_stats", "/cpu_usage/total_usage"));
        let elapsed = cpu("cpu_stats", "/system_cpu_usage")
            .saturating_sub(cpu("precpu_stats", "/system_cpu_usage"));
        let online = stats["cpu_stats"]["online_cpus"].as_u64().unwrap_or(1);
        let memory = &stats["memory_stats"];
        Ok(SandboxMetric {
            timestamp: chrono::Utc::now(),
            cpu_count: i32::try_from(self.resources.cpu_count)?,
            cpu_used_pct: if elapsed > 0 {
                (usage as f64 / elapsed as f64 * online as f64 * 100.0) as f32
            } else {
                0.0
            },
            mem_used: i64::try_from(
                memory["usage"]
                    .as_u64()
                    .context("Docker memory statistics unavailable")?,
            )?,
            mem_total: i64::from(self.resources.memory_mib) << 20,
            mem_cache: i64::try_from(memory["stats"]["file"].as_u64().unwrap_or_default())?,
            disk_used: 0,
            disk_total: 0,
        })
    }
    async fn logs(
        &self,
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
        limit: usize,
        backward: bool,
        level: Option<crate::logging::LogLevel>,
        search: Option<String>,
    ) -> Result<Vec<super::SandboxLogEntry>> {
        use super::logs::{LogDecoder, LogPage, MAX_LOG_BYTES};
        use crate::logging::LogLevel;

        self.envd.ensure_live()?;
        let mut response = self
            .engine
            .request(
                Method::GET,
                &format!("/containers/{}/logs", self.id),
                &[
                    ("stdout", "true"),
                    ("stderr", "true"),
                    ("timestamps", "true"),
                ],
                None,
            )
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= MAX_LOG_BYTES,
                "Docker log response exceeds size limit"
            );
            bytes.extend_from_slice(&chunk);
        }
        let mut page = LogPage::new(start, end, limit, backward, level, search);
        let mut remaining = bytes.as_slice();
        while !remaining.is_empty() {
            // Docker's non-TTY log stream prefixes each record with stream ID
            // and its four-byte, big-endian payload size.
            ensure!(remaining.len() >= 8, "truncated Docker log header");
            let stream = remaining[0];
            let size = u32::from_be_bytes(remaining[4..8].try_into()?) as usize;
            remaining = &remaining[8..];
            ensure!(remaining.len() >= size, "truncated Docker log payload");
            let (payload, rest) = remaining.split_at(size);
            remaining = rest;
            for line in payload
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
            {
                let line = String::from_utf8_lossy(line);
                let (stamp, message) = line
                    .split_once(' ')
                    .context("missing Docker log timestamp")?;
                let timestamp =
                    chrono::DateTime::parse_from_rfc3339(stamp)?.with_timezone(&chrono::Utc);
                let level = if stream == 2 {
                    LogLevel::Warn
                } else {
                    LogLevel::Info
                };
                let mut decoder = LogDecoder::with_fallback(timestamp, level, Default::default());
                for entry in decoder.feed(format!("{message}\n").as_bytes())? {
                    page.push(entry);
                }
            }
        }
        Ok(page.finish())
    }
}

#[cfg(test)]
mod tests;
