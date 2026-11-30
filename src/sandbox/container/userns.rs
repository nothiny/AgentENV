//! A container's user namespace: its root is an unprivileged host id.
//!
//! Each sandbox maps container ids `0..USERNS_SIZE` onto its own range of
//! host ids, picked by its network slot, which no other live sandbox on the
//! node holds. The runtime creates the user namespace (and the network
//! namespace, so that it belongs to the user namespace); a restore rebases
//! the dumped mapping onto the new range with the patched CRIU's
//! `userns-base`.
//!
//! The rootfs, the tools drive and every drive bind are idmapped clones of
//! their host mounts: files stored as uid 0 show as the sandbox's host root
//! inside, and what it writes is stored as uid 0, so images, layers and
//! volumes stay the same whichever range wrote them. Their plain host
//! mounts stay for the server: freezing, sealing and capture.

use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use nix::sched::{unshare, CloneFlags};

/// Container ids a sandbox maps: the usual 16-bit range.
pub(super) const USERNS_SIZE: u32 = 65_536;

/// The host ids container id 0 and up map to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct UsernsRange {
    pub base: u32,
}

impl UsernsRange {
    /// The range of the sandbox on network slot `slot`, from `base` up.
    pub fn for_slot(base: u32, slot: u32) -> Result<Self> {
        let start = u64::from(base) + u64::from(slot) * u64::from(USERNS_SIZE);
        // The kernel reserves (uid_t)-1.
        if start + u64::from(USERNS_SIZE) > u64::from(u32::MAX) {
            bail!("container.userns_base {base:#x} leaves no id range for slot {slot}");
        }
        Ok(Self { base: start as u32 })
    }

    /// The `uid_map`/`gid_map` line, and the OCI mapping.
    fn map_line(self) -> String {
        format!("0 {} {USERNS_SIZE}\n", self.base)
    }

    pub fn oci_mappings(self) -> serde_json::Value {
        serde_json::json!([{"containerID": 0, "hostID": self.base, "size": USERNS_SIZE}])
    }
}

/// A user namespace with `range`'s mapping, held only to idmap mounts with:
/// an idmapped mount keeps its own copy of the mapping. The process that
/// made it is gone when this returns.
pub(super) fn mapping_namespace(range: UsernsRange) -> Result<File> {
    let mut command = Command::new("sleep");
    command
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: runs between fork and exec in the child, which only unshares.
    unsafe {
        command.pre_exec(|| {
            unshare(CloneFlags::CLONE_NEWUSER).map_err(std::io::Error::from)?;
            Ok(())
        });
    }
    // `spawn` returns once the child has exec'd, after the unshare.
    let mut child = command.spawn().context("spawn user namespace holder")?;
    let pid = child.id();
    let made = (|| -> Result<File> {
        let line = range.map_line();
        for map in ["uid_map", "gid_map"] {
            std::fs::write(format!("/proc/{pid}/{map}"), &line)
                .with_context(|| format!("write {map} of the user namespace holder"))?;
        }
        File::open(format!("/proc/{pid}/ns/user")).context("open the holder's user namespace")
    })();
    let _ = child.kill();
    let _ = child.wait();
    made
}

// Not in libc for every target this builds on.
const OPEN_TREE_CLONE: libc::c_uint = 1;
const OPEN_TREE_CLOEXEC: libc::c_uint = libc::O_CLOEXEC as libc::c_uint;
const AT_RECURSIVE: libc::c_uint = 0x8000;
const MOUNT_ATTR_RDONLY: u64 = 0x1;
const MOUNT_ATTR_IDMAP: u64 = 0x0010_0000;
const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 0x4;

#[repr(C)]
struct MountAttr {
    attr_set: u64,
    attr_clr: u64,
    propagation: u64,
    userns_fd: u64,
}

fn c_path(path: &Path) -> Result<std::ffi::CString> {
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .with_context(|| format!("{} has a NUL byte", path.display()))
}

/// Mounts an idmapped clone of the mount at `source` (and those under it)
/// on `target`, read-only if asked. `target` is created if missing.
pub(super) fn idmap_clone(
    source: &Path,
    target: &Path,
    userns: &File,
    read_only: bool,
) -> Result<()> {
    if !target.exists() {
        if source.is_dir() {
            std::fs::create_dir_all(target)
        } else {
            File::create(target).map(drop)
        }
        .with_context(|| format!("create {}", target.display()))?;
    }
    let source_c = c_path(source)?;
    // SAFETY: plain syscalls on valid C strings and owned descriptors.
    let tree = unsafe {
        libc::syscall(
            libc::SYS_open_tree,
            libc::AT_FDCWD,
            source_c.as_ptr(),
            OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC | AT_RECURSIVE,
        )
    };
    if tree < 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("clone the mount at {}", source.display()));
    }
    // SAFETY: open_tree returned a new descriptor we now own.
    let tree = unsafe { OwnedFd::from_raw_fd(tree as i32) };
    let attr = MountAttr {
        attr_set: MOUNT_ATTR_IDMAP | if read_only { MOUNT_ATTR_RDONLY } else { 0 },
        attr_clr: 0,
        propagation: 0,
        userns_fd: userns.as_raw_fd() as u64,
    };
    let empty = c"";
    // SAFETY: `attr` outlives the call; its size is passed alongside.
    let set = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            tree.as_raw_fd(),
            empty.as_ptr(),
            libc::AT_EMPTY_PATH as libc::c_uint | AT_RECURSIVE,
            &attr as *const MountAttr,
            std::mem::size_of::<MountAttr>(),
        )
    };
    if set < 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("idmap the clone of {}", source.display()));
    }
    let target_c = c_path(target)?;
    // SAFETY: as above.
    let moved = unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            empty.as_ptr(),
            libc::AT_FDCWD,
            target_c.as_ptr(),
            MOVE_MOUNT_F_EMPTY_PATH,
        )
    };
    if moved < 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("mount the idmapped clone on {}", target.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_follow_the_slot_and_stay_below_the_reserved_id() {
        let base = 0x1000_0000;
        assert_eq!(UsernsRange::for_slot(base, 0).unwrap().base, base);
        assert_eq!(
            UsernsRange::for_slot(base, 3).unwrap().base,
            base + 3 * USERNS_SIZE
        );
        // Every slot index the network allows (below 32768) fits.
        assert!(UsernsRange::for_slot(base, 32_767).is_ok());
        assert!(UsernsRange::for_slot(u32::MAX - USERNS_SIZE, 1).is_err());
    }

    #[test]
    fn mapping_is_one_extent_from_container_root() {
        let range = UsernsRange { base: 268_500_992 };
        assert_eq!(range.map_line(), "0 268500992 65536\n");
        assert_eq!(
            range.oci_mappings(),
            serde_json::json!([{"containerID": 0, "hostID": 268_500_992u32, "size": 65_536}])
        );
    }
}
