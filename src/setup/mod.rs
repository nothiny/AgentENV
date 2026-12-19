mod kvm;
mod network_capacity;
mod packages;
mod ublk;

use anyhow::{Context, Result};
use nix::sys::resource::{getrlimit, setrlimit, Resource};
use nix::unistd::{Gid, Group, User};
use std::fs;
use tracing::{info, warn};

use crate::cfg::AppConfig;
use crate::types::SandboxBackendKind;

/// Provision runtime dependencies into the configured deps path.
pub async fn ensure_dependencies(config: &AppConfig) -> Result<()> {
    let deps_path = config.deps_path.clone();
    info!(path = %deps_path.display(), "ensuring dependencies");
    crate::deps::ensure(config, &deps_path).await
}

/// Provision host runtime packages and downloaded runtime assets without
/// requiring VM device access. Intended for `--setup-only` and image builds.
pub async fn ensure_provisioning(config: &AppConfig) -> Result<()> {
    packages::ensure()?;
    ensure_dependencies(config).await?;
    crate::deps::write_generated_overlaybd_global_configs(config, None)?;
    crate::sandbox::resolve_tools_image(config, config.resolved_tools_version()).await?;
    Ok(())
}

/// Provision machine-wide prerequisites for the configured runtime account.
/// This mode is intentionally separate from `--setup-only`, which is also used
/// while assembling release artifacts on unprivileged builders.
pub fn ensure_host(config: &AppConfig, runtime_user: &str, runtime_group: &str) -> Result<()> {
    if !nix::unistd::Uid::effective().is_root() {
        anyhow::bail!("host provisioning requires root; rerun with sudo");
    }
    let runtime_gid = validate_runtime_account(runtime_user, runtime_group)?;

    if kvm::add_user_to_group(runtime_user, runtime_group)? {
        warn!(
            user = runtime_user,
            group = runtime_group,
            "runtime user added to the configured runtime group; restart its session before starting AENV manually"
        );
    }
    if kvm::add_user_to_group(runtime_user, "kvm")? {
        warn!(
            user = runtime_user,
            "runtime user added to the kvm group; restart its session before starting AENV manually"
        );
    }
    ublk::provision(runtime_group)?;
    crate::deps::overlaybd_tools::install_system_default_config(&config.deps_path, runtime_gid)?;
    network_capacity::install_persistent_config().context("install /etc/sysctl.d/99-aenv.conf")?;
    fs::write("/proc/sys/net/ipv4/ip_forward", "1\n").context("enable host IPv4 forwarding")?;
    network_capacity::check_and_adjust();
    Ok(())
}

fn validate_runtime_account(runtime_user: &str, runtime_group: &str) -> Result<Gid> {
    if !is_valid_runtime_account_name(runtime_user) || !is_valid_runtime_account_name(runtime_group)
    {
        anyhow::bail!(
            "runtime user {runtime_user:?} or group {runtime_group:?} is invalid (must match [a-z_][a-z0-9_-]*)"
        );
    }

    let user = User::from_name(runtime_user)
        .with_context(|| format!("look up runtime user {runtime_user}"))?
        .with_context(|| format!("runtime user does not exist: {runtime_user}"))?;
    if user.uid.is_root() {
        anyhow::bail!("runtime user must be non-root");
    }

    let group = Group::from_name(runtime_group)
        .with_context(|| format!("look up runtime group {runtime_group}"))?
        .with_context(|| format!("runtime group does not exist: {runtime_group}"))?;
    if group.gid.as_raw() == 0 {
        anyhow::bail!("runtime group must be non-root");
    }
    Ok(group.gid)
}

fn is_valid_runtime_account_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte == b'_')
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

/// Run all environment setup steps. Fails fast if any prerequisite is unmet.
///
/// Steps:
/// 1. Verify the configured KVM/PVM host mode and `/dev/kvm` access
/// 2. Ensure ublk kernel module is loaded and permissions are set
/// 3. Provision firecracker, kernel, local tools overrides, and OverlayBD
pub async fn ensure_environment(
    config: &AppConfig,
    p2p_facade_address: Option<&str>,
) -> Result<()> {
    info!("running environment setup");

    fs::create_dir_all(&config.runtime_path).with_context(|| {
        format!(
            "create AENV runtime directory {}",
            config.runtime_path.display()
        )
    })?;
    crate::sandbox::prepare_network_runtime(&config.runtime_path)
        .context("prepare AENV network namespace runtime directory")?;

    // 1. Validate runtime OS packages without attempting elevation.
    packages::check_runtime()?;

    // 2. Per-backend prerequisites: /dev/kvm for Firecracker; root and an
    //    OCI runtime for containers.
    if config.backend_enabled(SandboxBackendKind::Firecracker) {
        info!(virtualization_mode = %config.virtualization_mode, "checking virtualization availability");
        kvm::check(config.virtualization_mode)?;
    }
    if config.backend_enabled(SandboxBackendKind::Container) {
        info!(runtime = %config.container.runtime, "checking container runtime");
        check_container_runtime(config)?;
    }

    // 3. ublk setup
    info!("checking ublk module and permissions");
    ublk::check()?;

    // 4. Download dependencies and generate overlaybd runtime configs.
    ensure_dependencies(config).await?;
    crate::deps::write_generated_overlaybd_global_configs(config, p2p_facade_address)?;

    // 5. set nofile limit to a relative large value
    let (soft_limit, hard_limit) = getrlimit(Resource::RLIMIT_NOFILE).context("get rlimit")?;
    if soft_limit < 65536 {
        setrlimit(Resource::RLIMIT_NOFILE, 65536.min(hard_limit), hard_limit)
            .context("set rlimit")?;
    }

    // 6. Host networking is provisioned separately and only validated here.
    let ip_forward = fs::read_to_string("/proc/sys/net/ipv4/ip_forward")
        .context("read host IPv4 forwarding setting")?;
    if ip_forward.trim() != "1" {
        anyhow::bail!("host IPv4 forwarding is disabled; run `server --setup-host` as root");
    }

    network_capacity::check();

    info!("environment setup complete");

    Ok(())
}

/// The container backend runs rootful OCI containers, which need root and the
/// full capability set, and drives them with the runtime CLI, `nsenter` and
/// `ip`.
pub fn check_container_runtime(config: &AppConfig) -> Result<()> {
    if !nix::unistd::Uid::effective().is_root() {
        anyhow::bail!(
            "the container backend requires the server to run as root, as the Docker deployment does; \
             remove \"container\" from enabled_backends to run without root"
        );
    }
    missing_container_tools(&config.container.runtime, |tool| which::which(tool).is_ok())?;
    if config.container.user_namespace {
        check_searchable_by_others(&config.home_path)?;
    }
    if let Some(profile) = &config.container.apparmor_profile {
        check_apparmor_profile(
            profile,
            fs::read_to_string("/sys/module/apparmor/parameters/enabled").ok(),
            fs::read_to_string("/sys/kernel/security/apparmor/profiles").ok(),
        )?;
    }
    Ok(())
}

/// A container in a user namespace is set up by its own unprivileged root,
/// which must reach its bundle under `home_path`: every directory on the
/// way must be searchable by others. Directories not made yet are made so.
fn check_searchable_by_others(home: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for dir in home.ancestors() {
        let Ok(metadata) = fs::metadata(dir) else {
            continue;
        };
        let mode = metadata.permissions().mode();
        if mode & 0o001 == 0 {
            anyhow::bail!(
                "container.user_namespace needs {} searchable by others (mode {:o}): \
                 sandboxes reach their bundle under home_path ({}) as unprivileged users",
                dir.display(),
                mode & 0o7777,
                home.display()
            );
        }
    }
    Ok(())
}

/// `container.apparmor_profile` must be loaded: runc ignores a profile on a
/// host without AppArmor, which would run sandboxes unconfined. When the
/// loaded profiles cannot be listed (securityfs not mounted), runc still
/// refuses to start a container under a profile that is not loaded.
fn check_apparmor_profile(
    profile: &str,
    enabled: Option<String>,
    profiles: Option<String>,
) -> Result<()> {
    let load = "load it as root with `apparmor_parser -r -W config/apparmor/aenv-container`";
    if enabled.as_deref().map(str::trim) != Some("Y") {
        anyhow::bail!(
            "container.apparmor_profile is \"{profile}\" but AppArmor is not enabled on this host"
        );
    }
    match profiles {
        Some(list)
            if !list
                .lines()
                .any(|line| line.split(' ').next() == Some(profile)) =>
        {
            anyhow::bail!("AppArmor profile \"{profile}\" is not loaded; {load}")
        }
        Some(_) => Ok(()),
        None => {
            warn!(profile, "cannot list loaded AppArmor profiles; runc will refuse the profile if it is not loaded");
            Ok(())
        }
    }
}

fn missing_container_tools(runtime: &str, present: impl Fn(&str) -> bool) -> Result<()> {
    let missing: Vec<&str> = [runtime, "nsenter", "ip"]
        .into_iter()
        .filter(|tool| !present(tool))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        anyhow::bail!(
            "the container backend needs these executables, which were not found: {}",
            missing.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::check_apparmor_profile;
    use super::is_valid_runtime_account_name;
    use super::missing_container_tools;

    #[test]
    fn a_home_under_a_private_directory_is_refused_for_user_namespaces() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("private/home");
        std::fs::create_dir_all(&home)?;
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o755))?;
        std::fs::set_permissions(
            temp.path().join("private"),
            std::fs::Permissions::from_mode(0o700),
        )?;
        let err = super::check_searchable_by_others(&home).unwrap_err();
        assert!(err.to_string().contains("private"), "{err}");
        std::fs::set_permissions(
            temp.path().join("private"),
            std::fs::Permissions::from_mode(0o711),
        )?;
        super::check_searchable_by_others(&home)?;
        Ok(())
    }

    #[test]
    fn an_apparmor_profile_must_be_loaded_where_that_can_be_seen() {
        let loaded = Some("aenv-container (enforce)\nfoo (complain)\n".to_owned());
        let on = || Some("Y\n".to_owned());
        assert!(check_apparmor_profile("aenv-container", on(), loaded.clone()).is_ok());
        let err = check_apparmor_profile("aenv", on(), loaded.clone()).unwrap_err();
        assert!(err.to_string().contains("not loaded"), "{err}");
        let err = check_apparmor_profile("aenv-container", Some("N\n".into()), loaded).unwrap_err();
        assert!(err.to_string().contains("not enabled"), "{err}");
        assert!(check_apparmor_profile("aenv-container", None, None).is_err());
        // Unlisted: left to runc, which refuses a profile that is not loaded.
        assert!(check_apparmor_profile("aenv-container", on(), None).is_ok());
    }

    #[test]
    fn container_tools_are_reported_when_missing() {
        assert!(missing_container_tools("runc", |_| true).is_ok());
        let err = missing_container_tools("/opt/crun", |tool| tool == "ip").unwrap_err();
        assert!(
            err.to_string().ends_with("not found: /opt/crun, nsenter"),
            "{err}"
        );
    }

    #[test]
    fn runtime_account_names_match_installer_validation() {
        for name in ["aenv", "_aenv", "aenv-1", "aenv_service"] {
            assert!(is_valid_runtime_account_name(name), "{name}");
        }
        for name in ["", "Aenv", "a.env", "-aenv", "aenv service"] {
            assert!(!is_valid_runtime_account_name(name), "{name}");
        }
    }
}
