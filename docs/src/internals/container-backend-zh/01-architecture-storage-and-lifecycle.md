# AgentENV 容器后端技术文档系列 · 第 1 篇：统一底座与沙箱生命周期——OverlayBD 存储、网络槽位复用与单冻结窗口捕获

> **系列导航**：[第 0 篇：导读与快速上手](./index.md) | **第 1 篇（当前）** | [第 2 篇：CRIU 共享页与链合并](./02-criu-shared-pages-and-chain-merge.md) | [第 3 篇：分层快照与 FUSE 懒加载](./03-distributed-chain-and-fuse-lazy-fetch.md) | [第 4 篇：纵深安全隔离教程](./04-security-isolation-and-multi-tenancy.md) | [第 5 篇：实验评估报告](./05-experimental-evaluation-and-benchmarks.md)

大多数同时支持“虚拟机”与“容器”的平台往往在底层维护两套完全割裂的技术栈：虚拟机走块设备与 TAP 网卡，容器走 OverlayFS 目录与 CNI 网桥，导致镜像缓存、持久化数据卷（Volume）和网络策略不得不重复建设两遍。

AgentENV 容器后端采取了**零侵入 Firecracker、全量共享底层存储与网络**的统一底座设计：**让 OCI 容器直接运行在与 Firecracker 完全相同的 OverlayBD/ublk 块设备与预热 `NetworkSlot` 之上**。本篇沿着最新重构后的 **21 个子模块源码**拆解这一底座架构及容器全生命周期实现。

---

## 1. 模块化架构与多后端调度体系

### 1.1 `src/sandbox/container/` 21 个核心子模块职责总览

为避免“上帝结构体”与跨模块隐藏全局静态变量，容器后端将状态按生命周期与职责严格切分为 **21 个无环依赖模块**（共 `11,707` 行 = `9,113` 行生产代码 + `2,594` 行内联单测）：

| 领域 | 模块文件 | 生产行数 | 单测行数 | 核心类型与职责 |
| --- | --- | ---: | ---: | --- |
| **节点能力与主状态机** | `caps.rs` | `316` | `26` | `ContainerNodeContext`、`ContainerPaths`、`ContainerNodeCaps`、`MergeCriu`：启动时一次性探测 CRIU/OCI 能力与 Linux 6.16+ 兼容性，消除进程级可变全局静态变量 |
| | `mod.rs` | `2,037` | `133` | `ContainerSandboxFactory`、`ContainerSandbox`、`SandboxProfile`、`StartMode`：实现 `SandboxBackend` 生命周期、并发启动编排与孤儿对账清理 |
| | `bundle.rs` | `598` | `379` | `BundleSpec`、`SharePages`：生成 OCI `config.json`、busybox `/init`、Seccomp/Capabilities/cgroup `io.max` 与 `criu.conf` |
| | `runtime.rs` | `478` | `111` | `OciRuntime`：封装 `runc` / `crun` / `runsc` CLI 协议、恢复 PID 文件快检与 CRIU 错误提取 |
| **块存储与冻结事务** | `storage.rs` | `728` | — | `SandboxStorage`、`AttachedDrive`、`FreezeTargets`：统一托管块设备、主机挂载、Idmap 克隆，以及收敛所有“冻结—封层—解冻—错误晋升”事务 |
| | `fs.rs` | `159` | `15` | `mount_ext4`（只读 `noload`）、`FIFREEZE`/`FITHAW` ioctl、`mountinfo` 转义解析与逆序目录卸载 `remove_work_dir` |
| | `layers.rs` | `94` | `38` | `LayerRefs` / `LayerHold`：本地已封层 OverlayBD 只读层的跨父子代与异步上传引用计数 |
| **COW 内存链与后台合并** | `dumps.rs` | `998` | `409` | `NodeRestores`、`DumpCache`、`DumpLease`、`DumpScope`、`OnceCell<Unpacked>`：恢复并发信号量、租户隔离解包缓存与懒加载层原子钉住 |
| | `merge.rs` | `242` | `267` | `MergeScheduler`、`flatten_chain`：有界后台 `criu merge-images [--keep-root]` 调度器（独立 `full_merge_gate`） |
| | `lineage.rs` | `342` | — | `DumpLineage`（单锁 `LineageState`）：原子托管 `restore_permit`、`mapped_dump` 与 `flat_parent`，驱动 `rebase` 与 `adopt_merge` |
| | `chain.rs` | `342` | `259` | `.parent` 硬链接物化、`assemble_onto` 嫁接、跨树软链重定位 `reaim_links` 与自适应保根/换根策略 `merge_kind` |
| **FUSE 懒加载与热集** | `lazy.rs` | `918` | `318` | `LazyStore` / `LazyLevel`：内置 FUSE 页镜像虚拟挂载、按需缺页合并拉取、三级优先级预取与优雅停机唤醒 |
| | `hotset.rs` | `309` | `137` | `collect` / `collect_virtual` / `remap`：扫描 `/proc/<pid>/pagemap` 提取热页区间，并支持换根后的虚拟页热集重映射 |
| **暂停、Fork 与打包** | `snapshot.rs` | `358` | `161` | CRIU 归档流式打包/解包（`zstd`/`lz4`/未压缩）与快照构建 |
| | `fork.rs` | `253` | `33` | `ContainerForkCapture`：单次冻结捕获后并发唤醒多个拥有独立身份与克隆卷的子沙箱 |
| | `paused.rs` | `153` | `107` | `ContainerPausedState`：持久化暂停态序列化（含 `DumpScope` 跨重启保留）与恢复后临时 Dump 释放 |
| **网络、隔离与遥测** | `netns.rs` | `187` | `33` | 容器独立 `netns` 与 `tap0 <-> eth0` veth pair 槽位接入 |
| | `userns.rs` | `182` | `27` | 按槽位分配非特权 65536 UID/GID 区间及 `OPEN_TREE_CLONE` Idmapped Mounts |
| | `subpath.rs` | `125` | `64` | `openat2(RESOLVE_BENEATH \| RESOLVE_NO_SYMLINKS)` 防软链逃逸子路径绑定 |
| | `guest.rs` | `193` | `28` | 主机侧直接读取容器 cgroup v2 CPU/内存统计与 `statvfs` 磁盘指标 |
| | `logfile.rs` | `101` | `49` | 容器标准输出异步泵取与 `8 MiB × 2` 双文件有界轮转 |

---

### 1.2 节点级不可变上下文（`ContainerNodeContext`）与多后端路由

1. **前置校验与能力固化**：
   - 服务端启动阶段，`setup::check_container_runtime`（`src/setup/mod.rs`）前置检查有效 UID 是否为 `root` 以及配置的 OCI 运行时二进制是否可执行，不满足时立即 fail-fast 报错退出，绝不等到首个用户请求才暴露环境缺失。
   - `ContainerNodeContext::from_config()`（`src/sandbox/container/caps.rs`）针对运行时实际调用的 CRIU 二进制一次性完成全部特性探针（`--share-pages`、`network_lock_rpc_config`、`merge_images`、`merge_images_keep_root` 及 Linux 6.16+ 内核版本交叉检查），封装进 `Arc<ContainerNodeContext>` 供工厂、所有运行实例和 `ContainerForkCapture` 共享，彻底消除了全局可变静态变量。
2. **类型化沙箱构造（`SandboxProfile` + `StartMode`）**：
   - 无论是冷启动、快照恢复、Full Fork 子代还是 Pause 恢复，统一通过必填的 `SandboxProfile`（明确携带 `user_namespace`、`auth_mount`、`shared_pages` 与强类型 `Option<DumpScope>`）和 `StartMode`（`ColdStart | Restore(Box<RestoreSpec>)`）一次性构造 `ContainerSandbox`，杜绝了多入口事后修补字段遗漏多租户隔离域的风险。
3. **单机 `BackendRegistry` 与集群 Gateway/Scheduler 协同**：
   - 单机内部由 `src/sandbox/backend_registry.rs` 按请求、快照 Manifest 或暂停记录的 `SandboxBackendKind` 分发；
   - 多节点混合集群中，节点心跳上报 `sandbox_backends`，Go Gateway 通过 `services/gateway/internal/template_backend.go` 缓存模板所属后端，Go Scheduler 在 `services/scheduler/internal/filter.go` 中精准过滤目标节点。

---

## 2. 统一存储引擎（`SandboxStorage`）与冻结事务模型

容器后端将单个沙箱的全部块设备、宿主机 ext4 挂载点、安全 `subPath` 绑定点、UserNS Idmap 克隆树以及本地封层引用统一收敛在 `SandboxStorage`（`src/sandbox/container/storage.rs`）中管理：

### 2.1 三项关键存储优化
1. **全局共享只读 `tools` 挂载池**：同一版本的 `tools` 镜像块设备在全节点仅挂载一次（只读 ext4 挂载强制附加 `"noload"` 参数，见 `src/sandbox/container/fs.rs`，防止只读挂载回放日志写坏多沙箱共享设备），空闲时保留 1 个常驻挂载消除高频 `mount/umount` 开销。
2. **干净 Rootfs 免空封层（`OverlaybdCapture::ReuseIfClean`）**：在多轮连续快照或 Fork 中，若容器仅改写了进程内存或独立 Volume 而未触碰 `rootfs`，冻结封层时直接复用上一次封层的 `image.json`，跳过生成空增量层与块设备换栈。
3. **跨代本地层引用计数（`LayerRefs` / `LayerHold`）**：活体封层产出的本地只读层存放在沙箱目录外的 `container/layers/`，按引用计数保活，确保父沙箱提前删除时子孙 Fork 实例与后台快照上传任务不受任何影响。

### 2.2 `FreezeTargets` 统一冻结—封层—解冻事务
容器生命周期中有 4 类不同粒度的捕获操作：仅导出 Rootfs 镜像（`RootfsOnly`）、删除前仅快照持久化卷（`VolumesOnly`）、活体快照/Full Fork（`VolumesAndRootfs`）以及持久化暂停（`AllWritableDrivesAndRootfs`）。

`SandboxStorage` 将它们统一为单一事务原语：
- 按 `FreezeTargets` 筛选目标可写挂载点 → 依次执行 `syncfs()` 与 `ioctl(FIFREEZE)` 并记入 `self.frozen` 栈 → 执行 OverlayBD 封层换栈 → 无论成功或失败均逆序执行 `ioctl(FITHAW)` 解冻；
- **确定性错误晋升（`capture_failure`）**：若封层失败但解冻成功，返回 `SandboxCaptureError::Recoverable`（源沙箱完好继续运行）；一旦解冻自身失败（文件系统仍处于冻结态无法安全恢复写入），自动晋升为 `SandboxCaptureError::Terminal` 交由 `Orchestrator` 强制清理。

---

## 3. 网络槽位桥接、并发冷启动与单冻结窗口协调捕获

### 3.1 `NetworkSlot` veth 零改造桥接与主机侧遥测
- **veth 原位对接 `tap0`**（`src/sandbox/container/netns.rs`）：纯容器节点在槽位预热池中跳过 TAP 创建，直接建立连接槽位命名空间 `tap0` 与容器命名空间 `eth0` 的 veth pair；混合节点则自动卸载槽位预置 TAP 并替换为同名 veth，100% 复用既有 iptables NAT、DNS 代理与动态 Egress 域名白名单。启用 UserNS 时通过 `late_link` 在 `runc create` 与 `runc start` 之间将网卡平滑注入容器自建的 `netns`。
- **`busybox init` PID 1 与主机侧 cgroup v2 遥测**（`src/sandbox/container/bundle.rs`、`src/sandbox/container/guest.rs`）：容器以静态 `busybox init` 作为 PID 1 负责回收孤儿僵尸进程并以 `respawn` 守护 `envd -isnotfc`；CPU、内存与磁盘指标直接由宿主机侧 `ContainerGuest` 从专属 cgroup v2 与 `statvfs` 读取，日志由 `LogFile` 以 `8 MiB × 2` 有界轮转落盘。

### 3.2 单冻结窗口协调捕获（内存与持久化卷同刻一致性）

```mermaid
sequenceDiagram
    participant O as Orchestrator
    participant C as ContainerSandbox
    participant RT as OCI Runtime / CRIU
    participant ST as SandboxStorage (storage.rs)
    participant VM as VolumeManager

    O->>C: 1. capture_fork() / snapshot_with()
    opt 无共享父链 且 匿名内存 >= pre_dump_min_mb (仅限活体 Snapshot/Fork)
        C->>RT: criu checkpoint --pre-dump (运行态预拷贝主体内存)
    end
    rect rgb(245, 245, 245)
        Note over C,ST: 单一原子冻结窗口 (实测 ~220-290 ms)
        C->>RT: runtime.pause() (cgroup freezer 冻结全部容器进程)
        C->>RT: runtime.checkpoint(--leave-running) (导出增量进程态 + 可选采集虚拟热页)
        C->>ST: freeze_and_seal(FreezeTargets::VolumesAndRootfs)
        Note over ST: syncfs -> FIFREEZE -> seal_volumes + restack_rootfs -> FITHAW
        C->>RT: runtime.resume() 恢复源容器运行
    end
    C-->>O: 返回捕获句柄 (持有 CRIU Dump + 同刻封层的 Rootfs/Volume 快照点)
    O->>VM: 2. 基于刚封层的同刻快照点为 N 个子代克隆独立可写 Volume
    O->>C: 3. 并发恢复 N 个子容器 (通过 SHA-512 access-token-hash 移交新身份)
```

### 3.3 `SIGKILL` 崩溃对账与零残留自愈
当服务端进程遭遇 `SIGKILL` 非正常终止并重启时，`ContainerSandboxFactory::reconcile()`（`src/sandbox/container/mod.rs`）会在对外提供服务前自动枚举并强制销毁所有遗留 `aenv-*` 容器，调用 `fs::remove_work_dir` 按 `netns → idmap 克隆 → subPath 绑定 → 数据卷 → rootfs/tools` 严格逆序解冻卸载，分离残留 FUSE 挂载并清空临时层与缓存目录，实现 **1 秒级零泄漏崩溃自愈**。

---

**下一篇阅读建议**：继续阅读 **[第 2 篇：高密度内存快照核心——定制 CRIU 4.3.1 共享页 COW、增量父链与自适应保根/换根后台合并](./02-criu-shared-pages-and-chain-merge.md)**，深入剖析 `DumpCache`、`DumpLineage` 与 `MergeScheduler` 如何协同实现零拷贝内存页共享与非阻塞链收敛。
