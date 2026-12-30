//! OCI bundle for a container sandbox: `config.json` plus the files it binds
//! into the container.
//!
//! Layout under the sandbox work directory:
//!
//! ```text
//! rootfs/            the OverlayBD rootfs device, mounted read-write
//! init.sh            one-time guest setup, bound at /.aenv-init
//! inittab            busybox init's table, bound at /etc/inittab
//! etc/{resolv.conf,hosts,hostname}
//! netns              the container's network namespace
//! config.json
//! ```
//!
//! The node shares a read-only tools mount across users of the same image.
//! A container in a user namespace also has `rootfs-id/`, `tools-id/` and
//! `drives-id/<n>`, idmapped clones of those mounts (see [`super::userns`]);
//! its `netns` is bound from the namespace the runtime made once it runs.

use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use super::userns::UsernsRange;
use crate::types::SandboxResources;

/// Container counterpart of the tools drive's `pivot-init`, run once by
/// busybox init before envd: no pivot_root and no kernel `ip=` arguments, as
/// the bundle provides rootfs, mounts, network and /etc files.
pub(super) const INIT_SCRIPT: &str = r#"#!/agentenv/bin/busybox sh
BB=/agentenv/bin/busybox
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export HOME=/root
$BB mkdir -p /usr/local/bin /usr/bin /bin /run/lock /tmp /var/log/agentenv/envd
$BB ln -sf /agentenv/envd /usr/local/bin/envd
[ -x /usr/bin/nice ] || $BB ln -sf /agentenv/bin/busybox /usr/bin/nice
[ -x /usr/bin/ionice ] || $BB ln -sf /agentenv/bin/busybox /usr/bin/ionice
[ -x /bin/sh ] || $BB ln -sf /agentenv/bin/busybox /bin/sh
if [ ! -e /etc/passwd ]; then
    shell=/bin/sh
    [ -x /bin/bash ] && shell=/bin/bash
    $BB mkdir -p /etc /root
    $BB printf 'root:x:0:0:root:/root:%s\n' "$shell" > /etc/passwd
fi
"#;

/// busybox init is PID 1: it reaps orphaned processes, which envd does not,
/// and restarts envd if it dies, as runsv does in the VM.
fn inittab(envd_port: u16) -> String {
    format!(
        "::sysinit:/agentenv/bin/busybox sh /.aenv-init\n\
         ::respawn:/agentenv/bin/busybox env GODEBUG=multipathtcp=0 /agentenv/envd -isnotfc -port {envd_port}\n"
    )
}

/// Docker's default capability set, without `CAP_NET_RAW`, `CAP_MKNOD` (the
/// bundle provides the device nodes) and `CAP_SETFCAP` (package scripts that
/// `setcap` fall back to setuid bits). `CAP_AUDIT_WRITE` stays: sudo refuses
/// to run when it cannot write its audit record.
const CAPABILITIES: &[&str] = &[
    "CAP_CHOWN",
    "CAP_DAC_OVERRIDE",
    "CAP_FSETID",
    "CAP_FOWNER",
    "CAP_SETGID",
    "CAP_SETUID",
    "CAP_SETPCAP",
    "CAP_NET_BIND_SERVICE",
    "CAP_SYS_CHROOT",
    "CAP_KILL",
    "CAP_AUDIT_WRITE",
];

const CPU_PERIOD_US: u64 = 100_000;

/// Syscalls that reach kernel surface a sandbox has no use for, refused with
/// EPERM. Docker's default profile refuses the same ones; everything else is
/// allowed. Most of these already fail without `CAP_SYS_ADMIN` and friends,
/// and the filter keeps it that way whatever the capability set becomes.
const DENIED_SYSCALLS: &[&str] = &[
    "acct",
    "add_key",
    "bpf",
    "clock_adjtime",
    "clock_settime",
    "create_module",
    "delete_module",
    "finit_module",
    "fsconfig",
    "fsmount",
    "fsopen",
    "fspick",
    "get_kernel_syms",
    "init_module",
    "ioperm",
    "iopl",
    "kcmp",
    "kexec_file_load",
    "kexec_load",
    "keyctl",
    "lookup_dcookie",
    "mount",
    "mount_setattr",
    "move_mount",
    "name_to_handle_at",
    "nfsservctl",
    "open_by_handle_at",
    "open_tree",
    "perf_event_open",
    "pivot_root",
    "process_vm_readv",
    "process_vm_writev",
    "query_module",
    "quotactl",
    "quotactl_fd",
    "reboot",
    "request_key",
    "setns",
    "settimeofday",
    "stime",
    "swapoff",
    "swapon",
    "sysfs",
    "_sysctl",
    "umount",
    "umount2",
    "unshare",
    "uselib",
    "userfaultfd",
    "ustat",
    "vm86",
    "vm86old",
];

/// `clone` flags that create namespaces, refused with EPERM.
const NAMESPACE_CLONE_FLAGS: &[u64] = &[
    0x0002_0000, // CLONE_NEWNS
    0x0200_0000, // CLONE_NEWCGROUP
    0x0400_0000, // CLONE_NEWUTS
    0x0800_0000, // CLONE_NEWIPC
    0x1000_0000, // CLONE_NEWUSER
    0x2000_0000, // CLONE_NEWPID
    0x4000_0000, // CLONE_NEWNET
];

/// io_uring reaches much of the kernel through one interface and is where
/// many recent privilege escalations were found. Reported missing, so
/// runtimes that probe for it fall back to plain syscalls.
const IO_URING_SYSCALLS: &[&str] = &["io_uring_setup", "io_uring_enter", "io_uring_register"];

/// Socket families a sandbox may open: unix, IPv4, IPv6, netlink (`ip`,
/// glibc's interface queries) and packet (which needs `CAP_NET_RAW`
/// anyway). The rest are rarely used protocol code with a history of bugs
/// (AF_ALG, AF_VSOCK, AF_TIPC, AF_RDS, ...), refused as unsupported: below
/// `FIRST_DENIED_FAMILY` one by one, from it on wholesale.
const DENIED_SOCKET_FAMILIES: &[u64] = &[3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 14, 15];
const FIRST_DENIED_FAMILY: u64 = 18;

const EPERM: u32 = 1;
const ENOSYS: u32 = 38;
const EAFNOSUPPORT: u32 = 97;

fn seccomp_architectures() -> &'static [&'static str] {
    if cfg!(target_arch = "aarch64") {
        &["SCMP_ARCH_AARCH64", "SCMP_ARCH_ARM"]
    } else {
        &["SCMP_ARCH_X86_64", "SCMP_ARCH_X86", "SCMP_ARCH_X32"]
    }
}

/// The sandbox's seccomp filter, for `linux.seccomp`.
pub(super) fn seccomp_profile() -> Value {
    let mut syscalls = vec![
        json!({"names": DENIED_SYSCALLS, "action": "SCMP_ACT_ERRNO", "errnoRet": EPERM}),
        // clone3 passes flags in memory, beyond a filter's reach. Report it
        // missing so libc falls back to clone, whose flags are checked below.
        json!({"names": ["clone3"], "action": "SCMP_ACT_ERRNO", "errnoRet": ENOSYS}),
        json!({"names": IO_URING_SYSCALLS, "action": "SCMP_ACT_ERRNO", "errnoRet": ENOSYS}),
    ];
    syscalls.extend(NAMESPACE_CLONE_FLAGS.iter().map(|flag| {
        json!({
            "names": ["clone"],
            "action": "SCMP_ACT_ERRNO",
            "errnoRet": EPERM,
            "args": [{"index": 0, "value": flag, "valueTwo": flag, "op": "SCMP_CMP_MASKED_EQ"}]
        })
    }));
    let socket_family = |value: u64, op: &str| {
        json!({
            "names": ["socket"],
            "action": "SCMP_ACT_ERRNO",
            "errnoRet": EAFNOSUPPORT,
            "args": [{"index": 0, "value": value, "op": op}]
        })
    };
    syscalls.extend(
        DENIED_SOCKET_FAMILIES
            .iter()
            .map(|&family| socket_family(family, "SCMP_CMP_EQ")),
    );
    syscalls.push(socket_family(FIRST_DENIED_FAMILY, "SCMP_CMP_GE"));
    json!({
        "defaultAction": "SCMP_ACT_ALLOW",
        "architectures": seccomp_architectures(),
        "syscalls": syscalls,
    })
}

/// A drive mounted on the host and bound into the container.
pub(super) struct DriveBind {
    pub source: std::path::PathBuf,
    pub destination: std::path::PathBuf,
    pub read_only: bool,
}

pub(super) struct BundleSpec<'a> {
    pub work_dir: &'a Path,
    pub tools_mount: &'a Path,
    pub hostname: &'a str,
    pub guest_ip: Ipv4Addr,
    pub nameservers: &'a [Ipv4Addr],
    pub resources: SandboxResources,
    pub pids_limit: u32,
    pub envd_port: u16,
    pub cgroups_path: &'a str,
    pub drives: &'a [DriveBind],
    /// Whether the bundle is for restoring a CRIU dump rather than a start.
    pub restore: bool,
    /// With these options, the restore maps the dump's pages copy-on-write
    /// instead of reading them (`share-pages`, a patched CRIU's option), and
    /// later dumps of the container build on that dump.
    pub share_pages: Option<&'a SharePages>,
    /// Whether to bind [`AUTH_DIR`] read-only at [`AUTH_MOUNT`]. Every new
    /// container has it; a restore has it when the dumped container did,
    /// since CRIU restores exactly the mounts it dumped.
    pub auth: bool,
    /// The container's user namespace mapping, if it has one (see
    /// [`super::userns`]). The runtime then creates the user and network
    /// namespaces, the root is the idmapped [`ROOTFS_IDMAP`], the tools
    /// come from [`TOOLS_IDMAP`], and a restore rebases the dumped mapping
    /// onto this one.
    pub userns: Option<UsernsRange>,
    /// The AppArmor profile the container's processes run under.
    pub apparmor_profile: Option<&'a str>,
    /// I/O limits, applied to each of `block_devices` (major, minor): the
    /// rootfs and the drives.
    pub io: IoLimits,
    pub block_devices: &'a [(u64, u64)],
    /// An LXCFS mount whose `proc/` files replace the host's in `/proc`.
    pub lxcfs_root: Option<&'a Path>,
    /// CRIU dumps this container without locking its network (AgentENV's CRIU
    /// fork and `container.criu_network_lock = "skip"`).
    pub network_lock_skip: bool,
}

/// A sandbox's I/O limits (`container.io_*`): 0 is unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct IoLimits {
    pub read_bps: u64,
    pub write_bps: u64,
    pub read_iops: u64,
    pub write_iops: u64,
    pub weight: Option<u16>,
}

impl IoLimits {
    pub fn from_config(config: &crate::cfg::ContainerConfig) -> Self {
        Self {
            read_bps: config.io_read_bps,
            write_bps: config.io_write_bps,
            read_iops: config.io_read_iops,
            write_iops: config.io_write_iops,
            weight: config.io_weight,
        }
    }

    /// `linux.resources.blockIO`, or `None` with no limit set.
    fn block_io(self, devices: &[(u64, u64)]) -> Option<Value> {
        let mut block_io = serde_json::Map::new();
        if let Some(weight) = self.weight {
            block_io.insert("weight".into(), json!(weight));
        }
        for (key, rate) in [
            ("throttleReadBpsDevice", self.read_bps),
            ("throttleWriteBpsDevice", self.write_bps),
            ("throttleReadIOPSDevice", self.read_iops),
            ("throttleWriteIOPSDevice", self.write_iops),
        ] {
            if rate > 0 && !devices.is_empty() {
                let limits: Vec<Value> = devices
                    .iter()
                    .map(|&(major, minor)| json!({"major": major, "minor": minor, "rate": rate}))
                    .collect();
                block_io.insert(key.into(), Value::Array(limits));
            }
        }
        (!block_io.is_empty()).then_some(Value::Object(block_io))
    }
}

/// The LXCFS files bound over the sandbox's `/proc`.
const LXCFS_PROC_FILES: &[&str] = &[
    "meminfo",
    "cpuinfo",
    "stat",
    "uptime",
    "loadavg",
    "diskstats",
    "swaps",
];

/// The idmapped clone of the rootfs mount a container in a user namespace
/// runs on; `rootfs` stays the server's.
pub(super) const ROOTFS_IDMAP: &str = "rootfs-id";
/// The idmapped clone of the tools mount, likewise.
pub(super) const TOOLS_IDMAP: &str = "tools-id";
/// Where the idmapped clones of drive binds go, one per drive.
pub(super) const DRIVES_IDMAP: &str = "drives-id";

/// Host directory, in the work directory, that the container sees at
/// [`AUTH_MOUNT`]: control files only the server writes.
pub(super) const AUTH_DIR: &str = "auth";
/// Where the container sees [`AUTH_DIR`].
pub(super) const AUTH_MOUNT: &str = "/run/agentenv";
/// The SHA-512 (hex) of the access token envd must accept from its next
/// `/init` even though it holds another one: a fork child's restored envd
/// still holds its parent's token. envd built with the tools image's
/// access-token-file patch reads it, as Firecracker's envd reads the hash
/// from MMDS.
pub(super) const ACCESS_TOKEN_HASH: &str = "access-token-hash";

/// CRIU options file a bundle names through the `org.criu.config`
/// annotation; runc reads it for the container's dumps and restores (crun
/// through `CRIU_CONFIG_FILE`). For a restore, connections saved by the
/// dump come back closed, and the processes go into this container's
/// cgroup rather than the one recorded in the dump.
///
/// With [`BundleSpec::network_lock_skip`], every bundle has one, so every
/// dump runs with `network-lock skip`; a restore takes the method from its
/// dump. A stock CRIU 4.1 crashes on that line over RPC (images/criu patch
/// 0003), which is why it needs the patched CRIU.
pub(super) const CRIU_CONFIG: &str = "criu.conf";

/// The CRIU option that dumps without locking the network.
const NETWORK_LOCK_SKIP: &str = "network-lock skip\n";

/// Overrides runc's hardcoded `-v4` CRIU debug verbosity over RPC.
/// CRIU declares `--verbosity` with `optional_argument`, so the config file
/// parser must receive an attached `=` form (`verbosity=1`) rather than a
/// space-separated argument (which getopt_long treats as a bare increment).
/// Level 1 (`LOG_ERROR`) eliminates multi-process `restore.log` lock contention
/// while preserving `Error (...)` diagnostics for `criu_errors()`.
const CRIU_VERBOSITY: &str = "verbosity=1\n";

/// The patched CRIU's options for a container whose memory maps its dump.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SharePages {
    /// Where CRIU records which processes' soft-dirty bits are against
    /// which dump (`share-stamp`), so later dumps write only what changed.
    pub stamp: PathBuf,
    /// `madvise(MADV_DONTNEED)` on mapped memory fails instead of reading
    /// the dump back (`share-pages-guard`).
    pub guard: bool,
    /// Only VMAs of at least this many pages are mapped
    /// (`share-pages-min-vma`); 0 maps any.
    pub min_vma_pages: u64,
    /// Runs the chain's root holds are mapped from it; off writes
    /// `no-share-root-map`, so only runs one image holds are mapped (an
    /// ablation).
    pub root_map: bool,
    /// Runs later dumps hold are mapped over the root's too
    /// (`share-upper-map`), instead of copied over it.
    pub upper_map: bool,
    /// Where the node keeps dumps (`share-images-root`): a later dump of
    /// the container writes memory mapped from images there as the
    /// anonymous memory it was.
    pub images_root: PathBuf,
}

fn criu_config(
    cgroups_path: &str,
    share_pages: Option<&SharePages>,
    userns: Option<UsernsRange>,
) -> String {
    let mut config = format!("tcp-close\ncgroup-root {cgroups_path}\n");
    if let Some(range) = userns {
        // The dump's mapping is its source's range; this container has its own.
        config.push_str(&format!("userns-base {}\n", range.base));
    }
    if let Some(share) = share_pages {
        config.push_str("share-pages\n");
        if share.guard {
            config.push_str("share-pages-guard\n");
        }
        if share.min_vma_pages > 0 {
            config.push_str(&format!("share-pages-min-vma {}\n", share.min_vma_pages));
        }
        if !share.root_map {
            config.push_str("no-share-root-map\n");
        }
        if share.upper_map {
            config.push_str("share-upper-map\n");
        }
        config.push_str(&format!(
            "share-images-root {}\nshare-stamp {}\n",
            share.images_root.display(),
            share.stamp.display()
        ));
    }
    config
}

/// The bundle's CRIU options file, if it needs one: a restore's options,
/// and `network-lock skip` for the dumps of any container.
fn criu_options(spec: &BundleSpec<'_>) -> Option<String> {
    let mut options = String::from(CRIU_VERBOSITY);
    if spec.restore {
        options.push_str(&criu_config(
            spec.cgroups_path,
            spec.share_pages,
            spec.userns,
        ));
    }
    if spec.network_lock_skip {
        options.push_str(NETWORK_LOCK_SKIP);
    }
    Some(options)
}

/// Writes `init.sh`, the /etc files and `config.json` into the work directory.
pub(super) fn write_bundle(spec: &BundleSpec<'_>) -> Result<()> {
    let dir = spec.work_dir;
    fs::create_dir_all(dir.join("etc")).context("create bundle etc directory")?;
    fs::write(dir.join("init.sh"), INIT_SCRIPT).context("write container init")?;
    fs::write(dir.join("inittab"), inittab(spec.envd_port)).context("write inittab")?;
    let resolv: String = spec
        .nameservers
        .iter()
        .map(|server| format!("nameserver {server}\n"))
        .collect();
    fs::write(dir.join("etc/resolv.conf"), resolv).context("write resolv.conf")?;
    fs::write(
        dir.join("etc/hosts"),
        format!(
            "127.0.0.1 localhost\n::1 localhost\n{} {}\n",
            spec.guest_ip, spec.hostname
        ),
    )
    .context("write hosts")?;
    fs::write(dir.join("etc/hostname"), format!("{}\n", spec.hostname))
        .context("write hostname")?;
    if let Some(options) = criu_options(spec) {
        fs::write(dir.join(CRIU_CONFIG), options).context("write CRIU config")?;
    }
    if spec.auth {
        fs::create_dir_all(dir.join(AUTH_DIR)).context("create auth directory")?;
    }
    let config = serde_json::to_vec_pretty(&oci_config(spec)).context("encode config.json")?;
    fs::write(dir.join("config.json"), config).context("write config.json")
}

fn bind(destination: &str, source: &Path, read_only: bool) -> Value {
    let mut options = vec!["rbind", "nosuid", "nodev"];
    if read_only {
        options.push("ro");
    }
    json!({"destination": destination, "type": "bind", "source": source, "options": options})
}

pub(super) fn oci_config(spec: &BundleSpec<'_>) -> Value {
    let dir = spec.work_dir;
    let drive_mounts: Vec<Value> = spec
        .drives
        .iter()
        .map(|drive| {
            bind(
                drive.destination.to_str().unwrap_or_default(),
                &drive.source,
                drive.read_only,
            )
        })
        .collect();
    let memory_bytes = u64::from(spec.resources.memory_mib) * 1024 * 1024;
    let cpu_quota = u64::from(spec.resources.cpu_count.max(1)) * CPU_PERIOD_US;
    let (rootfs, tools) = match spec.userns {
        Some(_) => (ROOTFS_IDMAP, dir.join(TOOLS_IDMAP)),
        None => ("rootfs", spec.tools_mount.to_path_buf()),
    };
    // In a user namespace the runtime makes the network namespace, owned by
    // it; the server attaches the veth once the container runs.
    let network = match spec.userns {
        Some(_) => json!({"type": "network"}),
        None => json!({"type": "network", "path": dir.join("netns")}),
    };
    let mut config = json!({
        "ociVersion": "1.0.2",
        "process": {
            "terminal": false,
            "user": {"uid": 0, "gid": 0},
            "args": ["/agentenv/bin/busybox", "init"],
            "env": [
                "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "HOME=/root",
            ],
            "cwd": "/",
            "capabilities": {
                "bounding": CAPABILITIES,
                "effective": CAPABILITIES,
                "permitted": CAPABILITIES,
            },
            "rlimits": [{"type": "RLIMIT_NOFILE", "hard": 1_048_576u64, "soft": 1_048_576u64}],
            "noNewPrivileges": true
        },
        "root": {"path": dir.join(rootfs), "readonly": false},
        "hostname": spec.hostname,
        "mounts": [
            {"destination": "/proc", "type": "proc", "source": "proc"},
            {"destination": "/dev", "type": "tmpfs", "source": "tmpfs",
             "options": ["nosuid", "strictatime", "mode=755", "size=65536k"]},
            {"destination": "/dev/pts", "type": "devpts", "source": "devpts",
             "options": ["nosuid", "noexec", "newinstance", "ptmxmode=0666", "mode=0620", "gid=5"]},
            {"destination": "/dev/shm", "type": "tmpfs", "source": "shm",
             "options": ["nosuid", "noexec", "nodev", "mode=1777", "size=65536k"]},
            {"destination": "/dev/mqueue", "type": "mqueue", "source": "mqueue",
             "options": ["nosuid", "noexec", "nodev"]},
            {"destination": "/sys", "type": "sysfs", "source": "sysfs",
             "options": ["nosuid", "noexec", "nodev", "ro"]},
            {"destination": "/sys/fs/cgroup", "type": "cgroup", "source": "cgroup",
             "options": ["nosuid", "noexec", "nodev", "relatime", "ro"]},
            {"destination": "/run", "type": "tmpfs", "source": "tmpfs",
             "options": ["nosuid", "nodev", "mode=755", "size=65536k"]},
            bind("/agentenv", &tools.join("agentenv"), true),
            bind("/.aenv-init", &dir.join("init.sh"), true),
            bind("/etc/inittab", &dir.join("inittab"), true),
            bind("/etc/resolv.conf", &dir.join("etc/resolv.conf"), true),
            bind("/etc/hosts", &dir.join("etc/hosts"), true),
            bind("/etc/hostname", &dir.join("etc/hostname"), true)
        ],
        "linux": {
            "cgroupsPath": spec.cgroups_path,
            "seccomp": seccomp_profile(),
            "resources": {
                "memory": {"limit": memory_bytes, "swap": memory_bytes},
                "cpu": {"quota": cpu_quota, "period": CPU_PERIOD_US},
                "pids": {"limit": spec.pids_limit}
            },
            "namespaces": [
                {"type": "pid"}, {"type": "ipc"}, {"type": "uts"}, {"type": "mount"},
                {"type": "cgroup"},
                network
            ],
            "maskedPaths": [
                "/proc/acpi", "/proc/asound", "/proc/kcore", "/proc/keys",
                "/proc/latency_stats", "/proc/timer_list", "/proc/timer_stats",
                "/proc/sched_debug", "/sys/firmware", "/sys/devices/virtual/powercap",
                "/proc/scsi"
            ],
            "readonlyPaths": [
                "/proc/bus", "/proc/fs", "/proc/irq", "/proc/sys", "/proc/sysrq-trigger"
            ]
        }
    });
    let mounts = config["mounts"].as_array_mut().expect("mounts is an array");
    if spec.auth {
        mounts.push(bind(AUTH_MOUNT, &dir.join(AUTH_DIR), true));
    }
    mounts.extend(drive_mounts);
    if let Some(root) = spec.lxcfs_root {
        for file in LXCFS_PROC_FILES {
            let source = root.join("proc").join(file);
            if source.is_file() {
                mounts.push(bind(&format!("/proc/{file}"), &source, true));
            }
        }
    }
    if let Some(profile) = spec.apparmor_profile {
        config["process"]["apparmorProfile"] = json!(profile);
    }
    if let Some(block_io) = spec.io.block_io(spec.block_devices) {
        config["linux"]["resources"]["blockIO"] = block_io;
    }
    if let Some(range) = spec.userns {
        let linux = &mut config["linux"];
        linux["namespaces"]
            .as_array_mut()
            .expect("namespaces is an array")
            .push(json!({"type": "user"}));
        linux["uidMappings"] = range.oci_mappings();
        linux["gidMappings"] = range.oci_mappings();
    }
    if criu_options(spec).is_some() {
        config["annotations"] = json!({"org.criu.config": dir.join(CRIU_CONFIG)});
    }
    config
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMESERVERS: &[Ipv4Addr] = &[Ipv4Addr::new(10, 0, 0, 53)];

    fn spec(dir: &Path) -> BundleSpec<'_> {
        BundleSpec {
            work_dir: dir,
            tools_mount: Path::new("/shared-tools/v1"),
            hostname: "instance",
            guest_ip: Ipv4Addr::new(169, 254, 0, 21),
            nameservers: NAMESERVERS,
            resources: SandboxResources {
                cpu_count: 2,
                memory_mib: 512,
                disk_size_mib: 0,
            },
            pids_limit: 4096,
            envd_port: 49983,
            cgroups_path: "/aenv-container/aenv-x",
            drives: DRIVES,
            restore: false,
            share_pages: None,
            auth: true,
            userns: None,
            apparmor_profile: None,
            io: IoLimits::default(),
            block_devices: &[],
            lxcfs_root: None,
            network_lock_skip: false,
        }
    }

    #[test]
    fn network_lock_skip_names_a_criu_config_in_every_bundle() -> Result<()> {
        let temp = tempfile::tempdir()?;
        write_bundle(&BundleSpec {
            network_lock_skip: true,
            ..spec(temp.path())
        })?;
        assert_eq!(
            fs::read_to_string(temp.path().join(CRIU_CONFIG))?,
            "verbosity=1\nnetwork-lock skip\n"
        );
        let config: Value = serde_json::from_slice(&fs::read(temp.path().join("config.json"))?)?;
        assert_eq!(
            config["annotations"]["org.criu.config"],
            temp.path().join(CRIU_CONFIG).display().to_string()
        );

        let temp = tempfile::tempdir()?;
        write_bundle(&BundleSpec {
            restore: true,
            network_lock_skip: true,
            ..spec(temp.path())
        })?;
        assert_eq!(
            fs::read_to_string(temp.path().join(CRIU_CONFIG))?,
            "verbosity=1\ntcp-close\ncgroup-root /aenv-container/aenv-x\nnetwork-lock skip\n"
        );
        Ok(())
    }

    #[test]
    fn io_limits_apply_to_every_device_and_only_when_set() {
        let dir = Path::new("/work/sb");
        assert!(oci_config(&spec(dir))["linux"]["resources"]
            .get("blockIO")
            .is_none());
        let devices = [(259, 3), (259, 7)];
        let config = oci_config(&BundleSpec {
            io: IoLimits {
                write_bps: 20 << 20,
                read_iops: 500,
                weight: Some(100),
                ..IoLimits::default()
            },
            block_devices: &devices,
            ..spec(dir)
        });
        let block_io = &config["linux"]["resources"]["blockIO"];
        assert_eq!(block_io["weight"], 100);
        assert_eq!(
            block_io["throttleWriteBpsDevice"],
            json!([
                {"major": 259, "minor": 3, "rate": 20u64 << 20},
                {"major": 259, "minor": 7, "rate": 20u64 << 20}
            ])
        );
        assert_eq!(block_io["throttleReadIOPSDevice"][1]["rate"], 500);
        assert!(block_io.get("throttleReadBpsDevice").is_none());
    }

    #[test]
    fn lxcfs_files_that_exist_are_bound_over_proc() -> Result<()> {
        let lxcfs = tempfile::tempdir()?;
        fs::create_dir(lxcfs.path().join("proc"))?;
        for file in ["meminfo", "uptime"] {
            fs::write(lxcfs.path().join("proc").join(file), "")?;
        }
        let config = oci_config(&BundleSpec {
            lxcfs_root: Some(lxcfs.path()),
            ..spec(Path::new("/work/sb"))
        });
        let bound: Vec<_> = config["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["destination"].as_str().unwrap().starts_with("/proc/"))
            .map(|m| m["destination"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(bound, ["/proc/meminfo", "/proc/uptime"]);
        Ok(())
    }

    #[test]
    fn an_apparmor_profile_is_named_only_when_configured() {
        let dir = Path::new("/work/sb");
        assert!(oci_config(&spec(dir))["process"]
            .get("apparmorProfile")
            .is_none());
        let config = oci_config(&BundleSpec {
            apparmor_profile: Some("aenv-container"),
            ..spec(dir)
        });
        assert_eq!(config["process"]["apparmorProfile"], "aenv-container");
    }

    #[test]
    fn a_user_namespace_maps_ids_and_runs_on_the_idmapped_mounts() -> Result<()> {
        let range = UsernsRange { base: 268_500_992 };
        let config = oci_config(&BundleSpec {
            userns: Some(range),
            ..spec(Path::new("/work/sb"))
        });
        assert_eq!(config["root"]["path"], "/work/sb/rootfs-id");
        let namespaces = config["linux"]["namespaces"].as_array().unwrap();
        assert!(namespaces.contains(&json!({"type": "user"})));
        // The runtime makes the netns, so that the user namespace owns it.
        assert!(namespaces.contains(&json!({"type": "network"})));
        let mapping = json!([{"containerID": 0, "hostID": 268_500_992u32, "size": 65_536}]);
        assert_eq!(config["linux"]["uidMappings"], mapping);
        assert_eq!(config["linux"]["gidMappings"], mapping);
        let tools = config["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["destination"] == "/agentenv")
            .unwrap();
        assert_eq!(tools["source"], "/work/sb/tools-id/agentenv");

        let temp = tempfile::tempdir()?;
        write_bundle(&BundleSpec {
            restore: true,
            userns: Some(range),
            ..spec(temp.path())
        })?;
        assert_eq!(
            fs::read_to_string(temp.path().join(CRIU_CONFIG))?,
            "verbosity=1\ntcp-close\ncgroup-root /aenv-container/aenv-x\nuserns-base 268500992\n"
        );
        Ok(())
    }

    static DRIVES: &[DriveBind] = &[];

    #[test]
    fn auth_directory_is_bound_read_only_only_when_asked() {
        let find = |config: &Value| {
            config["mounts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["destination"] == AUTH_MOUNT)
                .cloned()
        };
        let mut spec = spec(Path::new("/work/sb"));
        let auth = find(&oci_config(&spec)).unwrap();
        assert_eq!(auth["source"], "/work/sb/auth");
        assert!(auth["options"].as_array().unwrap().contains(&json!("ro")));
        // A restore of a container dumped without it must not add it.
        spec.restore = true;
        spec.auth = false;
        assert!(find(&oci_config(&spec)).is_none());
    }

    #[test]
    fn drives_are_bound_after_the_base_mounts() {
        let drives = [DriveBind {
            source: "/work/sb/drives/data/sub".into(),
            destination: "/data".into(),
            read_only: true,
        }];
        let mut spec = spec(Path::new("/work/sb"));
        spec.drives = &drives;
        let config = oci_config(&spec);
        let mounts = config["mounts"].as_array().unwrap();
        let last = mounts.last().unwrap();
        assert_eq!(last["destination"], "/data");
        assert_eq!(last["source"], "/work/sb/drives/data/sub");
        assert!(last["options"].as_array().unwrap().contains(&json!("ro")));
    }

    #[test]
    fn config_maps_resources_namespaces_and_tools() {
        let dir = Path::new("/work/sb");
        let config = oci_config(&spec(dir));
        assert_eq!(config["root"]["path"], "/work/sb/rootfs");
        let resources = &config["linux"]["resources"];
        assert_eq!(resources["memory"]["limit"], 512u64 * 1024 * 1024);
        assert_eq!(resources["cpu"]["quota"], 200_000u64);
        assert_eq!(resources["pids"]["limit"], 4096);
        let netns = config["linux"]["namespaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|ns| ns["type"] == "network")
            .unwrap();
        assert_eq!(netns["path"], "/work/sb/netns");
        let tools = config["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["destination"] == "/agentenv")
            .unwrap();
        assert_eq!(tools["source"], "/shared-tools/v1/agentenv");
        assert!(tools["options"].as_array().unwrap().contains(&json!("ro")));
        let caps = config["process"]["capabilities"]["bounding"]
            .as_array()
            .unwrap();
        for cap in ["CAP_NET_RAW", "CAP_SYS_ADMIN", "CAP_MKNOD", "CAP_SETFCAP"] {
            assert!(!caps.contains(&json!(cap)), "{cap} must not be granted");
        }
        let seccomp = &config["linux"]["seccomp"];
        assert_eq!(seccomp["defaultAction"], "SCMP_ACT_ALLOW");
        let rules = seccomp["syscalls"].as_array().unwrap();
        let denied = |name: &str| {
            rules.iter().any(|rule| {
                rule["names"].as_array().unwrap().contains(&json!(name)) && rule["args"].is_null()
            })
        };
        for name in ["unshare", "mount", "bpf", "keyctl", "setns", "userfaultfd"] {
            assert!(denied(name), "{name} must be refused");
        }
        let clone3 = rules
            .iter()
            .find(|rule| rule["names"] == json!(["clone3"]))
            .unwrap();
        assert_eq!(clone3["errnoRet"], 38);
        let clone_rules: Vec<_> = rules
            .iter()
            .filter(|rule| rule["names"] == json!(["clone"]))
            .collect();
        assert_eq!(clone_rules.len(), 7);
        assert!(clone_rules
            .iter()
            .all(|rule| rule["args"][0]["op"] == "SCMP_CMP_MASKED_EQ"));
        let io_uring = rules
            .iter()
            .find(|rule| {
                rule["names"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("io_uring_setup"))
            })
            .unwrap();
        assert_eq!(io_uring["errnoRet"], 38);
        assert!(io_uring["args"].is_null());
        // A family is refused when some socket rule matches it.
        let socket_refused = |family: u64| {
            rules
                .iter()
                .filter(|rule| rule["names"] == json!(["socket"]))
                .any(|rule| {
                    let arg = &rule["args"][0];
                    let value = arg["value"].as_u64().unwrap();
                    match arg["op"].as_str().unwrap() {
                        "SCMP_CMP_EQ" => family == value,
                        "SCMP_CMP_GE" => family >= value,
                        op => panic!("unexpected op {op}"),
                    }
                })
        };
        for allowed in [1, 2, 10, 16, 17] {
            assert!(!socket_refused(allowed), "family {allowed} must be allowed");
        }
        for denied in [3, 9, 15, 21, 30, 38, 40, 44, 45, 255] {
            assert!(socket_refused(denied), "family {denied} must be refused");
        }
        assert_eq!(
            config["process"]["args"],
            json!(["/agentenv/bin/busybox", "init"])
        );
        let run_mount = config["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["destination"] == "/run")
            .unwrap();
        assert!(
            run_mount["options"]
                .as_array()
                .unwrap()
                .contains(&json!("size=65536k")),
            "/run tmpfs must have an explicit size bound"
        );
        let masked = config["linux"]["maskedPaths"].as_array().unwrap();
        assert!(masked.contains(&json!("/sys/devices/virtual/powercap")));
    }

    #[test]
    fn writes_bundle_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        write_bundle(&spec(temp.path()))?;
        assert!(fs::read_to_string(temp.path().join("init.sh"))?.contains("/etc/passwd"));
        let inittab = fs::read_to_string(temp.path().join("inittab"))?;
        assert!(inittab.contains("::sysinit:/agentenv/bin/busybox sh /.aenv-init"));
        assert!(inittab.contains("/agentenv/envd -isnotfc -port 49983"));
        assert_eq!(
            fs::read_to_string(temp.path().join("etc/resolv.conf"))?,
            "nameserver 10.0.0.53\n"
        );
        assert!(
            fs::read_to_string(temp.path().join("etc/hosts"))?.contains("169.254.0.21 instance")
        );
        let config: Value = serde_json::from_slice(&fs::read(temp.path().join("config.json"))?)?;
        assert_eq!(config["hostname"], "instance");
        assert_eq!(
            config["annotations"]["org.criu.config"],
            temp.path().join(CRIU_CONFIG).display().to_string()
        );
        assert_eq!(
            fs::read_to_string(temp.path().join(CRIU_CONFIG))?,
            "verbosity=1\n"
        );
        assert!(temp.path().join(AUTH_DIR).is_dir());
        Ok(())
    }

    #[test]
    fn a_restore_bundle_names_its_criu_options() -> Result<()> {
        let temp = tempfile::tempdir()?;
        write_bundle(&BundleSpec {
            restore: true,
            ..spec(temp.path())
        })?;
        assert_eq!(
            fs::read_to_string(temp.path().join(CRIU_CONFIG))?,
            "verbosity=1\ntcp-close\ncgroup-root /aenv-container/aenv-x\n"
        );
        let share = SharePages {
            stamp: PathBuf::from("/w/criu-share.stamp"),
            guard: true,
            min_vma_pages: 256,
            root_map: true,
            upper_map: true,
            images_root: PathBuf::from("/home/container"),
        };
        write_bundle(&BundleSpec {
            restore: true,
            share_pages: Some(&share),
            ..spec(temp.path())
        })?;
        assert_eq!(
            fs::read_to_string(temp.path().join(CRIU_CONFIG))?,
            "verbosity=1\ntcp-close\ncgroup-root /aenv-container/aenv-x\nshare-pages\nshare-pages-guard\n\
             share-pages-min-vma 256\nshare-upper-map\nshare-images-root /home/container\n\
             share-stamp /w/criu-share.stamp\n"
        );
        write_bundle(&BundleSpec {
            restore: true,
            share_pages: Some(&SharePages {
                guard: false,
                min_vma_pages: 0,
                root_map: false,
                upper_map: false,
                ..share.clone()
            }),
            ..spec(temp.path())
        })?;
        assert_eq!(
            fs::read_to_string(temp.path().join(CRIU_CONFIG))?,
            "verbosity=1\ntcp-close\ncgroup-root /aenv-container/aenv-x\nshare-pages\nno-share-root-map\n\
             share-images-root /home/container\nshare-stamp /w/criu-share.stamp\n"
        );
        let config: Value = serde_json::from_slice(&fs::read(temp.path().join("config.json"))?)?;
        assert_eq!(
            config["annotations"]["org.criu.config"],
            temp.path().join(CRIU_CONFIG).display().to_string()
        );
        Ok(())
    }
}
