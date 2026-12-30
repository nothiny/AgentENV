//! Node-wide container paths, probed CRIU/OCI runtime capabilities, and
//! immutable configuration snapshot shared by every container sandbox on a node.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tracing::{info, warn};

use super::dumps::NodeRestores;
use super::runtime::OciRuntime;
use crate::cfg::{AppConfig, CriuNetworkLock, SharedPagesDiscard};

/// Where container sandboxes keep their state on this node.
#[derive(Clone, Debug)]
pub(super) struct ContainerPaths {
    /// One directory per sandbox: bundle, mounts, netns, log.
    pub work_base: PathBuf,
    /// The OCI runtime's state directory.
    pub runtime_root: PathBuf,
    /// One mount per active or cached read-only tools device.
    pub tools_base: PathBuf,
    /// Sealed rootfs layers shared by a sandbox and its forks.
    pub layers_base: PathBuf,
    /// Process dumps of full forks, each kept while its children restore.
    pub captures_base: PathBuf,
    /// Snapshot dumps unpacked for the sandboxes launched from them.
    pub dump_cache_base: PathBuf,
}

impl ContainerPaths {
    pub(super) fn from_config(config: &AppConfig) -> Self {
        Self {
            work_base: config.home_path.join("container/sandboxes"),
            runtime_root: config.runtime_path.join("container/runtime"),
            tools_base: config.runtime_path.join("container/shared-tools"),
            layers_base: sealed_layers_base(config),
            captures_base: config.home_path.join("container/fork-captures"),
            dump_cache_base: config.home_path.join("container/dump-cache"),
        }
    }
}

/// Where sealed rootfs layers live. Startup reconciliation removes them, so
/// snapshots that outlive a restart adopt them into their own artifacts.
pub(crate) fn sealed_layers_base(config: &AppConfig) -> PathBuf {
    config.home_path.join("container/layers")
}

/// CRIU binary capable of `criu merge-images` (AgentENV's CRIU fork, `images/criu`).
#[derive(Clone, Debug)]
pub(super) struct MergeCriu {
    pub binary: PathBuf,
    /// Supports `--keep-root` to merge upper levels while keeping the root shared.
    pub keep_root: bool,
}

/// Runtime-probed container capabilities for this node, determined once when
/// [`super::ContainerSandboxFactory::from_config`] runs.
#[derive(Clone, Debug, Default)]
pub(super) struct ContainerNodeCaps {
    /// Patched CRIU supporting `--share-pages` copy-on-write dump mappings.
    pub shared_pages: bool,
    /// Patched CRIU supporting `network-lock skip` over RPC (`criu.conf`).
    pub network_lock_skip: bool,
    /// Patched CRIU supporting background dump-chain merging (`criu merge-images`).
    pub merge_criu: Option<MergeCriu>,
}

/// Shared node context held by [`super::ContainerSandboxFactory`], every live
/// [`super::ContainerSandbox`], and [`super::fork::ContainerForkCapture`].
pub(super) struct ContainerNodeContext {
    pub app_config: AppConfig,
    pub runtime: OciRuntime,
    pub paths: ContainerPaths,
    pub caps: ContainerNodeCaps,
    pub restores: Arc<NodeRestores>,
}

impl ContainerNodeContext {
    pub(super) fn from_config(config: &AppConfig) -> Arc<Self> {
        let paths = ContainerPaths::from_config(config);
        let runtime_name = config.container.runtime.clone();
        let mut oci = OciRuntime::new(runtime_name.clone(), &paths.runtime_root);
        // Every feature probe below runs against the exact CRIU executable the OCI runtime runs.
        let mut criu = PathBuf::from("criu");
        let mut custom_criu = false;
        if let Some(path) = &config.container.criu_path {
            match oci.use_criu(path, &config.runtime_path.join("container/criu-bin")) {
                Ok(linked) => {
                    criu = linked;
                    custom_criu = true;
                }
                Err(err) => warn!(
                    criu = %path.display(),
                    error = %format_args!("{err:#}"),
                    "cannot use container.criu_path; using the criu on PATH"
                ),
            }
        }

        let can_checkpoint = match pause_support(&runtime_name, &criu) {
            Ok(criu_ver) => {
                if !custom_criu && criu_needs_linux616_socket_fix(criu_ver, host_kernel_version()) {
                    warn!(
                        criu = %criu.display(),
                        criu_version = ?criu_ver,
                        "host kernel is Linux 6.16+ and stock CRIU < 4.3 fails to dump active \
                         sockets (EOPNOTSUPP); set container.criu_path to AgentENV's CRIU 4.3.1+"
                    );
                }
                true
            }
            Err(reason) => {
                warn!(
                    runtime = %runtime_name,
                    %reason,
                    "container sandboxes cannot pause on this node; timeouts delete them"
                );
                false
            }
        };
        crate::types::set_container_pause_available(can_checkpoint);

        let shared_pages = config.container.shared_pages
            && if custom_criu {
                shared_pages_support(&criu)
            } else {
                warn!(
                    "container.shared_pages needs a usable container.criu_path; launches copy their memory"
                );
                false
            };

        let network_lock_skip = config.container.criu_network_lock == CriuNetworkLock::Skip
            && custom_criu
            && network_lock_skip_support(&criu);

        let merge_supported = shared_pages
            && config.container.dump_flatten_depth > 0
            && criu_feature(&criu, "merge_images");
        if shared_pages && config.container.dump_flatten_depth > 0 && !merge_supported {
            warn!(
                criu = %criu.display(),
                "this CRIU lacks merge-images support (AgentENV's CRIU fork); long dump chains are not merged"
            );
        }
        let merge_criu = merge_supported.then(|| {
            let keep_root = criu_feature(&criu, "merge_images_keep_root");
            if !keep_root {
                warn!(
                    criu = %criu.display(),
                    "this CRIU's merge-images lacks --keep-root; dump chains are merged in full"
                );
            }
            MergeCriu {
                binary: criu.clone(),
                keep_root,
            }
        });

        if shared_pages && config.container.shared_pages_discard == SharedPagesDiscard::Reread {
            warn!(
                "container.shared_pages_discard = \"reread\": MADV_DONTNEED on shared memory \
                 reads the dump back instead of zeros, which breaks allocators that expect \
                 zeroed pages (jemalloc)"
            );
        }

        let runtime_handle = tokio::runtime::Handle::try_current().ok();
        let restores = NodeRestores::new(
            &config.container,
            paths.dump_cache_base.clone(),
            runtime_handle,
        );
        Arc::new(Self {
            app_config: config.clone(),
            runtime: oci,
            paths,
            caps: ContainerNodeCaps {
                shared_pages,
                network_lock_skip,
                merge_criu,
            },
            restores,
        })
    }

    /// Whether a sandbox started fresh on this node runs inside its own user namespace.
    pub(super) fn fresh_user_namespace(&self) -> bool {
        self.app_config.container.user_namespace && self.runtime.is_runc()
    }
}

/// Whether `runtime` can pause containers here: dump and restore pass runc's
/// CRIU options (`--tcp-established`, `--file-locks`, CRIU config annotation),
/// which `runc` and `crun` accept and `runsc` does not, and CRIU must work.
fn pause_support(runtime: &str, criu: &Path) -> std::result::Result<Option<(u32, u32)>, String> {
    if !runtime_checkpoints_with_criu(runtime) {
        return Err(format!("{runtime} does not checkpoint with CRIU"));
    }
    let criu_ver = match std::process::Command::new(criu).arg("--version").output() {
        Ok(output) if output.status.success() => {
            parse_major_minor(&String::from_utf8_lossy(&output.stdout))
        }
        Ok(output) => return Err(format!("criu --version failed: {}", output.status)),
        Err(err) => return Err(format!("criu is not available: {err}")),
    };
    // crun links CRIU in as a library, loaded when it checkpoints.
    if Path::new(runtime)
        .file_name()
        .and_then(|name| name.to_str())
        == Some("crun")
    {
        let version = std::process::Command::new(runtime)
            .arg("--version")
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .map_err(|err| format!("{runtime} --version: {err}"))?;
        if !version.contains("+CRIU") {
            return Err(format!("{runtime} was built without CRIU"));
        }
        let libraries = std::process::Command::new("ldconfig")
            .arg("-p")
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .map_err(|err| format!("ldconfig -p: {err}"))?;
        if !libraries.contains("libcriu.so.2") {
            return Err(
                "libcriu.so.2, which crun loads to checkpoint, is not installed".to_owned(),
            );
        }
    }
    Ok(criu_ver)
}

fn parse_major_minor(text: &str) -> Option<(u32, u32)> {
    let token = text
        .lines()
        .find_map(|line| line.strip_prefix("Version:"))
        .unwrap_or(text)
        .split_whitespace()
        .next()?;
    let mut parts = token.split(['.', '-', '+']);
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

fn host_kernel_version() -> Option<(u32, u32)> {
    let uts = nix::sys::utsname::uname().ok()?;
    parse_major_minor(&uts.release().to_string_lossy())
}

fn criu_needs_linux616_socket_fix(
    criu_version: Option<(u32, u32)>,
    kernel_version: Option<(u32, u32)>,
) -> bool {
    matches!(
        (criu_version, kernel_version),
        (Some(criu), Some(kernel)) if kernel >= (6, 16) && criu < (4, 3)
    )
}

/// Whether `criu check --feature FEATURE` passes for the CRIU at `criu`.
fn criu_feature(criu: &Path, feature: &str) -> bool {
    std::process::Command::new(criu)
        .args(["check", "--feature", feature])
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Whether the CRIU at `criu` reads `network-lock` from a config file over
/// RPC (AgentENV's CRIU fork, `images/criu`). Logs which.
fn network_lock_skip_support(criu: &Path) -> bool {
    if criu_feature(criu, "network_lock_rpc_config") {
        info!(criu = %criu.display(), "container dumps skip CRIU's network lock");
        true
    } else {
        warn!(
            criu = %criu.display(),
            "this CRIU lacks network-lock RPC config support (or cannot run); container dumps lock the network"
        );
        false
    }
}

/// Whether the CRIU at `criu` maps restored pages copy-on-write
/// (`--share-pages`, AgentENV's CRIU fork). Logs why not.
fn shared_pages_support(criu: &Path) -> bool {
    match std::process::Command::new(criu)
        .args(["check", "--share-pages"])
        .output()
    {
        Ok(output) if output.status.success() => {
            info!(criu = %criu.display(), "launches from container snapshots share their memory pages");
            true
        }
        Ok(output) => {
            warn!(
                criu = %criu.display(),
                error = %String::from_utf8_lossy(&output.stderr).trim(),
                "this CRIU cannot share pages (not built with images/criu/build.sh?); launches copy their memory"
            );
            false
        }
        Err(err) => {
            warn!(criu = %criu.display(), error = %err, "cannot run container.criu_path; launches copy their memory");
            false
        }
    }
}

fn runtime_checkpoints_with_criu(runtime: &str) -> bool {
    matches!(
        Path::new(runtime)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("runc" | "crun")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_criu_runtimes_can_pause() {
        assert!(runtime_checkpoints_with_criu("runc"));
        assert!(runtime_checkpoints_with_criu("/usr/sbin/crun"));
        assert!(!runtime_checkpoints_with_criu("runsc"));
        assert!(!runtime_checkpoints_with_criu("/usr/local/bin/runsc"));
    }

    #[test]
    fn flags_stock_criu_older_than_4_3_on_linux_6_16_and_newer() {
        assert_eq!(parse_major_minor("Version: 4.1.1\n"), Some((4, 1)));
        assert_eq!(
            parse_major_minor("Version: 4.3.1\nGitID: f92ed0f\n"),
            Some((4, 3))
        );
        assert_eq!(parse_major_minor("6.18.58.1-wsl2-aenv+"), Some((6, 18)));
        assert!(criu_needs_linux616_socket_fix(Some((4, 1)), Some((6, 16))));
        assert!(criu_needs_linux616_socket_fix(Some((4, 2)), Some((6, 18))));
        assert!(!criu_needs_linux616_socket_fix(Some((4, 3)), Some((6, 18))));
        assert!(!criu_needs_linux616_socket_fix(Some((4, 1)), Some((6, 15))));
    }
}
