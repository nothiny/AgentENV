use axum::{body::Body, extract::State, http::Request, response::IntoResponse, Router};
use std::sync::Mutex;

use super::*;

const CONTAINER_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const IMAGE: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn isolated_network() -> Value {
    json!({
        "Id": "test-network", "Driver": "bridge", "Scope": "local",
        "Internal": true, "EnableIPv6": false,
        "Options": {
            "com.docker.network.bridge.gateway_mode_ipv4": "isolated",
            "com.docker.network.bridge.enable_icc": "false",
        }
    })
}

#[derive(Default)]
struct Fixture {
    container: Option<Value>,
    creates: usize,
    paused: bool,
    started: bool,
    started_at: String,
    unavailable: bool,
}

async fn mock_engine(
    State(state): State<Arc<Mutex<Fixture>>>,
    request: Request<Body>,
) -> impl IntoResponse {
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
        .await
        .unwrap();
    let mut fixture = state.lock().unwrap();
    if fixture.unavailable {
        return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({})));
    }
    let mut status = StatusCode::OK;
    let response = if path == "/v1.44/info" {
        json!({"ID":"engine", "OSType":"linux", "CgroupVersion":"2", "MemoryLimit":true,
            "CpuCfsQuota":true, "PidsLimit":true, "SecurityOptions":["name=seccomp"]})
    } else if path.starts_with("/v1.44/networks/") {
        isolated_network()
    } else if path == "/v1.44/containers/json" {
        fixture
            .container
            .iter()
            .map(|_| json!({"Id": CONTAINER_ID}))
            .collect::<Vec<_>>()
            .into()
    } else if path == "/v1.44/containers/create" && method == Method::POST {
        let config: Value = serde_json::from_slice(&body).unwrap();
        fixture.container = Some(config);
        fixture.creates += 1;
        // The daemon committed the create but the caller got an ambiguous result.
        status = StatusCode::SERVICE_UNAVAILABLE;
        json!({})
    } else if path.ends_with("/start") {
        fixture.started = true;
        fixture.started_at = "original-process".into();
        json!({})
    } else if path.ends_with("/unpause") {
        fixture.paused = false;
        json!({})
    } else if path.ends_with("/pause") {
        fixture.paused = true;
        json!({})
    } else if method == Method::DELETE && path.ends_with(CONTAINER_ID) {
        fixture.container = None;
        json!({})
    } else if let Some(config) = &fixture.container {
        json!({
            "Id": CONTAINER_ID, "Config": config, "HostConfig": config["HostConfig"],
            "State":{"Running":fixture.started,"Paused":fixture.paused,"StartedAt":fixture.started_at},
            "NetworkSettings":{"Networks":{"isolated":{"NetworkID":"test-network","IPAddress":"192.0.2.10"}}}
        })
    } else {
        status = StatusCode::NOT_FOUND;
        json!({})
    };
    (status, axum::Json(response))
}

#[tokio::test]
async fn docker_engine_reconciles_create_freeze_reconnect_and_delete() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let socket = temp.path().join("engine.sock");
    let listener = tokio::net::UnixListener::bind(&socket)?;
    let fixture = Arc::new(Mutex::new(Fixture::default()));
    let app = Router::new()
        .fallback(mock_engine)
        .with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let config = DockerSandboxConfig {
        socket,
        ..crate::cfg::AppConfig::default().docker
    };
    let factory = DockerSandboxFactory::connect(&config, "test-node".into(), 49983).await?;
    let id = SandboxId::new();
    let identity = ResidentIdentity {
        backend: DOCKER_BACKEND.into(),
        instance: Uuid::now_v7(),
        fingerprint: None,
    };
    let mut runtime = factory.runtime(id, identity);
    runtime.prepared = Some(PreparedContainer {
        image: IMAGE.into(),
        env: Default::default(),
        workdir: "/".into(),
    });

    runtime.start_nowait().await?;
    assert_eq!(fixture.lock().unwrap().creates, 1);
    let identity = runtime.resident_identity();
    assert!(identity.fingerprint.is_some());
    let create = fixture.lock().unwrap().container.clone().unwrap();
    assert_eq!(create["Image"], IMAGE);
    assert_eq!(create["Config"], Value::Null);
    assert_eq!(create["Labels"][OWNER], "test-node");
    assert_eq!(create["HostConfig"]["PidsLimit"], 256);
    assert_eq!(create["HostConfig"]["NanoCpus"], 1_000_000_000u64);
    assert_eq!(create["HostConfig"]["Memory"], 128u64 << 20);
    assert_eq!(create["HostConfig"]["CapDrop"], json!(["ALL"]));
    assert_eq!(create["HostConfig"]["LogConfig"]["Config"]["max-file"], "2");

    let old = runtime.envd.clone().unwrap();
    runtime.set_frozen(true).await?;
    assert!(old.envd.ensure_live().is_err());
    assert_eq!(runtime.resident_status().await?, ResidentStatus::Frozen);
    drop(runtime);
    let mut resumed = factory
        .reconnect_resident(id, &identity, None)
        .await?
        .unwrap();
    assert_eq!(
        resumed.resident_ops().unwrap().resident_status().await?,
        ResidentStatus::Frozen
    );
    let ops = resumed.resident_ops().unwrap();
    ops.set_frozen(false).await?;
    assert_eq!(ops.resident_status().await?, ResidentStatus::Running);
    assert_eq!(fixture.lock().unwrap().creates, 1);

    fixture.lock().unwrap().unavailable = true;
    assert!(factory
        .reconnect_resident(id, &identity, None)
        .await
        .is_err());
    fixture.lock().unwrap().unavailable = false;
    fixture.lock().unwrap().started_at = "different-process".into();
    assert!(factory
        .reconnect_resident(id, &identity, None)
        .await?
        .is_none());
    assert!(resumed.stop().await.is_err());
    fixture.lock().unwrap().started_at = "original-process".into();
    resumed.stop().await?;
    resumed.stop().await?;
    assert!(factory
        .reconnect_resident(id, &identity, None)
        .await?
        .is_none());
    server.abort();
    Ok(())
}

#[test]
fn network_policy_requires_an_isolated_ipv4_bridge() {
    let mut network = isolated_network();
    assert!(validate_network(&network).is_ok());
    network["EnableIPv6"] = true.into();
    assert!(validate_network(&network).is_err());
    network["EnableIPv6"] = false.into();
    network["Options"]["com.docker.network.bridge.enable_icc"] = "true".into();
    assert!(validate_network(&network).is_err());
}

/// Requires an explicitly selected disposable Engine and a preloaded envd image.
#[tokio::test]
#[ignore = "requires a dedicated Docker Engine with an isolated bridge and a prepared envd image"]
async fn real_docker_envd_resumes_the_same_process() -> Result<()> {
    let socket = PathBuf::from(std::env::var("AENV_TEST_DOCKER_SOCKET")?);
    ensure!(
        socket.is_absolute()
            && socket != std::path::Path::new("/var/run/docker.sock")
            && socket != std::path::Path::new("/run/docker.sock"),
        "use a dedicated test Engine"
    );
    ensure!(
        std::fs::canonicalize(&socket)? != std::path::Path::new("/run/docker.sock"),
        "use a dedicated test Engine"
    );
    let image = std::env::var("AENV_TEST_DOCKER_IMAGE")?;
    let config = DockerSandboxConfig {
        socket,
        network: std::env::var("AENV_TEST_DOCKER_NETWORK")?,
        allowed_images: vec![image.clone()],
        ..crate::cfg::AppConfig::default().docker
    };
    let factory =
        DockerSandboxFactory::connect(&config, format!("test-{}", Uuid::now_v7()), 49983).await?;
    let prepared = factory
        .prepare_image(
            &ImageResolver::new(&crate::cfg::AppConfig::default()),
            &image,
            Some(&BackendOptions {
                backend: DOCKER_BACKEND.into(),
                version: 1,
                settings: json!({}),
            }),
        )
        .await?;
    let id = SandboxId::new();
    let token =
        super::super::SandboxAccessTokenGenerator::new("docker-lifecycle-test-seed")?.generate(id);
    let mut runtime = factory.build(
        FreshSandboxBuildSpec {
            backend_options: prepared.backend_options,
            context: prepared.context,
            resources: SandboxResources {
                disk_size_mib: 0,
                ..SandboxResources::default()
            },
        },
        SandboxLaunchConfig {
            sandbox_id: id,
            envd_access_token: Some(token.clone()),
            network: Some(super::super::SandboxNetworkPolicy {
                base_policy: super::super::BaseSandboxNetworkPolicy::Deny,
                ..Default::default()
            }),
            ..Default::default()
        },
    )?;
    let outcome = async {
        super::super::contract::start_ready(runtime.as_mut()).await?;
        let adapter = runtime.interaction().context("missing Docker envd")?;
        let output = adapter
            .run_command(
                "/bin/sh",
                &[
                    "-c",
                    "echo agentenv >/tmp/m4-test; cat /tmp/m4-test; exit 7",
                ],
                &Default::default(),
            )
            .await?;
        ensure!(output.exit_code == 7, "unexpected exit: {output:?}");
        ensure!(
            output.stdout.trim() == "agentenv",
            "unexpected output: {output:?}"
        );
        assert!(adapter.metrics().await?.mem_used > 0);
        let now = chrono::Utc::now();
        let logs = adapter
            .logs(
                now - chrono::Duration::minutes(1),
                now,
                100,
                false,
                None,
                None,
            )
            .await?;
        ensure!(!logs.is_empty(), "Docker envd logs missing");
        let envd = super::super::envd::EnvdInstance::new(
            format!("http://{}:49983", runtime.host_interaction_ip().unwrap()),
            Some(token.clone()),
        );
        let base = format!("http://{}:49983", runtime.host_interaction_ip().unwrap());
        let http = reqwest::Client::builder().no_proxy().build()?;
        let files = format!("{base}/files?path=/tmp/m4-upload");
        http.post(&files)
            .header("X-Access-Token", token.expose())
            .header("Content-Type", "application/octet-stream")
            .body("uploaded content")
            .send()
            .await?
            .error_for_status()?;
        let uploaded = http
            .get(&files)
            .header("X-Access-Token", token.expose())
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        ensure!(uploaded == "uploaded content", "unexpected downloaded file");
        let process = super::super::Executor::new(envd)
            .start_process("/bin/sleep", &["300"], &Default::default())
            .await?;
        let ops = runtime.resident_ops().unwrap();
        let identity = ops.resident_identity();
        super::super::contract::set_resident_state(runtime.as_mut(), true).await?;
        let mut reconnected = factory
            .reconnect_resident(id, &identity, Some(token))
            .await?
            .context("resident disappeared")?;
        super::super::contract::set_resident_state(reconnected.as_mut(), false).await?;
        reconnected.wait_for_ready().await?;
        let output = reconnected
            .interaction()
            .unwrap()
            .run_command("/bin/cat", &["/tmp/m4-test"], &Default::default())
            .await?;
        assert_eq!(output.stdout.trim(), "agentenv");
        let output = reconnected
            .interaction()
            .unwrap()
            .run_command(
                "/bin/sh",
                &["-c", "kill -0 \"$1\"", "sh", &process.pid().to_string()],
                &Default::default(),
            )
            .await?;
        assert_eq!(output.exit_code, 0);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let cleanup = super::super::contract::stop_idempotently(runtime.as_mut()).await;
    outcome?;
    cleanup?;
    Ok(())
}
