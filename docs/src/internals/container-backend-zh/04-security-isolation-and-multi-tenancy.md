# AgentENV 容器后端技术文档系列 · 第 4 篇：共享内核下的纵深安全隔离教程——UserNS、Idmapped Mounts、防逃逸挂载与多租户防侧信道

> **系列导航**：[第 0 篇：导读与快速上手](./index.md) | [第 1 篇：统一底座与生命周期](./01-architecture-storage-and-lifecycle.md) | [第 2 篇：CRIU 共享页与链合并](./02-criu-shared-pages-and-chain-merge.md) | [第 3 篇：分层快照与 FUSE 懒加载](./03-distributed-chain-and-fuse-lazy-fetch.md) | **第 4 篇（当前）** | [第 5 篇：实验评估报告](./05-experimental-evaluation-and-benchmarks.md)

容器沙箱与微虚拟机的本质区别在于**容器与宿主机共享同一个 Linux 内核**：任何从容器内可达的宿主机内核提权漏洞，理论上都可能波及整个节点。因此，生产部署容器后端必须坚持两个基本原则：
1. **明确信任边界**：面向完全不可信的公网任意代码使用 Firecracker（`isolation = "vm"`）；将容器后端用于同一信任域（如自研强化学习采样、内部研发智能体）或经过显式准入标签认证的工作负载；
2. **在共享内核之上叠加多层正交防线**：即便容器内运行的是恶意或失控代码，也要最大程度裁剪其可见的内核系统调用面、消除其在宿主机上的 `uid 0` 身份、封死文件系统软链逃逸与多租户页缓存侧信道。

本篇既是安全架构报告，也是**生产级容器沙箱安全加固的配置教程**。

---

## 1. 第一道防线：请求级 `isolation` 契约、`trusted_label` 准入与启动期快速失败

### 1.1 API 入口双重门禁
在混合集群中，如何防止一个本该跑在微虚拟机里的不可信请求误落到共享内核的容器节点上？AgentENV 在 API 入口层（`src/types/sandbox_backend.rs` 与 `src/api/impls/sandbox.rs`）提供了双重门禁：

- **调用方显式声明 `isolation`**：
  - 请求体可携带 `"isolation": "vm"` 或 `"isolation": "container"`；
  - 若省略 `backend`，`isolation` 会自动推导出对应后端（`"vm"` → `"firecracker"`，`"container"` → `"container"`）；
  - 若请求 `"isolation": "vm"` 却试图启动一个由容器捕获的快照/模板，API 在拉取任何数据前立即拒绝并返回 HTTP `400`（`reason: "isolation_conflict"`）。
- **节点侧强制准入标签 `container.trusted_label`**：
  - 在节点配置中设置 `trusted_label = "trusted"` 后，**任何未在请求 `metadata` 中显式携带 `"trusted": "true"` 的冷启动或快照恢复请求，一律被容器后端拒绝**（HTTP `400`，`reason: "container_not_admitted"`），而同节点上的 Firecracker 后端则不受影响。

### 1.2 启动期安全前提快速失败（`setup::check_container_runtime`）
为防止配置了安全策略却因宿主机环境缺失而“静默裸奔”，服务端在创建任何守护进程或网络资源前，由 `src/setup/mod.rs` 的 `check_container_runtime()` 执行三项硬性预检：
1. **Root 权限与工具链校验**：验证 `euid == 0` 且 OCI 运行时（`runc`/`crun`）、`nsenter`、`ip` 均就绪（非 root 启动在下载资产前即刻快速报错退出，零残留进程）；
2. **UserNS 父路径可达性校验**：开启 `user_namespace = true` 时，逐级校验 `home_path` 祖先目录具备 `o+x` 搜索位，确保映射后的非特权容器 root 能够定位其 OCI bundle；
3. **AppArmor 策略激活校验**：配置 `apparmor_profile` 时，主动检查内核 `/sys/module/apparmor/parameters/enabled` 与已加载的 `profiles` 列表——若宿主机未开启 AppArmor 或对应策略未加载，**拒绝启动服务**，杜绝 `runc` 在无 AppArmor 主机上静默忽略策略使沙箱无约束运行。

---

## 2. 第二道防线：按槽位隔离的非特权 UserNS + Idmapped Mounts

在未开启 User Namespace 的传统 rootful 容器中，容器内的 `root` 就是宿主机上真正的 `uid 0`——一旦进程突破了挂载或 PID 命名空间，立即拥有宿主机的最高控制权。而传统开启 UserNS 的方案又面临两大痛点：
1. 所有容器共用同一套映射（如 `0 -> 100000`），导致容器 A 与容器 B 在宿主机内核中属于同一个 UID，可互相发送信号或构成跨容器干扰；
2. 容器内 `root` 写入的文件在磁盘上实际存为 `uid 100000`，一旦把这块 Volume 或导出的镜像挂载到未开 UserNS 的节点或 Firecracker 微虚拟机上，文件属主全部错乱！

AgentENV 在 `src/sandbox/container/userns.rs` 中通过 **“按网络槽位切分独立 UID 段 + Linux 内核 Idmapped Mounts + 定制 CRIU `--userns-base`”** 完美消除了上述所有痛点：

```mermaid
flowchart LR
    subgraph SandboxA["沙箱 A (租用 Slot #1)"]
        PA["容器内 root (uid 0)"]
    end
    subgraph SandboxB["沙箱 B (租用 Slot #2)"]
        PB["容器内 root (uid 0)"]
    end

    PA -->|"UserNS 映射"| HA["宿主机非特权 UID 268500992..268566527"]
    PB -->|"UserNS 映射"| HB["宿主机非特权 UID 268566528..268632063"]

    HA -->|"VFS Idmapped Mount 反向映射 (mount_setattr MOUNT_ATTR_IDMAP)"| Disk["OverlayBD Rootfs / Volume 块设备 (落盘属主仍为 uid 0)"]
    HB -->|"VFS Idmapped Mount 反向映射"| Disk
```

### 2.1 工作原理与跨槽位 CRIU 恢复
1. **每沙箱独占 65,536 个非特权主机 ID**：每个运行中的沙箱必然独占一个 `NetworkSlot`（槽位编号 `index >= 1`）。`UsernsRange::for_slot()` 为其分配起点为 `userns_base + index * 65536`（默认基数 `268435456`，即 `0x10000000`，远高于宿主机常规系统账号）、长度为 `65536` 的专属 UID/GID 区间。同一节点上任意两个沙箱在宿主机内核中的 UID 集合**完全不相交**。
2. **零拷贝 Idmapped Mounts 保持磁盘 `uid 0` 纯净**：在 `runc` 启动前，`userns::idmap_clone()`（由 `src/sandbox/container/storage.rs` 统一编排）调用 Linux `open_tree(OPEN_TREE_CLONE)` 为 `rootfs`、只读 `tools` 及每一个数据卷克隆出独立挂载描述符，并通过 `mount_setattr(MOUNT_ATTR_IDMAP)` 附加与该沙箱 UserNS 对称的反向映射表。容器内以 `root (uid 0)` 创建文件时，VFS 自动将其转换回底层 ext4 上的 `uid 0` 落盘——**无需任何 `chown`，镜像与数据卷在 UserNS 容器、普通容器和 Firecracker 微虚拟机之间 100% 原生互通**。
3. **定制 CRIU `--userns-base` 跨槽位恢复**：假设快照在槽位 `#1`（主机基数 `268500992`）捕获，恢复时分配到了槽位 `#5`（主机基数 `268763136`）。`criu.conf` 自动写入 `userns-base 268763136`，定制 CRIU 在恢复 UserNS 与进程凭证时自动将镜像中的旧基数平移至新槽位基数。（附加收益：在无 `CAP_SYS_TIME` 的受限外层容器中运行 AgentENV 时，无 UserNS 恢复会因无法修改宿主机时间命名空间偏移而失败，而开启 UserNS 后可在子 UserNS 内顺利恢复 `timens`。）

---

## 3. 第三道防线：文件系统防软链逃逸与系统调用纵深裁剪

### 3.1 `openat2` 逐级安全解析：封死恶意卷 `subPath` 软链逃逸
持久化 Volume 和导出的镜像是**用户可写**的。攻击者可以在沙箱 1 中向卷内植入一个指向宿主机敏感目录的符号链接（例如 `ln -s /etc /data/escape`），随后在创建沙箱 2 时请求挂载该卷的 `"subPath": "escape"`。如果特权服务端在宿主机挂载命名空间直接拼接 `/mnt/vol/escape` 传给 `runc` 做 bind-mount，就会把宿主机的 `/etc` 直接暴露进沙箱 2！

为彻底消除此类 TOCTOU 与符号链接穿越漏洞，`src/sandbox/container/subpath.rs` 摒弃了任何字符串路径拼接：
- 使用 Linux `openat2()` 系统调用，强制开启 `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS | RESOLVE_NO_XDEV` 标志，从卷根目录描述符开始**逐级组件打开 `O_PATH` 文件描述符**；
- 任何中间目录或末尾目标只要遇到符号链接（无论绝对还是相对）、`..` 越界或跨挂载点，内核立即返回 `ELOOP` / `EXDEV` 并拒绝启动；
- 验证通过后，直接通过 `/proc/self/fd/<fd>` 将已钉住的内核对象 bind-mount 到安全暂存点再交给运行时，攻击者绝无在检查后掉包路径的窗口。

### 3.2 Capabilities、Seccomp BPF、AppArmor、LXCFS 与 I/O 限流
在 `src/sandbox/container/bundle.rs` 中，每个容器默认施加以下内核级约束：

| 防护层 | 具体拦截与限制策略 | 设计考量 |
| --- | --- | --- |
| **Capabilities & `no_new_privs`** | 在 Docker 默认集基础上额外剥离 `CAP_NET_RAW`（禁伪造原始报文/ARP 欺骗）、`CAP_MKNOD`（禁自建块/字符设备节点）、`CAP_SETFCAP`，并开启 `noNewPrivileges = true` | 即使容器内未开 UserNS，也无法构造原始套接字或通过 setuid 二进制提权 |
| **Seccomp 系统调用白名单/黑名单** | 1. 对 `mount`/`umount2`、`pivot_root`、`unshare`/`setns`、`clone(CLONE_*NS)`、`bpf`、`keyctl`、`userfaultfd`、`perf_event_open`、`kexec_load`、`init_module`、`acct`、`swapon` 等高危内核攻击面直接返回 **`EPERM`**；<br>2. 对 `io_uring_setup`/`enter`/`register` 返回 **`ENOSYS`**；<br>3. 对 `socket()` 仅放行 `AF_UNIX`/`AF_INET`/`AF_INET6`/`AF_NETLINK`/`AF_PACKET`，彻底封禁 `AF_ALG`/`AF_VSOCK`/`AF_TIPC`/`AF_NFC` 等历史上内核漏洞高发的罕见协议族（返回 **`EAFNOSUPPORT`**） | `io_uring` 曾多次出现高危内核越界漏洞，返回 `ENOSYS` 可让 Node.js/libuv/Tokio 等运行时零报错自动回退至 `epoll`/线程池 |
| **AppArmor 强制访问控制** | 加载仓库提供的 `config/apparmor/aenv-container` 并配置 `apparmor_profile = "aenv-container"` | 在 VFS 路径层二次禁止挂载操作及对非自身 `/proc`、`/sys` 敏感内核参数的写入 |
| **cgroup v2 资源与块 I/O 限流** | 除 CPU 配额、`memory.max`、`pids.max` 外，自动解析容器挂载的 `rootfs` 与所有数据卷的底层 `ublkb*` `major:minor` 设备号，按 `io_read_bps`/`io_write_bps`/`io_read_iops`/`io_write_iops` 写入 `io.max` 及 `io.weight` | 防止单个异常沙箱跑满 NVMe 带宽拖慢同节点其他沙箱或后台链合并 |
| **LXCFS `/proc` 视图虚拟化** | 配置 `lxcfs_root = "/var/lib/lxcfs"` 后，自动把 `meminfo`/`cpuinfo`/`stat`/`uptime`/`loadavg`/`diskstats`/`swaps` 绑定进容器 `/proc` | 让容器内依赖 `/proc/cpuinfo` 决定编译/推理线程数的框架（如 PyTorch/OpenBLAS/JVM）读到沙箱真实配额而非整机核数 |

---

## 4. 第四道防线：强类型 `DumpScope` 多租户页缓存防侧信道与跨暂停持久化

当开启 `shared_pages = true`（甚至普通共享 `DumpCache`）时，如果租户 A 和租户 B 同时从同一个公共基础模板（例如官方 Python 模板）启动容器并映射宿主机上**同一个 `pages-1.img` inode**，恶意租户 A 可以通过计时缺页延迟或 `mincore()` 推断租户 B 访问了公共镜像中的哪些代码页或常量页（Page Cache 计时侧信道）。

为在多租户环境中安全启用共享页，容器后端提供了 **`container.dump_share_label`**，并在重构后以强类型 **`DumpScope`**（`src/sandbox/container/dumps.rs`）贯穿沙箱完整生命周期：
- **SHA-256 归一化强类型令牌（`t<16-hex>`）**：设置 `dump_share_label = "tenant"` 后，编排层提取请求的 `metadata["tenant"]`（未携带该键的请求归入独立的空标签默认域），`DumpScope::from_share_label()` 计算其 SHA-256 前 16 位十六进制生成固定格式 `t<16-hex>` 令牌，彻底避免原始元数据中的 `-`、`/` 或空白字符污染磁盘缓存目录名；
- **全链路缓存与后台合并隔离**：`dumps::scoped()` 将 `t<16-hex>-<key>` 前缀统一注入 `DumpCache` 解包目录键、FUSE `LazyStore` 挂载目录（`lazy/t<16-hex>-<digest>`）以及 `MergeScheduler` 后台链合并去重键；
- **跨 `Pause → Resume → Snapshot` 零越界持久化**：`SandboxProfile`（`src/sandbox/container/mod.rs`）在冷启动、快照恢复、Full Fork 子代和暂停恢复四条构造路径上强制要求显式传入 `dump_scope`，且 `ContainerPausedState`（`src/sandbox/container/paused.rs`） 将 `dump_scope` 持久化落盘（兼容旧版缺省反序列化）。即便沙箱经历了节点重启与 `Pause → Resume`，后续触发的二次快照缓存写入与后台链合并也严格锁定在原租户的 `DumpScope` 内，绝不会跨租户串流；
- **效果**：`team-alpha` 内部的数十个并发沙箱完全共享同一份物理内存页、FUSE 块缓存与后台合并成果；而 `team-beta` 则拥有完全独立的物理 inode 与页缓存副本，实现**租户内极致共享、租户间物理隔离**。

---

## 5. 生产环境安全加固配置模板（Checklist）

在生产节点启用容器后端时，推荐按以下步骤完成加固：

1. **在宿主机加载 AppArmor 策略与可选 LXCFS**：
   ```bash
   sudo apparmor_parser -r -W config/apparmor/aenv-container
   ```
2. **使用如下加固版 `[container]` 配置**：
   ```toml
   enabled_backends = ["firecracker", "container"]

   [container]
   runtime = "runc"                          # UserNS 模式当前由 runc 支持
   criu_path = "/opt/aenv-criu/criu"         # 定制 CRIU 4.3.1 (支持 --userns-base 与 --share-pages)

   # 1. 准入与多租户缓存域隔离
   trusted_label = "trusted"                 # 仅允许 metadata.trusted == "true" 的请求使用容器后端
   dump_share_label = "tenant"               # 按 metadata.tenant 派生 DumpScope (t<16-hex>) 隔离共享页与合并链

   # 2. 命名空间与 MAC 强制访问控制
   user_namespace = true                     # 每槽位独立 65536 非特权 UID + Idmapped Mounts
   userns_base = 268435456                   # 0x10000000
   apparmor_profile = "aenv-container"       # 启动期自动校验策略必须已加载
   # lxcfs_root = "/var/lib/lxcfs"           # 若宿主机运行了 LXCFS 可取消注释

   # 3. 单沙箱块设备 I/O 限流 (示例: 读 500 MiB/s, 写 200 MiB/s)
   io_read_bps = 524288000
   io_write_bps = 209715200
   io_weight = 100

   # 4. 共享内存页与非阻塞链合并
   shared_pages = true
   shared_pages_discard = "fail"             # 严禁在生产环境设为 "reread"
   ```

---

**下一篇阅读建议**：设计机制与安全防线已全部展开，它们在真实硬件负载下的延迟、物理内存节省比例、跨机 FUSE 懒加载按需拉取量以及极端故障注入下的表现究竟如何？请继续阅读收官篇 **[第 5 篇：实验评估与基准测试报告——性能、内存密度、消融分析与故障注入验证](./05-experimental-evaluation-and-benchmarks.md)**。
