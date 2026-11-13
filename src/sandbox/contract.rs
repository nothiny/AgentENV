//! Shared lifecycle assertions for provider tests.
use anyhow::{ensure, Context, Result};

use super::{ResidentStatus, SandboxBackend};

pub(super) async fn start_ready(runtime: &mut dyn SandboxBackend) -> Result<()> {
    runtime.start_nowait().await.context("start runtime")?;
    runtime.wait_for_ready().await.context("wait for runtime")
}

pub(super) async fn set_resident_state(
    runtime: &mut dyn SandboxBackend,
    frozen: bool,
) -> Result<()> {
    let ops = runtime
        .resident_ops()
        .context("missing resident capability")?;
    let identity = ops.resident_identity();
    let expected = if frozen {
        ResidentStatus::Frozen
    } else {
        ResidentStatus::Running
    };
    for _ in 0..2 {
        ops.set_frozen(frozen).await?;
        ensure!(
            ops.resident_status().await? == expected,
            "resident state did not converge"
        );
        ensure!(
            ops.resident_identity() == identity,
            "resident identity changed"
        );
    }
    Ok(())
}

pub(super) async fn stop_idempotently(runtime: &mut dyn SandboxBackend) -> Result<()> {
    runtime.stop().await.context("stop runtime")?;
    runtime.stop().await.context("stop runtime again")
}

#[tokio::test]
async fn contract_accepts_runtime_without_envd_or_ipv4() -> Result<()> {
    use std::sync::Arc;

    use crate::sandbox::mock::{MockBackendFactory, MockBehavior};
    use crate::sandbox::{FreshSandboxBuildSpec, SandboxBackendFactory, SandboxLaunchConfig};

    let factory = MockBackendFactory::with_behavior(Arc::new(
        MockBehavior::resident().without_service_proxy(),
    ));
    let mut runtime = factory.build(
        FreshSandboxBuildSpec {
            context: Default::default(),
            resources: Default::default(),
            backend_options: None,
        },
        SandboxLaunchConfig::default(),
    )?;
    assert!(runtime.interaction().is_none());
    assert!(runtime.service_proxy_ip()?.is_none());
    assert!(runtime.startup_artifacts().is_empty());
    start_ready(runtime.as_mut()).await?;
    set_resident_state(runtime.as_mut(), true).await?;
    set_resident_state(runtime.as_mut(), false).await?;
    stop_idempotently(runtime.as_mut()).await
}
