//! Network for a container sandbox: a namespace of its own, joined to a
//! leased slot by a veth pair, replacing the Firecracker TAP on mixed nodes.
//!
//! The slot-side end keeps the name `tap0`, so the slot's forwarding,
//! anti-spoofing and egress rules apply to the container as they do to a VM.
//! A slot modified this way is destroyed on release rather than pooled.

use std::fs::{self, File};
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use anyhow::{anyhow, bail, Context, Result};
use nix::mount::{mount, umount2, MntFlags, MsFlags};
use nix::sched::{unshare, CloneFlags};

use crate::sandbox::network::Slot;

/// Guest link addresses, as returned by `Slot::guest_link`.
#[derive(Clone, Copy, Debug)]
pub(super) struct GuestLink {
    tap_ip: Ipv4Addr,
    pub(super) guest_ip: Ipv4Addr,
    prefix: u8,
    replace_tap: bool,
}

impl GuestLink {
    pub(super) fn for_slot(slot: &Slot, replace_tap: bool) -> Self {
        let (tap_ip, guest_ip, prefix) = slot.guest_link();
        Self {
            tap_ip,
            guest_ip,
            prefix,
            replace_tap,
        }
    }
}

/// Creates a persistent network namespace bound at `path`.
pub(super) fn create_netns(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create netns directory {}", parent.display()))?;
    }
    File::create(path).with_context(|| format!("create netns file {}", path.display()))?;
    let target = path.to_path_buf();
    // Namespace membership is per thread: unshare on a throwaway thread so
    // the caller's thread stays in its own namespace.
    thread::spawn(move || -> Result<()> {
        unshare(CloneFlags::CLONE_NEWNET).context("unshare(CLONE_NEWNET)")?;
        mount(
            Some("/proc/thread-self/ns/net"),
            &target,
            None::<&str>,
            MsFlags::MS_BIND,
            None::<&str>,
        )
        .with_context(|| format!("bind netns to {}", target.display()))?;
        Ok(())
    })
    .join()
    .map_err(|panic| anyhow!("netns creation thread panicked: {panic:?}"))?
}

/// Binds the network namespace at `source` (a `/proc/<pid>/ns/net`) to
/// `path`, so it outlives that process.
pub(super) fn bind_netns(source: &Path, path: &Path) -> Result<()> {
    File::create(path).with_context(|| format!("create netns file {}", path.display()))?;
    mount(
        Some(source),
        path,
        None::<&str>,
        MsFlags::MS_BIND,
        None::<&str>,
    )
    .with_context(|| format!("bind {} to {}", source.display(), path.display()))
}

/// Unmounts and removes the namespace at `path`. Missing is success.
pub(super) fn remove_netns(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    while super::is_mount_point(path)? {
        umount2(path, MntFlags::MNT_DETACH)
            .with_context(|| format!("unmount netns {}", path.display()))?;
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("remove netns file {}", path.display())),
    }
}

fn ip_in(netns: &Path, args: &[&str]) -> Result<()> {
    let mut net = std::ffi::OsString::from("--net=");
    net.push(netns);
    let output = Command::new("nsenter")
        .arg(&net)
        .arg("ip")
        .args(args)
        .output()
        .context("spawn nsenter ip")?;
    if !output.status.success() {
        bail!(
            "ip {} in {}: {}",
            args.join(" "),
            netns.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Runs `commands` as one `ip -batch` in `netns`: one process instead of
/// one per command. `ip` stops at the first failing command.
fn ip_batch_in(netns: &Path, commands: &[String]) -> Result<()> {
    let mut net = std::ffi::OsString::from("--net=");
    net.push(netns);
    let mut child = Command::new("nsenter")
        .arg(&net)
        .args(["ip", "-batch", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn nsenter ip")?;
    let script = commands.join("\n") + "\n";
    child
        .stdin
        .take()
        .context("ip batch has no stdin")?
        .write_all(script.as_bytes())
        .context("write ip batch")?;
    let output = child.wait_with_output().context("wait for nsenter ip")?;
    if !output.status.success() {
        bail!(
            "ip -batch in {} ({}): {}",
            netns.display(),
            commands.join("; "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Creates a veth pair whose slot end is `tap0` and whose other end is `eth0`
/// in `guest_netns`, and configures both ends and the guest default route.
pub(super) fn attach_guest(slot_netns: &Path, guest_netns: &Path, link: GuestLink) -> Result<()> {
    let guest: PathBuf = guest_netns.to_path_buf();
    let guest_str = guest.to_str().context("guest netns path is not UTF-8")?;
    let tap = format!("{}/{}", link.tap_ip, link.prefix);
    let addr = format!("{}/{}", link.guest_ip, link.prefix);
    let tap_ip = link.tap_ip.to_string();

    if link.replace_tap {
        ip_batch_in(slot_netns, &["link del tap0".to_owned()])?;
    }
    // On its own, as arguments: `ip -batch` would split a netns path with
    // spaces in it (it derives from the state directory).
    ip_in(
        slot_netns,
        &[
            "link", "add", "tap0", "type", "veth", "peer", "name", "eth0", "netns", guest_str,
        ],
    )?;
    ip_batch_in(
        slot_netns,
        &[
            format!("addr add {tap} dev tap0"),
            "link set tap0 up".to_owned(),
        ],
    )?;
    ip_batch_in(
        &guest,
        &[
            "link set lo up".to_owned(),
            format!("addr add {addr} dev eth0"),
            "link set eth0 up".to_owned(),
            format!("route add default via {tap_ip}"),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_guest_link(create_tap: bool) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let guest = dir.path().join("guest netns");
        let slot = Slot::test_network(create_tap)?;
        let ns = slot.namespace_path();
        assert_eq!(ip_in(&ns, &["link", "show", "tap0"]).is_ok(), create_tap);
        let link = GuestLink::for_slot(&slot, create_tap);
        create_netns(&guest)?;
        let result = attach_guest(&ns, &guest, link)
            .and_then(|()| ip_in(&guest, &["route", "get", &link.tap_ip.to_string()]))
            .and_then(|()| ip_in(&ns, &["route", "get", &link.guest_ip.to_string()]));
        remove_netns(&guest)?;
        drop(slot);
        assert!(!ns.exists() && !guest.exists());
        result
    }

    #[test]
    #[ignore = "requires CAP_NET_ADMIN/CAP_SYS_ADMIN and creates network namespaces"]
    fn container_veth_attaches_without_a_tap() -> Result<()> {
        check_guest_link(false)
    }

    #[test]
    #[ignore = "requires CAP_NET_ADMIN/CAP_SYS_ADMIN and creates network namespaces"]
    fn container_veth_replaces_a_firecracker_tap() -> Result<()> {
        check_guest_link(true)
    }
}
