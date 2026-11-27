//! Firecracker processes a previous run of this server left behind.
//!
//! VMs run in their own process group and outlive a server that is killed:
//! they keep their network namespace, host veth and ublk devices, and the
//! next server waits on or collides with all three. At startup, before any
//! of those is set up again, every `firecracker` whose API socket lies under
//! this node's work root is killed, and work directories nothing uses are
//! removed. Paused sandboxes are not processes, so none of theirs is touched.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tracing::{info, warn};

const EXIT_WAIT: Duration = Duration::from_secs(5);

/// The API socket a `firecracker` command line names, if `cmdline` (as in
/// `/proc/<pid>/cmdline`) is one.
fn firecracker_api_sock(cmdline: &[u8]) -> Option<PathBuf> {
    let mut args = cmdline
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty());
    let program = std::str::from_utf8(args.next()?).ok()?;
    if Path::new(program).file_name()?.to_str()? != "firecracker" {
        return None;
    }
    while let Some(arg) = args.next() {
        let arg = std::str::from_utf8(arg).ok()?;
        if let Some(path) = arg.strip_prefix("--api-sock=") {
            return Some(PathBuf::from(path));
        }
        if arg == "--api-sock" {
            return Some(PathBuf::from(std::str::from_utf8(args.next()?).ok()?));
        }
    }
    None
}

/// Processes whose `firecracker` API socket lies under `work_root`.
fn orphans_under(work_root: &Path) -> Vec<(i32, PathBuf)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let own = std::process::id() as i32;
    entries
        .flatten()
        .filter_map(|entry| {
            let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
            if pid == own {
                return None;
            }
            let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
            let sock = firecracker_api_sock(&cmdline)?;
            sock.starts_with(work_root).then_some((pid, sock))
        })
        .collect()
}

/// Kills the Firecracker processes a previous run left under `work_root`
/// and removes the `agentenv-fc-*` directories no live process uses.
/// Returns the processes killed.
pub fn sweep(work_root: &Path) -> usize {
    if !work_root.exists() {
        return 0;
    }
    let work_root = std::fs::canonicalize(work_root).unwrap_or_else(|_| work_root.to_path_buf());
    let orphans = orphans_under(&work_root);
    let mut killed = Vec::new();
    for (pid, sock) in &orphans {
        // The same process still, not a pid reused since the scan.
        let still = std::fs::read(format!("/proc/{pid}/cmdline"))
            .ok()
            .and_then(|cmdline| firecracker_api_sock(&cmdline));
        if still.as_ref() != Some(sock) {
            continue;
        }
        match nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(*pid),
            nix::sys::signal::Signal::SIGKILL,
        ) {
            Ok(()) => {
                info!(pid, api_sock = %sock.display(), "killed a firecracker process left by an earlier run");
                killed.push(*pid);
            }
            Err(err) => {
                warn!(pid, error = %err, "cannot kill a firecracker process left by an earlier run")
            }
        }
    }
    let started = Instant::now();
    while killed
        .iter()
        .any(|pid| Path::new(&format!("/proc/{pid}")).exists())
        && started.elapsed() < EXIT_WAIT
    {
        std::thread::sleep(Duration::from_millis(20));
    }

    // Work directories of sandboxes and warm entries; managed snapshots of
    // paused sandboxes live beside them and stay.
    let in_use: Vec<PathBuf> = orphans_under(&work_root)
        .into_iter()
        .map(|(_, sock)| sock)
        .collect();
    if let Ok(entries) = std::fs::read_dir(&work_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_work_dir = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("agentenv-fc-"));
            if !is_work_dir || in_use.iter().any(|sock| sock.starts_with(&path)) {
                continue;
            }
            if let Err(err) = std::fs::remove_dir_all(&path) {
                warn!(dir = %path.display(), error = %err, "cannot remove a firecracker work directory left by an earlier run");
            }
        }
    }
    killed.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmdline(args: &[&str]) -> Vec<u8> {
        args.iter().flat_map(|arg| arg.bytes().chain([0])).collect()
    }

    #[test]
    fn the_api_socket_of_a_firecracker_command_line() {
        assert_eq!(
            firecracker_api_sock(&cmdline(&[
                "/usr/local/bin/firecracker",
                "--api-sock",
                "/home/fc/agentenv-fc-1/api.sock",
                "--level",
                "Info",
            ])),
            Some(PathBuf::from("/home/fc/agentenv-fc-1/api.sock"))
        );
        assert_eq!(
            firecracker_api_sock(&cmdline(&["firecracker", "--api-sock=/w/s.sock"])),
            Some(PathBuf::from("/w/s.sock"))
        );
        assert_eq!(
            firecracker_api_sock(&cmdline(&["/bin/sh", "-c", "firecracker --api-sock /w/s"])),
            None
        );
        assert_eq!(firecracker_api_sock(&cmdline(&["firecracker"])), None);
        assert_eq!(firecracker_api_sock(b""), None);
    }

    #[test]
    fn a_sweep_removes_work_dirs_no_process_uses() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join("agentenv-fc-stale/sub")).unwrap();
        std::fs::create_dir_all(temp.path().join("managed-snapshots/sbx")).unwrap();
        assert_eq!(sweep(temp.path()), 0);
        assert!(!temp.path().join("agentenv-fc-stale").exists());
        assert!(temp.path().join("managed-snapshots/sbx").exists());
    }
}
