# AgentENV Docker 后端设计方案

状态：设计草案，2026 年 11 月 12 日。本文提出接口与行为变更，不代表已实现功能。

本方案是[可扩展运行后端整体设计](multi-backend-design.md)的 Docker 专用部分。公共 registry、可选能力、交互与恢复协议以整体设计为准；长期实施进度见[开发 TODO](multi-backend-todo.md)。

目标是在保留 Firecracker 现有行为的前提下，增加适合代码执行、仓库任务和评测的 Docker 后端。共同的命令、文件与代理接口继续复用；冻结、持久化暂停、文件系统保存、完整快照分别定义。首版交付标准 Docker Engine 上的基本执行与冻结能力，不承诺 Docker 内存快照、运行中 fork 或跨节点恢复。

## 设计前提与取舍

- 首版运行于 Linux，使用本机 Docker Engine Unix socket、Linux 容器和 cgroup v2；不支持远端 Engine、Docker Desktop、Windows 容器或 rootless 模式。
- `firecracker` 保持默认后端。请求明确选择 `docker` 才进入新路径，不按负载自动切换隔离方式。
- 先支持经过验证、预装 envd 的容器镜像，约定启动入口；任意 OCI 镜像自动注入 envd 留到后续。
- Docker 采用节点专用 bridge 网络，节点能直接访问容器 IP。网络策略必须验证后再开放对应能力。
- Docker 初期适用于可信或受控任务。需要虚拟机隔离的任务继续使用 Firecracker；也可以把整个 Docker 节点部署在专用 VM 中，但该 VM 的管理不属于首版。
- 本文选择新增显式冻结操作，保持原有 pause 的强语义。另一种做法是让 pause 根据后端改变含义，API 更短，但容易让调用者误以为 Docker 冻结状态可在实例销毁后恢复，因此不采用。

## 现有代码与实际耦合

| 位置 | 现有行为 | 设计影响 |
| --- | --- | --- |
| [sandbox/backend.rs](../../../src/sandbox/backend.rs) | 已有 `SandboxBackend`、`SandboxBackendFactory`，但所有实现都需提供快照、卷快照、fork 等方法 | 基础生命周期与可选能力分离，Docker 只实现所支持能力 |
| [sandbox/mod.rs](../../../src/sandbox/mod.rs) | `FreshSandboxBuildSpec` 使用 OverlayBD 配置路径；`SandboxLaunchConfig` 含 MMDS、驱动槽位等 VM 字段 | 创建输入按后端分型，避免 Docker 经过块设备准备 |
| [orchestrator/service.rs](../../../src/orchestrator/service.rs) | 工厂可替换，但默认使用 Firecracker；创建前已有镜像、资源、卷等准备 | 在镜像转换和资源分配前分流，而非只替换最后的工厂 |
| [orchestrator/launch_plan.rs](../../../src/orchestrator/launch_plan.rs) | 恢复计划总是通过 paused state 构建新实例 | Docker 解冻使用原有 handle，不进入重建流程 |
| [orchestrator/persistence/file_backed.rs](../../../src/orchestrator/persistence/file_backed.rs) | v1 只持久化 Paused/Resuming，交给单一工厂解码；带 virtualization mode | 增加带后端标识的常驻实例记录，保留旧记录读取 |
| [snapshot/types/manifest.rs](../../../src/snapshot/types/manifest.rs) | 只接受 Firecracker，强制包含 VM state、memory、OverlayBD rootfs | 首版不把容器镜像伪装成该快照 |
| [snapshot/types/snapshot.rs](../../../src/snapshot/types/snapshot.rs) | 发布元数据含虚拟化模式、运行时版本、卷快照 | 文件系统保存需要单独的数据契约 |
| [bin/server.rs](../../../src/bin/server.rs)、[setup/mod.rs](../../../src/setup/mod.rs) | 启动时检查 KVM/ublk，初始化 Firecracker 池及存储服务 | Docker-only 节点按启用后端初始化依赖 |
| [scheduler.proto](../../../services/api/proto/scheduler.proto) | 调度 hint 和心跳未声明 sandbox 后端；paused 资源字段假设 VM 内存已释放 | 增加后端筛选，冻结容器计入常驻资源 |

当前暂停流程是：保护镜像引用 → 摘除 handle/代理路由 → `pause()` 捕获 → 持久化 → 更新 Paused → `stop()` 释放运行资源。失败时尝试恢复 Running，终止性错误走清理。Docker freeze 不能复用这个流程，否则冻结后的进程会被终止。

现有相关测试入口包括 [orchestrator/tests.rs](../../../src/orchestrator/tests.rs)、[sandbox/mock.rs](../../../src/sandbox/mock.rs)、Firecracker factory 内联测试，以及 scheduler 的 filter/service 测试。实现阶段应扩展这些行为测试。

## 从 DSec 借鉴什么

DSec 通过共同 SDK 访问不同后端，并保留后端差异；容器采用冻结及换出回收内存，microVM 则保存快照后退出。其容器运行在 VM 内，环境层组合还修改了 dockerd。参见论文 [2.1 节](https://arxiv.org/html/2609.22978v1#S2.SS1)、[3.3 节](https://arxiv.org/html/2609.22978v1#S3.SS3)、[5.1 节](https://arxiv.org/html/2609.22978v1#S5.SS1)、[6.3 节](https://arxiv.org/html/2609.22978v1#S6.SS3)。

本方案据此选择统一交互、明确后端能力和分开的暂停语义。首版不引入 3FS、EROFS、自定义 dockerd 或内核内存回收策略；现有 OSS/POSIX、OverlayBD、P2P 路径继续服务 Firecracker。后续优化通过实际镜像与任务测量决定。

## 目标架构与模块边界

```mermaid
flowchart TD
    API[API 与请求校验] --> O[Orchestrator 状态与持久化]
    O --> F[BackendRegistry 与 Provider]
    F --> FC[FirecrackerBackend]
    F --> D[DockerBackend]
    FC --> B[OverlayBD 与 UblkDeviceManager]
    D --> E[本机 Docker Engine]
    FC --> A[envd API]
    D --> A
    O --> P[现有代理路由表]
```

`src/sandbox/docker/` 管理 Engine 调用、容器生命周期、地址解析和统计。Orchestrator 管理状态转换、请求并发、持久化和路由。API 层解析并校验请求；镜像层继续负责镜像身份与凭证策略，Docker 拉取适配器只实现实际拉取。

后端标识、能力和通用数据类型放在现有底层 `types` 或 sandbox 内，不从 sandbox 向上依赖 orchestrator。继续通过 `src/module_cycles.rs` 检查分层。Docker 镜像由 Engine 管理，不注册成虚假的 OverlayBD artifact；容器仍引用的镜像和可写层由 Engine 生命周期保护。

## 接口调整

以下是接口形状草案，非可直接编译的补丁。具体字段以实现时的 OpenAPI 和 Rust 类型为准。

### 后端身份和创建输入

Docker 注册为 `BackendId("docker")`，通过 provider 解析自己的强类型创建配置，保存固定镜像身份、平台、context 和资源需求。公共输入使用整体设计的 backend 与来源协议，不增加仅有 Firecracker/Docker 两种成员的全局创建 enum。

`SandboxMetadata` 增加 `backend`，旧记录缺失时视为 Firecracker。Docker 运行时不参与 KVM/PVM 兼容性检查；旧 virtualization mode 字段首版保留兼容，只对 Firecracker 生效，不能成为 Docker 的调度条件。

`SandboxLaunchConfig` 的 ID、env、network、envd token 和扩展参数保持通用；MMDS、块设备槽位等移入 Firecracker 专有选项。Docker 请求携带 VM 专有字段时返回参数错误，不静默忽略。`snapshot_id` 在通用创建输入中改为可选来源身份，Docker 冷启动记录 resolved image identity，不使用假 snapshot ID。

`BackendRegistry` 以兼容现有 factory 的方式注入 Orchestrator，显式注册 Docker provider。创建、配置解码和 resident 重连由该 provider 执行，公共层不按 Docker 名称分支。恢复记录带版本和 backend 信封；Docker 的 reconnect 仅连接已存在容器，不创建替代实例。

### 运行接口

Docker 实现整体设计的基础 Runtime、Freeze 和 envd 交互 adapter，不提供 Pause、Snapshot、Fork、Volume 等首版不支持的能力接口。能力 accessor 缺失时由公共层返回类型化 `UnsupportedOperation`；声明和实现通过契约测试校验。

迁移期间 Firecracker 由兼容 adapter 保留当前 pause/snapshot/fork 行为。API/Orchestrator 在资源分配、状态转换前检查有效能力；Docker 不能用返回成功的空实现补齐 VM 操作。

Docker 统计 adapter 提供 CPU、内存和磁盘数据，优先使用 Engine/cgroup 并明确统计口径；不能把容器内 envd 读取的宿主机范围指标直接当作容器指标。地址适配首版返回容器 IPv4，继续使用现有 `ProxyTarget`；重连和解冻后重新 inspect 并更新路由。

`SandboxCaptureError::{Recoverable, Terminal}` 继续用于捕获操作。freeze/unfreeze 使用独立运行时错误：可恢复错误必须使实际状态回到原状态；Engine 超时造成结果不明时先 inspect，对账前保持过渡状态并停止路由，不直接声称 Running 或 Frozen。

### HTTP 契约

| 请求或响应 | 提议 |
| --- | --- |
| `POST /sandboxes-cold` | 增加可选 `backend`，默认 `firecracker`；Docker 复用现有 image、资源及上下文字段，但镜像进入 Engine 路径 |
| `POST /sandboxes`、`POST /v2/sandboxes` | 首版继续只接受现有 Firecracker 模板；指定 Docker 或与模板冲突时拒绝 |
| 查询 sandbox | 增加 `backend`、`capabilities`；Docker 扩展接口暴露 `frozen` 状态 |
| 新增 `POST /sandboxes/{sandboxID}/freeze` | 冻结常驻实例，幂等；首版只支持 Docker |
| 新增 `POST /sandboxes/{sandboxID}/unfreeze` | 解冻同一实例，幂等；不创建新容器 |
| 原 pause、resume 接口 | 继续代表可停止后恢复的 Paused；Docker 首版返回不支持 |
| snapshot、fork、模板构建 | Firecracker 行为保持；Docker 首版返回不支持 |

参数组合错误或未知/未启用后端返回 400；状态冲突返回 409；后端不支持操作返回 501，并在结构化错误中带 `backend`、`operation`、稳定错误码。后端暂时失联或调度找不到符合要求且有容量的节点返回 503，不自动降级到另一后端。

Docker 首版拒绝 `autoPause=true`、自动恢复配置及暂停型 timeout action，默认超时删除。冻结首版由显式 API 或节点维护触发，不增加自动冻结策略。E2B 默认路径保持 Firecracker；Docker 是 AgentENV 扩展能力，不声称所有既有 SDK 都能识别新状态。OpenAPI 应明确这个兼容边界。

## 冻结与暂停语义

| 操作 | 是否保留进程内存 | 能否销毁运行实例 | 恢复身份 | 故障边界 |
| --- | --- | --- | --- | --- |
| Docker freeze | 保留，可能仍占用大量 RAM | 不能 | 同一 sandbox ID 和 container ID | 依赖原容器进程及节点存活 |
| Firecracker pause | 保存到暂停状态产物 | 可以 | 同一 sandbox ID，新运行实例 | 依赖暂停产物及所需层存活；当前按节点恢复 |
| Docker 文件系统保存，后续阶段 | 不保存 | 保存发布后可删除源实例 | 新 sandbox ID、新进程 | 依赖发布的镜像及其引用存活 |
| Firecracker snapshot | 保存内存、VM 和磁盘状态 | 发布后不依赖源实例运行 | 新 sandbox ID | 依赖已提交的仓库及层 |

Docker 的 freeze 使用 Engine pause/unpause，其 Linux 实现冻结容器进程树，见 [Docker pause 文档](https://docs.docker.com/reference/cli/docker/container/pause/)。它不保证 TCP 连接、外部服务会话、定时器或远端租约在解冻后有效，客户端应重新连接。

首版不承诺冻结释放内存。DSec 的换出方案作为后续独立实验，需验证 swap 容量、cgroup 委派、回收延迟和 OOM 行为；冻结数量不能转化为免费调度容量。

### 状态转换和失败处理

新增 `Freezing`、`Frozen`、`Unfreezing`，与 `Pausing`、`Paused`、`Resuming` 分开。首版冻结容器仍保留在运行时 handle 集合中，所有访问必须同时检查 metadata，不能以“存在 handle”推断 Running。

```text
Docker:      Running → Freezing → Frozen → Unfreezing → Running
Firecracker: Running → Pausing  → Paused → Resuming   → Running
两种后端:    任意可清理状态 → Killing → 删除记录
```

冻结顺序：持久化冻结意图 → 阻止新 I/O 并撤销代理路由 → Engine pause → inspect 确认 → 持久化 Frozen。冻结会暂停已提交任务；已有流允许断开，不承诺跨冻结保持。持久化失败则 unpause 并恢复 Running；若回滚失败，保留对账记录和禁止路由，后台重试或终止清理。

解冻顺序：持久化解冻意图 → Engine unpause → envd readiness → 刷新地址和路由 → 持久化 Running。readiness 或持久化失败时重新冻结；结果不确定则对账。请求取消不取消已启动的生命周期操作，沿用现有 owned task 模式。

同一 sandbox 的 freeze/unfreeze/delete 串行化；重复操作等待已有转换完成。删除优先等待在途转换收敛，再按 Engine 状态解冻后终止或直接强制删除，并确认容器消失后释放记录。Frozen 的用户删除、TTL 清理和终止清理都不能依赖 envd 响应。

Docker 首版拒绝非空 custom extension params，空参数按现有禁用 hook 规则处理。这样冻结不会与既有 start/stop hook 的 per-runtime 身份约定冲突；扩展 hook 支持放到后续单独设计。

## 快照与文件系统保存

现有完整快照继续使用 `SandboxSnapshotManifest`，仅接受 Firecracker。首版不增加空 memory 或假 vm_state，也不以 `docker commit` 实现原 snapshot API。

后续增加显式的“保存环境”操作：保存容器可写 rootfs 和经过筛选的环境配置，恢复时新建容器并运行启动命令，不恢复进程、文件描述符、连接或内存变量。rootfs 保存不包含挂载卷；Docker 官方也明确 commit 不包含 mounted volume 数据，见 [commit 文档](https://docs.docker.com/reference/cli/docker/container/commit/)。

该阶段需新增独立、带版本的容器环境记录，包含 backend、镜像 digest、平台、context、启动配置和发布位置。复用仓库访问及凭证基础设施，但不要求首版重构整个 VM manifest。完整快照与容器环境在 API 上用不同操作和资源类型区分。

保存时要求一致性边界：短暂冻结、捕获、恢复源容器，再上传并发布；它至多提供文件系统层面的捕获，不等同于数据库应用一致性。发布前不能暴露可启动 ID；失败清理临时镜像，不删除已提交镜像。源删除后仍能创建新实例是验收条件。

保存内容必须移除 envd token、运行实例身份、临时凭证及控制通道文件；恢复时重新签发。Docker 原生 commit 是否满足该清理与配置要求，需要此阶段验证，不直接将其结果全部发布。

内存检查点属于更后续的独立能力。Docker 官方目前仍标注 checkpoint/restore 为实验功能，并依赖 CRIU，见 [checkpoint 文档](https://docs.docker.com/reference/cli/docker/checkpoint/)。采用前必须覆盖 PTY、进程树、网络、宿主机兼容性和源状态恢复；未通过前不开放 `durable_pause` 或 `live_fork`。

## 持久化与服务重启

扩展 `SandboxPersister` 为两类记录：现有可重建的 paused artifacts，以及只能重连的 resident reference。沿用 `LocalKvStore` 和 `Sync` 持久性，不增加新的数据库服务。

记录升级到 v2，外层含 `backend`、`recordKind`、操作阶段、metadata；resident reference 包含 node ID、稳定的 Engine 身份、container ID、sandboxInstanceId 和期望 Running/Frozen 状态，不包含密钥。Firecracker paused payload 保持 opaque。

v1 按 Firecracker paused record 读取；禁止将它按 Docker 解码。未知版本或 backend 隔离并报告，不能猜测恢复或执行删除。新版本首次写 v2 后，旧二进制不保证可读；回滚前先排空 Docker 实例、备份记录，并确认剩余记录版本兼容。

Docker 创建和每次转换都记录意图，Engine 标签至少包含 managed-by、node ID、sandbox ID、instance ID。创建采用可重复识别的名称/实例标签；超时后先查找，不盲目再次创建。成功顺序为：准备记录 → 创建/启动 → readiness → 持久化 Running → 发布路由和成功响应。

节点启动时，先加载记录，再列举本节点管理的容器并 inspect 对账。恢复身份同时校验标签、完整 container ID 和 Engine 身份，绝不只凭名称附着。记录指向已消失容器时进入终止清理并移除绑定，不用镜像重建冒充进程恢复；Engine 不可达时保留记录、暂停调度与路由，不能当成容器已删除。

有标签无记录的创建中容器，在确认本节点独占管理权、旧管理进程已退出且超过创建宽限期后清理。结果不确定的资源留待重试，不能扫描或删除用户自建容器。节点进程需对状态目录持有单实例锁，避免两个 AgentENV 同时操作同一组容器。

正常关闭先停止接收新建请求，再处理在途转换。Firecracker 继续原暂停保存流程；Docker 将 Running 实例冻结，持久化 resident reference 后保留容器，绝不调用终止进程的 stop 路径。冻结失败时记录真实状态和错误，保留容器并报告关闭未完全保存；不为了关机成功而静默删除用户状态。

关闭时的全局网络清理也要按所有权区分：只释放已停止的 Firecracker 网络资源，保留 resident Docker 使用的网络和策略。Docker 网络在重启时复用并核对，只有确认没有所属容器后才删除。正常关闭不能先保留容器，再由通用清理撤销其网络依赖。

AgentENV 进程重启可以重连仍存活的容器。Docker daemon 重启能否保留进程取决于部署的 live-restore 行为，需独立验证；宿主机重启不保证进程恢复。容器 restart policy 首版设为 no，避免 Engine 自动启动一个新进程后被误认为原会话恢复。

## Docker 首版范围

| 能力 | 首版承诺 |
| --- | --- |
| 后端选择 | 单节点可混用，两种专用节点均可启动 |
| 镜像 | 已验证的 Linux envd 镜像；拉取后固定实际 image identity，记录平台，禁止后续随 tag 漂移 |
| 执行 | envd 命令、文件、进程交互；限制输出与日志容量 |
| 资源 | CPU quota、内存上限、PID 限制、并发准入；非默认磁盘硬限额暂拒绝，明确不保证 rootfs 配额 |
| 生命周期 | 创建、查询、删除、TTL 删除、显式冻结/解冻、AgentENV 重启对账 |
| 网络 | 节点可达容器 IP、现有 HTTP/SSE/WebSocket 代理；必须通过跨容器和宿主服务隔离测试 |
| 网络策略 | 已验证的现有策略子集；不支持的规则和动态更新在操作前拒绝，不能回退成 unrestricted |
| 暂停与自动恢复 | 不支持现有 durable pause/resume、autoPause、autoResume |
| 存储与高级功能 | 不支持 managed volumes、attachedDrives、模板构建、快照、fork、GPU、Docker-in-Docker |
| 自定义扩展 | 非空参数拒绝；空参数遵循现有规则 |

Engine 生命周期通过 Rust 客户端的窄接口调用。Unix socket 只供宿主控制面访问。镜像缺失时直接调用 Docker CLI 的 pull 命令，沿用运行用户的 Docker 配置和 credential helper，凭证留在宿主侧。

首版入口启动 envd 并负责子进程回收；用户命令通过 envd 执行，镜像原始 ENTRYPOINT/CMD 不自动运行。必须检查架构、envd 版本、用户和 workdir；镜像声明的 VOLUME 会隐式创建挂载并改变保存语义，首版拒绝此类镜像。镜像准入不执行镜像里的任意初始化脚本。

默认禁止 privileged、host PID/network、宿主路径挂载和额外设备；收紧 capabilities、保留 seccomp/AppArmor 边界，并测试任务用户所需权限。网络策略不能依赖一个未经验证可绕过的 Docker 默认 bridge：实现时明确与 Docker 转发规则的顺序，覆盖 DNS、IPv6、节点管理端点和跨容器流量。策略验证是开放 Docker 服务的门槛。

## 调度与资源计量

`ScheduleRequestHint` 增加所需 backend；冷启动未传视为 Firecracker。节点心跳增加 enabled/ready backends，只有依赖检查通过才宣告 ready。gateway 从创建请求提取 backend，scheduler 先过滤能力再执行现有策略；旧节点缺失字段按 Firecracker 处理，不能承接 Docker 请求。

首版模板全部为 Firecracker，模板请求继续走该后端。未来引入容器环境资源后，gateway 必须从资源记录得出后端，不能通过 ID 字符串猜测。

Frozen Docker 仍消耗内存、PID、磁盘和实例名额。它计入现有 active allocated CPU/memory 预算及 sandbox_count，另增 frozen count 作为细分；这里的 CPU 是预留预算，实际 CPU 使用率可以为零。不能放入当前 paused 字段，因为这些字段排除了运行内存。

生命周期心跳 roster 包含 Running、Frozen、Paused 等仍归属本节点的 sandbox。保留 assignments/heartbeats 建立绑定、事件 best-effort 的约束；freeze/unfreeze 事件不建立绑定。节点重启先完成容器对账再提交完整 roster，避免把尚未发现的容器从 scheduler 误删。

节点本地准入对创建中的实例也预留预算，失败释放；scheduler 心跳只提供近似状态。解冻不释放再申请 CPU/内存预算，因此不会在服务繁忙时因重新分配而无法解冻。

## 实施步骤与验收

| 阶段 | 改动 | 验收标准 |
| --- | --- | --- |
| 1 公共架构迁移 | 先完成整体 TODO 的 M1 至 M3：registry、可选能力、创建/交互解耦及恢复契约 | Firecracker 原调用链及 v1 记录可读；能力不同的 Mock 验证扩展点 |
| 2 最小执行后端 | Engine 适配、受控 envd 镜像、创建/删除、资源限制、代理；按后端初始化依赖 | 无 KVM/ublk 的 Docker-only 节点可启动；命令、文件、交互和代理可用；失败创建无孤儿 |
| 3 冻结和恢复管理 | Frozen 状态、显式 API、v2 resident 记录、重启对账、关闭保留 | 内存计数器冻结后不变、解冻继续；AgentENV 重启重连相同 container ID；删除 Frozen 不挂起 |
| 4 集群与隔离 | gateway hint、节点心跳、backend 过滤、资源计量、网络策略、日志边界 | 混合集群不误调度；Frozen 不虚增容量；隔离与越权访问测试通过 |
| 5 首版发布 | 文档、配置、生成代码、兼容说明与故障注入 | 完成下述测试；只有完成阶段 1 至 4 的能力才对用户开放 |
| 6 后续环境保存 | 独立环境记录、rootfs 捕获、凭证清理、持久化发布 | 源容器删除后可新建环境；文件保留而进程重启；挂载与内存边界明确 |

阶段 2 可以在开发环境验证，但阶段 3、4 是对外首版的组成部分。先解决生命周期正确性，再考虑按需拉取、环境组合和内存回收；不预先增加通用存储插件框架。

### 必须覆盖的测试

- 回归 Firecracker 的暂停失败恢复、terminal teardown、快照发布 guard、fork 部分成功及卷所有权；不因 Docker 改变普通 capture 的 rootfs 压缩策略。
- Mock 覆盖 freeze/delete 并发、重复请求、取消、Engine 超时、记录写入失败、解冻 readiness 失败；验证 metadata、路由和实际运行状态一致。
- Docker 集成覆盖：相同内存进程解冻继续、运行/冻结实例的 AgentENV 重启、Frozen TTL 删除、创建超时后的唯一实例对账、Engine 暂时失联、daemon/主机重启后的失效识别。
- 恢复测试覆盖 v1/v2、未知 backend、伪造标签、丢失容器、孤儿容器、双节点身份及单实例锁；确认不会误接管或误删非本节点资源。
- 代理覆盖 HTTP/SSE/WebSocket 和解冻后地址刷新；隔离覆盖宿主控制端点、其他容器、拒绝策略、DNS/IPv6；资源测试覆盖 PID/内存上限和日志持续输出。
- Go 测试覆盖旧心跳默认值、Docker-ready 过滤、无可用后端、Frozen 资源预算、roster 恢复；protobuf 更新同时验证 Rust/Go。

实现阶段从最窄测试开始，再运行 `make fmt`、`make clippy` 和相关 Rust 测试。涉及 services 时运行 `make -C services test`、`make -C services fmt-check vet`，共享包在 services 中运行 `go test ./...`。OpenAPI 修改运行 `make agentenv-server`；protobuf 修改运行 `make -C services proto`，包含生成文件。

Docker 测试使用专用 Engine 或隔离的测试 VM、专用标签/网络与临时状态目录，不能连接生产 daemon。Rust 测试保持非 root，使用隔离 `AENV_TEST_STATE_DIR`、`AENV_TEST_DEPS_PATH`；Firecracker 特权测试复用现有 Make runner。缺少 Docker、KVM、ublk 或权限的检查须单独报告，不能计为通过。

## 首版决策与后续验证项

首版决策为：标准本机 Docker Engine、受控 envd 镜像、显式冻结接口、原 pause 语义保持、无 Docker 快照/fork、无托管卷、保守资源预留、正常关闭保留冻结容器。

实现前的小型验证需要确认 envd 容器启动契约、现有网络策略与 Docker 转发规则的组合、Engine 版本与 live-restore 行为，以及节点权限的最小集合。验证失败时缩小相应能力或保持 Docker 后端关闭，不放宽 API 承诺。磁盘硬限额、任意镜像注入、文件系统保存和主动内存回收分别作为后续工作，不阻塞上述首版边界内的实现。
