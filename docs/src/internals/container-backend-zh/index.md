# AgentENV 容器后端技术文档系列 · 第 0 篇：系列导读、架构全景与快速上手教程

欢迎阅读 **AgentENV 容器沙箱后端（Container Backend）** 系列技术文档与技术报告。本系列共由 **6 篇独立成章、层层递进的文档**组成，基于最新重构与全量验证通过后的代码实现整理而成，既可作为**从零部署、配置与调优容器沙箱的实战教程**，也可作为**深入研读系统源码、定制 CRIU 内存机制与复现实验基准的架构技术报告**。

---

## 1. 系列文档目录与阅读路线

| 篇目 | 文档链接 | 核心主题 | 适合读者 |
| --- | --- | --- | --- |
| **第 0 篇** | **本文档** | 系列导读、能力矩阵、5 分钟端到端上手教程、最新 21 模块代码版图 | 所有读者（推荐首读） |
| **第 1 篇** | [01-architecture-storage-and-lifecycle.md](./01-architecture-storage-and-lifecycle.md) | 多后端统一抽象、`ContainerNodeContext`、`SandboxStorage` 统一冻结事务、网络槽位复用与崩溃自愈 | 架构师、后端研发 |
| **第 2 篇** | [02-criu-shared-pages-and-chain-merge.md](./02-criu-shared-pages-and-chain-merge.md) | 定制 CRIU 4.3.1 物理页 COW 共享、`MADV_DONTNEED` 防护、`DumpLineage` 状态机与 `MergeScheduler` 自适应保根/换根合并 | 内核/运行时研发、性能优化工程师 |
| **第 3 篇** | [03-distributed-chain-and-fuse-lazy-fetch.md](./03-distributed-chain-and-fuse-lazy-fetch.md) | `chain` 内容寻址层、P2P Iroh Range 加速、页表热集采集与重映射、内置 FUSE 按需懒加载（`< 1%` 拉取即就绪） | 分布式存储与集群调度研发 |
| **第 4 篇** | [04-security-isolation-and-multi-tenancy.md](./04-security-isolation-and-multi-tenancy.md) | 非特权 UserNS + Idmapped Mounts、`openat2` 防软链逃逸、Seccomp/AppArmor、`DumpScope` 跨暂停多租户防侧信道教程 | 安全工程师、运维与平台负责人 |
| **第 5 篇** | [05-experimental-evaluation-and-benchmarks.md](./05-experimental-evaluation-and-benchmarks.md) | 三后端全生命周期与 PSS 对比、共享页受控消融、双节点 `chain`/`lazy`/`self-contained` 全绿评测、50 轮合并压测与缺陷复盘 | 研究人员、技术选型与评测人员 |

**推荐阅读路线**：
- **快速使用与运维落地路线**：`第 0 篇`（跑通全流程） → `第 4 篇`（配置生产级安全隔离与准入） → `第 5 篇`（参考容量规划与选型指标）。
- **源码研读与系统研究路线**：`第 0 篇`（掌握代码版图） → `第 1 篇`（理解底座与事务契约） → `第 2 篇` & `第 3 篇`（攻克 CRIU 共享页、换根合并、P2P 与 FUSE 懒加载核心机制） → `第 5 篇`（对照实验数据与测试脚本复现验证）。

---

## 2. 为什么引入容器后端？能力矩阵与边界

AgentENV 原生基于 Firecracker 微虚拟机提供有状态沙箱能力。引入 **OCI 容器后端**的核心目的，是在**不改变上层 E2B 兼容 API、零侵入 Firecracker 代码、不放弃底层 OverlayBD 分层块存储与持久化 Volume** 的前提下：
1. 让 AgentENV 能够在**无 `/dev/kvm` 硬件虚拟化的云主机、Kubernetes 工作节点或受控开发容器**中直接运行全功能有状态沙箱；
2. 利用宿主机共享页缓存与定制 CRIU 4.3.1 的 **`MAP_PRIVATE` 写时复制（COW）恢复**，在强化学习多分支树搜索（MCTS / Rollout）等单机高并发同源派生场景下，将多实例物理内存开销压缩至接近单份工作集。

### 2.1 双后端能力对齐表

| 功能特性 | Firecracker 后端 (`"firecracker"`) | Container 后端 (`"container"`) |
| --- | --- | --- |
| 冷启动、命令执行 (`envd`)、文件读写、端口代理 | 支持 | 支持 |
| 动态 Egress 网络规则与在线网络策略更新 | 支持 | 支持（共用 `NetworkSlot` iptables/DNS 代理） |
| OverlayBD 懒加载 Rootfs、持久化 Volume、Attached Drives | 支持 | 支持（共用 `uvm-ublk-daemon` 块设备栈） |
| 导出 Rootfs 为 OCI/OverlayBD 镜像 (`POST /sandboxes/{id}/images`) | 支持 | 支持（**跨后端状态迁移的唯一标准桥梁**） |
| 文件系统级 Fork (`"mode": "filesystem"`) | 支持 | 支持 |
| 持久化 Pause/Resume、Full Fork、内存快照与带步骤模板构建 | 支持 | 支持（需 `runc` / `crun` + CRIU；`runsc` 自动降级为仅冷启） |
| Dockerfile (BuildKit) 构建、`extraBootArgs`、MMDS `customExtensionParams` | 支持 | 不支持（显式返回 HTTP `400`） |

> [!IMPORTANT]
> **核心边界原则：内存快照不跨后端，文件系统镜像跨后端互通**  
> 内存快照与暂停状态包含强耦合于执行引擎的底层现场（Firecracker 为客户机物理内存与 KVM 设备寄存器；Container 为宿主机内核上的 CRIU 进程树镜像）。因此容器捕获的快照/模板只能在启用了容器后端且运行相同 OCI 运行时（如 `runc`）的节点上恢复；若需将容器内构建好的环境迁移到 Firecracker 运行（或反之），只需调用 `POST /sandboxes/{id}/images` 将其导出为镜像即可双向无缝冷启动。

---

## 3. 快速上手实战教程

下面演示如何从零编译定制 CRIU 4.3.1、启动一个纯容器（或双后端混合）AgentENV 节点，并通过 HTTP API 体验完整的**冷启动 → 挂载卷写入 → 捕获链式内存快照 → 共享页并发恢复 → 4 路原子 Full Fork → 跨后端导出镜像**闭环。

### 步骤 1：编译定制版 CRIU 4.3.1

容器后端在标准系统 CRIU 下即可工作（拷贝恢复模式），但若要开启**跨沙箱内存页 COW 共享（`shared_pages`）**、**后台自适应链合并（`merge-images`）**、**UserNS 跨槽位恢复（`userns-base`）**，或宿主机内核为 **Linux 6.16+**（旧版系统 CRIU < 4.3 在新内核上转储活动 Socket 会报 `EOPNOTSUPP`，服务端启动时会自动检测并打印 `WARN` 提示），请先使用仓库自带的构建脚本在隔离 Debian 容器中一键编译定制 CRIU 4.3.1：

```bash
# 在仓库根目录执行，产物输出至 /opt/aenv-criu/criu（自动携带上游与定制分支 GitID）
bash images/criu/build.sh /opt/aenv-criu

# 验证定制特性探针均输出 ok / supported
/opt/aenv-criu/criu --version
/opt/aenv-criu/criu check --share-pages
/opt/aenv-criu/criu check --feature merge_images_keep_root
```

### 步骤 2：编写节点配置文件 `container-node.toml`

基于 `config/default.toml` 创建配置。若当前机器没有 `/dev/kvm`，将 `enabled_backends` 设为 `["container"]` 即可免 KVM 启动；若有 `/dev/kvm`，可设为 `["firecracker", "container"]` 同时服务两种沙箱：

```toml
# 纯容器节点（无需 /dev/kvm）；混合节点可写 ["firecracker", "container"]
enabled_backends = ["container"]

[container]
runtime = "runc"                          # 可选 "runc" | "crun" | "runsc"
criu_path = "/opt/aenv-criu/criu"         # 指向步骤 1 编译的定制 CRIU 4.3.1
criu_network_lock = "skip"                # 省去每次 dump/restore 约 120ms 的 iptables 锁开销

# 开启跨沙箱物理内存页 COW 共享与非阻塞后台链合并
shared_pages = true
shared_pages_discard = "fail"             # Seccomp 拦截共享区间上的 MADV_DONTNEED，保护分配器
shared_pages_root_map = true              # 多层链恢复直接从 Root 层映射连续区间
dump_flatten_depth = 4                    # 链深达 4 层时后台异步触发 criu merge-images
dump_flatten_keep_root_max_pct = 25       # 上层脏页 < Root 25% 时保根合并，否则全量换根
dump_cache_mb = 4096                      # 节点解压快照页缓存容量上限 (MiB)
restore_concurrency = 4                   # 节点并发恢复门限

# 跨节点增量分发优化（多节点共享 OSS / NFS 仓库或开启 P2P 时推荐开启）
snapshot_dump_layout = "chain"            # 按内容寻址层增量存储进程快照链
dump_lazy_fetch = true                    # 通过内置 FUSE 按需拉取冷页并优先预取热集
```

启动服务端（rootful OCI 运行时与挂载命名空间要求服务端以 `root` 运行；非 root 误启时 `setup::check_container_runtime` 会立即 fail-fast 给出明确指引）：

```bash
make
sudo AENV_CONFIG_PATH=./container-node.toml ./target/debug/server
```

### 步骤 3：创建带持久化卷的容器沙箱并驻留有状态进程

```bash
export API="http://127.0.0.1:8080"
export KEY="$(sudo cat ~/.local/share/agentenv/secrets/api-key)"

# 1. 创建一个 256 MiB 的托管持久化卷
curl -s -X POST "$API/volumes" \
  -H "X-API-Key: $KEY" -H "Content-Type: application/json" \
  -d '{"name": "agent-workspace", "sizeMB": 256}'

# 2. 冷启动容器沙箱（显式指定 "backend": "container"）
SBX=$(curl -s -X POST "$API/sandboxes-cold" \
  -H "X-API-Key: $KEY" -H "Content-Type: application/json" \
  -d '{
    "image": "docker.io/library/python:3.12-slim",
    "backend": "container",
    "cpuCount": 2,
    "memoryMB": 1024,
    "timeout": 600,
    "volumeMounts": [{"name": "agent-workspace", "path": "/workspace"}]
  }' | jq -r .sandboxID)

# 3. 通过 aenv CLI 在容器内启动一个持有内存状态与卷文件的常驻后台进程
aenv exec "$SBX" -- sh -c '
  echo "step-0" > /workspace/progress.txt
  nohup python3 -c "
import time
state = bytearray(b\"AGENT_MEMORY_CONTEXT_\" * 100000)
while True:
    time.sleep(1)
" >/dev/null 2>&1 &
'
```

### 步骤 4：捕获增量内存快照、共享页恢复与单次 4 路原子 Full Fork

```bash
# 1. 活体捕获内存快照（源沙箱继续运行，内存、Rootfs 与 Volume 在同一冻结窗口封层）
SNAP=$(curl -s -X POST "$API/sandboxes/$SBX/snapshots" \
  -H "X-API-Key: $KEY" -H "Content-Type: application/json" \
  -d '{"name": "agent-ckpt-1", "dumpLayout": "chain"}' | jq -r .snapshotID)

# 2. 从快照恢复新沙箱（自动命中节点 DumpCache 并以 COW 方式共享物理内存页）
RESTORED=$(curl -s -X POST "$API/sandboxes" \
  -H "X-API-Key: $KEY" -H "Content-Type: application/json" \
  -d "{\"templateID\": \"$SNAP\", \"timeout\": 600}" | jq -r .sandboxID)

# 3. 对运行中的沙箱执行 4 路 Full Fork（自动克隆 4 份独立可写 Volume 与内存现场，适合 MCTS 并行探索）
curl -s -X POST "$API/sandboxes/$SBX/fork" \
  -H "X-API-Key: $KEY" -H "Content-Type: application/json" \
  -d '{"count": 4, "mode": "full"}' | jq .

# 4. 持久化暂停与恢复（释放全部容器进程、cgroup 与 ublk 设备，恢复时原进程与多租户隔离域原样回归）
curl -s -X POST "$API/sandboxes/$RESTORED/pause" -H "X-API-Key: $KEY"
curl -s -X POST "$API/sandboxes/$RESTORED/resume" \
  -H "X-API-Key: $KEY" -H "Content-Type: application/json" -d '{"timeout": 600}'
```

### 步骤 5：导出文件系统镜像实现跨后端迁移

```bash
# 从容器沙箱导出通用镜像（例如得到 "aenv/my-agent-env"）
curl -s -X POST "$API/sandboxes/$SBX/images" \
  -H "X-API-Key: $KEY" -H "Content-Type: application/json" \
  -d '{"name": "my-agent-env"}'

# 在拥有 KVM 的节点上直接用默认 Firecracker 后端冷启动该镜像
curl -s -X POST "$API/sandboxes-cold" \
  -H "X-API-Key: $KEY" -H "Content-Type: application/json" \
  -d '{"image": "aenv/my-agent-env", "backend": "firecracker", "timeout": 600}'
```

---

## 4. 全栈代码版图速查（最新 21 模块重构版）

经过模块化重构与类型硬化后，整个容器后端特性跨越 `177` 个文件（相对基线 `0359440` 共计 `+27,113 / -497` 行，早期 C0 验证原型已清理归档）。其中 `src/sandbox/container/` 目录划分为职责单一、零全局可变静态状态的 **21 个高内聚子模块**（总计 `11,707` 行 = **`9,113` 行核心生产代码** + **`2,594` 行内联单元测试**）：

```mermaid
graph LR
    subgraph Control["1. 接口与控制面"]
        A1["src/api/openapi.yml & sandbox.rs"]
        A2["src/cfg.rs & types/sandbox_backend.rs"]
        A3["services/gateway & scheduler (Go)"]
    end

    subgraph Core["2. 容器后端核心 (21 个子模块, 9,113 行生产代码)"]
        B1["caps.rs / mod.rs / bundle.rs / runtime.rs"]
        B2["fs.rs / storage.rs / layers.rs (存储与冻结事务)"]
        B3["dumps.rs / merge.rs / chain.rs / lineage.rs (COW 链与合并)"]
        B4["lazy.rs / hotset.rs (FUSE 懒加载与页表热集)"]
        B5["userns.rs / netns.rs / subpath.rs / guest.rs / logfile.rs"]
    end

    subgraph Infra["3. 共享底座与 P2P 分发适配"]
        C1["backend.rs & backend_registry.rs"]
        C2["orchestrator/service.rs (协调式 Fork)"]
        C3["snapshot/dump_layer.rs, resolver.rs & p2p.rs"]
    end

    Control --> Infra --> Core
```

- **接口、配置与准入层**：`src/api/openapi.yml`、`src/api/impls/sandbox.rs`、`src/types/sandbox_backend.rs`、`src/cfg.rs`、`src/setup/mod.rs`
- **多后端抽象与编排层**：`src/sandbox/backend.rs`、`src/sandbox/backend_registry.rs`、`src/orchestrator/service.rs`
- **容器后端 21 个核心子模块**：位于 `src/sandbox/container/`（完整职责清单见第 1 篇表 1.1）
- **快照分层、P2P 加速与跨节点解析**：`src/snapshot/dump_layer.rs`、`src/snapshot/types/manifest.rs`、`src/snapshot/p2p.rs`、`src/snapshot/store.rs`、`src/snapshot/resolver.rs`
- **Go 网关与调度器**：`services/gateway/internal/template_backend.go`、`services/scheduler/internal/filter.go`
- **定制 CRIU 与测试基准**：`images/criu/build.sh`、`scripts/tests/container-backend-*`、`scripts/benchmark/oci/run.py`

---

**下一篇阅读建议**：继续阅读 **[第 1 篇：统一底座与沙箱生命周期](./01-architecture-storage-and-lifecycle.md)**，深入了解 21 个子模块的组织结构、`ContainerNodeContext` 不可变节点上下文、`SandboxStorage` 统一冻结封层事务以及容器与微虚拟机共享存储/网络底座的设计细节。
