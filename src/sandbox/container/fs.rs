//! Host mount, filesystem freeze/thaw (`FIFREEZE` / `FITHAW`), and sandbox
//! work-directory teardown helpers.

use std::path::Path;

use anyhow::{bail, Context, Result};
use nix::mount::{mount, umount2, MntFlags, MsFlags};
use tracing::warn;

use super::{bundle, netns};

const FIFREEZE: libc::c_ulong = 0xC004_5877;
const FITHAW: libc::c_ulong = 0xC004_5878;

/// Whether `path` is a mount point in this mount namespace.
pub(super) fn is_mount_point(path: &Path) -> Result<bool> {
    let mountinfo =
        std::fs::read_to_string("/proc/self/mountinfo").context("read /proc/self/mountinfo")?;
    let mounted = mount_points(&mountinfo).any(|point| Path::new(&point) == path);
    Ok(mounted)
}

/// Mount points listed in a mountinfo file, with octal escapes decoded.
fn mount_points(mountinfo: &str) -> impl Iterator<Item = String> + '_ {
    mountinfo.lines().filter_map(|line| {
        let escaped = line.split(' ').nth(4)?;
        let mut point = String::with_capacity(escaped.len());
        let mut rest = escaped;
        while let Some(index) = rest.find('\\') {
            point.push_str(&rest[..index]);
            let code = rest.get(index + 1..index + 4)?;
            point.push(u8::from_str_radix(code, 8).ok()? as char);
            rest = &rest[index + 4..];
        }
        point.push_str(rest);
        Some(point)
    })
}

/// Unmounts every mount stacked on `path`. Not mounted is success.
pub(super) fn unmount(path: &Path) -> Result<()> {
    while is_mount_point(path)? {
        match umount2(path, MntFlags::empty()) {
            Ok(()) => {}
            Err(nix::errno::Errno::EBUSY) => {
                warn!(path = %path.display(), "mount busy; detaching");
                umount2(path, MntFlags::MNT_DETACH)
                    .with_context(|| format!("detach {}", path.display()))?;
            }
            Err(err) => bail!("unmount {}: {err}", path.display()),
        }
    }
    Ok(())
}

pub(super) fn mount_ext4(device: &Path, target: &Path, read_only: bool) -> Result<()> {
    std::fs::create_dir_all(target).with_context(|| format!("create {}", target.display()))?;
    let mut flags = MsFlags::MS_NOATIME | MsFlags::MS_NODEV;
    if read_only {
        flags |= MsFlags::MS_RDONLY;
    }
    // A read-only mount must not replay the journal: that would write to a
    // device other sandboxes may share.
    let data = read_only.then_some("noload");
    mount(Some(device), target, Some("ext4"), flags, data)
        .with_context(|| format!("mount {} on {}", device.display(), target.display()))
}

/// `FIFREEZE`/`FITHAW` on the filesystem mounted at `mount_point`.
fn freeze_ioctl(mount_point: &Path, request: libc::c_ulong) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let dir = std::fs::File::open(mount_point)?;
    let mut arg: libc::c_int = 0;
    // SAFETY: FIFREEZE/FITHAW take an int argument the kernel ignores, and
    // `dir` keeps the descriptor open for the call.
    let rc = unsafe { libc::ioctl(dir.as_raw_fd(), request as _, &mut arg) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub(super) fn freeze(mount_point: &Path) -> Result<()> {
    freeze_ioctl(mount_point, FIFREEZE).with_context(|| format!("freeze {}", mount_point.display()))
}

/// Thaws `mount_point`; not frozen (`EINVAL`) is success.
pub(super) fn thaw(mount_point: &Path) -> bool {
    match freeze_ioctl(mount_point, FITHAW) {
        Ok(()) => true,
        Err(err) if err.raw_os_error() == Some(libc::EINVAL) => true,
        Err(err) => {
            warn!(mount = %mount_point.display(), error = %err, "thaw failed");
            false
        }
    }
}

pub(super) fn sync_filesystem(mount_point: &Path) -> Result<()> {
    let dir = std::fs::File::open(mount_point)
        .with_context(|| format!("open {}", mount_point.display()))?;
    nix::unistd::syncfs(&dir).with_context(|| format!("syncfs {}", mount_point.display()))
}

/// The previous server may have exited without dropping its cached tools handle.
pub(super) fn remove_stale_tools_mounts(base: &Path) -> Result<()> {
    let entries = match std::fs::read_dir(base) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).context("read shared tools mount directory"),
    };
    for entry in entries {
        let path = entry?.path();
        unmount(&path)?;
        std::fs::remove_dir(&path).with_context(|| format!("remove {}", path.display()))?;
    }
    Ok(())
}

/// Unmounts everything under a leftover sandbox work directory in reverse
/// attachment order (`netns` -> idmap clones -> subPath binds -> drives ->
/// base mounts) and removes the directory.
pub(super) fn remove_work_dir(dir: &Path) -> Result<()> {
    netns::remove_netns(&dir.join("netns"))?;
    if let Ok(clones) = std::fs::read_dir(dir.join(bundle::DRIVES_IDMAP)) {
        for clone in clones.flatten() {
            unmount(&clone.path())?;
        }
    }
    for clone in [bundle::TOOLS_IDMAP, bundle::ROOTFS_IDMAP] {
        unmount(&dir.join(clone))?;
    }
    if let Ok(binds) = std::fs::read_dir(dir.join("binds")) {
        for bind in binds.flatten() {
            unmount(&bind.path())?;
        }
    }
    if let Ok(drives) = std::fs::read_dir(dir.join("drives")) {
        for drive in drives.flatten() {
            if is_mount_point(&drive.path())? {
                thaw(&drive.path());
            }
            unmount(&drive.path())?;
        }
    }
    for mount_point in ["tools", "rootfs"] {
        if is_mount_point(&dir.join(mount_point))? {
            thaw(&dir.join(mount_point));
        }
        unmount(&dir.join(mount_point))?;
    }
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("remove {}", dir.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_points_decode_escapes() {
        let mountinfo = "36 35 98:0 /mnt1 /mnt/a\\040b rw,noatime master:1 - ext3 /dev/root rw\n\
                         37 35 98:0 / /work/x/rootfs rw - ext4 /dev/ublkb3 rw\n";
        let points: Vec<_> = mount_points(mountinfo).collect();
        assert_eq!(
            points,
            vec!["/mnt/a b".to_string(), "/work/x/rootfs".to_string()]
        );
    }
}
