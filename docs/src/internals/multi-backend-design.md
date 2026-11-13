# AgentENV 可扩展运行后端设计

状态：待实现。更新日期：2026 年 11 月 12 日。

AgentENV 将逐步从 Firecracker 单后端演进为可注册、按能力组合的运行平台。先迁移现有 Firecracker 行为，再以 Docker 作为第二个实现检验公共接口；后续可接入 QEMU 等运行时。FnCall 类短任务共享控制面基础设施，但不强制采用长会话 sandbox 接口。

本文规定公共架构和兼容边界；[Docker 后端方案](docker-multi-backend-design.md)规定第二个实现的范围；[开发 TODO](multi-backend-todo.md)记录阶段、验收和跨 session 交接。本文中的接口均为设计示意，尚未修改实现。公共架构以本文为准，后端专有细节以对应方案为准。

## 目标与实施边界

长期目标是新增一个后端时，主要增加 provider、运行实例、可选能力及适配测试，不要求在 API、Orchestrator、scheduler 中逐一添加后端名称分支。

当前交付分为两部分：可独立验证的公共抽象与 Firecracker 迁移，以及后续 Docker 实现。本阶段只完成设计和任务拆分。未实现后端不在 API 或节点心跳中宣称可用。

保持以下约束：

- Firecracker 仍为默认后端，旧请求、暂停记录和已提交快照保持可读及原有含义。
- 统一常用操作，但不承诺每个后端支持所有 API。高级能力必须可发现、可验证，且不支持时在资源分配前拒绝。
- 冻结、持久化暂停、环境保存、完整执行快照及 fork 分别定义，不能相互冒充。
- 第一个版本采用进程内静态注册，不开发动态库加载、第三方插件 ABI 或远端 provider 协议。
- 按现有模块逐步迁移，不引入新的调度服务、数据库或存储系统，不重写 Firecracker 存储实现。

## 现状与迁移入口

| 入口 | 当前约束 | 迁移方向 |
| --- | --- | --- |
| [sandbox/backend.rs](../../../src/sandbox/backend.rs) | 基础生命周期、envd、捕获、fork、卷操作共用一个 trait；发布辅助函数还识别 Firecracker capture | 最小运行接口与可选能力分开；后端负责生成自己的发布输入 |
| [sandbox/mod.rs](../../../src/sandbox/mod.rs) | Fresh spec 依赖 OverlayBD；launch config 包含 MMDS、驱动槽位 | 公共启动输入与 provider 私有准备数据分离 |
| [orchestrator/types.rs](../../../src/orchestrator/types.rs) | 来源只有 VM snapshot 和带 OverlayBD 的 image | 用后端身份和来源描述请求，不先假定块设备 |
| [orchestrator/service.rs](../../../src/orchestrator/service.rs)、[launch_plan.rs](../../../src/orchestrator/launch_plan.rs) | 默认工厂为 Firecracker；pause 后 stop；resume 重建实例 | registry 选择 provider；分开重连与重建；统一管理转换与路由 |
| [orchestrator/persistence/](../../../src/orchestrator/persistence) | v1 只记录 Paused/Resuming，依赖单一工厂解码 | 版本化信封、后端解码器和 resident reference |
| [snapshot/types/manifest.rs](../../../src/snapshot/types/manifest.rs)、[repository/](../../../src/repository) | manifest 与提交路径采用 VM state、memory 和块层 | 先保留 Firecracker 格式；公共 artifact 描述与后端存储适配分离 |
| [template/runner.rs](../../../src/template/runner.rs) | 模板运行器直接创建 Firecracker | 首版明确模板仅支持 Firecracker，后续通过构建能力扩展 |
| [sandbox/envd.rs](../../../src/sandbox/envd.rs)、[sandbox/process.rs](../../../src/sandbox/process.rs) | metrics/logs 和 process/filesystem 的调用路径并不完全相同 | 先梳理所有交互入口，适配现有实现，再迁移调用方 |
| [orchestrator/proxy.rs](../../../src/orchestrator/proxy.rs) | ProxyTarget 只有 IPv4 | 当前保留 IP 路径，通用描述区分交互通道与服务路由 |
| [setup/mod.rs](../../../src/setup/mod.rs)、[bin/server.rs](../../../src/bin/server.rs) | 默认初始化 KVM、ublk、池及存储 | 根据启用 provider 初始化依赖并报告就绪状态 |
| [scheduler.proto](../../../services/api/proto/scheduler.proto)、[observability/](../../../src/observability) | 调度与计量假设单一运行方式 | 报告后端和能力，按保留资源而非名称计量 |

相关基础材料包括[架构](architecture.md)、[持久化所有权](persistence-artifact-inventory.md)、[控制面](services.md)。行为迁移优先复用 [Orchestrator 测试](../../../src/orchestrator/tests.rs)、[Mock](../../../src/sandbox/mock.rs)和各模块已有测试。

## DSec 的启发与适用范围

[DSec 论文](https://arxiv.org/abs/2609.22978)提供多种后端，并保留调用者选择及后端语义差异；它的容器运行在 VM 内，不能直接套用其隔离结论。本方案借鉴统一入口与异构能力分工，具体接口和迁移步骤由 AgentENV 现有约束决定。

暂不迁入 DSec 的自定义 dockerd、3FS 或整套资源优化机制。是否引入环境层组合、按需加载和主动内存回收，由后续测量与单独设计决定。

## 职责与依赖方向

```mermaid
flowchart TD
    API[HTTP API 与客户端兼容] --> O[Orchestrator 状态 并发 持久化]
    O --> R[BackendRegistry]
    R --> F[FirecrackerProvider]
    R --> D[DockerProvider]
    R -. 后续注册 .-> Q[其他 Provider]
    F --> RT[Runtime 与可选能力接口]
    D --> RT
    Q --> RT
    RT --> IO[交互适配器与服务路由]
    O --> P[仓库与资源所有权接口]
    S[Scheduler 后端与能力筛选] --> O
```

公共层负责身份、权限、配额、状态转换、持久化顺序、路由代次、超时和调度。Provider 负责校验私有配置、准备环境、创建实例、识别实际状态、解码恢复数据及后端资源清理。Runtime 代表单次运行实例，能力接口提供额外操作。

BackendId、能力描述、记录信封等共享类型放入现有底层 `types` 或 sandbox 契约模块。sandbox 不向上依赖 orchestrator；repository 不反向导入运行时实现。发布机制以底层 artifact/lease 数据作为输入，避免模块循环；继续用 [module_cycles.rs](../../../src/module_cycles.rs)验证。

模块可逐步形成 `sandbox/backend/{registry,runtime,capabilities,records}.rs`，以及现有 `firecracker/` 和新增 `docker/`。这些是职责建议，实施时不为了目录结构移动无关代码。

## 后端注册与配置

`BackendId` 使用有长度和字符约束的稳定字符串，如 `firecracker`、`docker`。不以只有两个成员的公共 enum 作为所有请求和持久化格式的扩展点。后端 ID 一经发布不得复用为不兼容语义；身份是运行实现，不是 OCI 镜像格式、KVM/PVM 模式或部署方式。

`BackendRegistry` 保存 `BackendId → Arc<dyn BackendProvider>`，显式注册编译进程序的实现，重复 ID 在启动时失败。它作为现有 factory 依赖的适配实现注入 Orchestrator，逐步替换单一工厂；不要通过新的全局 registry 增加隐藏依赖。

Provider 描述包含版本、配置 schema 版本、静态能力和依赖检查结果。节点配置保存 enabled backends，默认只启用 Firecracker；注册、启用、就绪是三个不同状态。未就绪后端不能承接新请求，临时失联时仍保留其存量记录。

HTTP 和磁盘边界可使用 JSON 承载私有配置，但 provider 必须先反序列化为自己的强类型、检查版本并拒绝未知字段。核心层不拼装任意键值，也不允许请求注入任意 Engine 参数、宿主路径或设备。需要的新 API 字段仍受权限和配置白名单约束。

## 创建与恢复接口

公共输入包括 backend、来源、资源请求、命令上下文、网络策略和权限上下文。来源区分镜像引用和已提交 artifact 引用；artifact 自带 backend，显式请求与之冲突时拒绝。无显式后端的冷启动默认 Firecracker；旧模板按 Firecracker 解析。

```rust
// 接口形状示意；async 方法需满足项目的对象安全与 Send 约定。
trait BackendProvider: Send + Sync {
    fn descriptor(&self) -> BackendDescriptor;
    fn validate(&self, request: &CreateSpec) -> Result<ValidatedSpec>;
    async fn prepare(&self, spec: ValidatedSpec) -> Result<PreparedSandbox>;
    async fn restore(&self, record: &RestoreEnvelope) -> Result<Box<dyn SandboxRuntime>>;
    async fn reconnect(&self, record: &ResidentEnvelope) -> Result<Box<dyn SandboxRuntime>>;
}
```

`prepare` 返回经过验证的 runtime 与准备阶段资源 lease。具体 spec 和 lease 可使用内部类型擦除，由同一 provider 消费；不得把 Rust `Any`、trait object 或本地路径当作持久化协议。

对外请求处理具有截止时间，prepare/start/inspect 等后端调用必须受该操作预算约束；期限到达后是否产生副作用通过意图和对账确认，不能只取消 future 就宣称资源不存在。启动接口的完成点由基础契约统一：start 发起运行，wait_for_ready 确认可交互；只有 readiness 与最终记录成功后才能向用户发布。

校验先于资源预留和外部副作用。随后由 Orchestrator 预留预算、持久化创建意图，再执行可能创建外部资源的 prepare/start。镜像下载、网络、设备的准备都必须可取消清理；需要保留的副作用以记录和 lease 明确归属。失败前后的资源转交由同一创建事务管理，不能依赖异步 Drop 完成清理。

准备后的运行事实用于最终能力判定；如果请求要求的能力未满足，在发布实例前回滚。实际磁盘大小、网络地址等不能仅依赖请求值。镜像解析保留现有 `ImageResolver` 的身份和凭证策略，但不强迫 Docker 进入 OverlayBD 转换路径。

## 基础运行接口与可选能力

```rust
trait SandboxRuntime: Send {
    fn identity(&self) -> RuntimeIdentity;
    fn capabilities(&self) -> EffectiveCapabilities;
    async fn start(&mut self) -> Result<()>;
    async fn wait_for_ready(&self) -> Result<()>;
    async fn inspect(&self) -> Result<RuntimeObservation>;
    async fn stop(&mut self) -> Result<()>;
    fn interaction(&self) -> Option<Arc<dyn SandboxInteraction>>;
    fn freeze_ops(&mut self) -> Option<&mut dyn FreezeCapability>;
    fn pause_ops(&mut self) -> Option<&mut dyn PauseCapability>;
    fn snapshot_ops(&mut self) -> Option<&mut dyn SnapshotCapability>;
    fn environment_save_ops(&mut self) -> Option<&mut dyn EnvironmentSaveCapability>;
    fn fork_ops(&mut self) -> Option<&mut dyn ForkCapability>;
    fn volume_ops(&mut self) -> Option<&mut dyn VolumeCapability>;
}
```

能力 accessor 默认返回 `None`；后端仅实现支持的扩展 trait。具体 Rust 签名、借用范围和 async_trait 约束在第一阶段通过 Mock 编译验证，接口不要求整个 runtime 为 Sync。取得交互客户端后释放生命周期锁，再执行长时间 I/O，延续当前避免 guest I/O 阻塞生命周期的原则。

| 能力 | 操作与保证 | 约束 |
| --- | --- | --- |
| Freeze | 冻结、解冻现有运行实例 | 不保证实例终止后恢复或释放内存 |
| Pause | 捕获可停止后恢复的状态；失败时回到 Running 或报告终止性错误 | 恢复沿用 sandbox ID，运行代次变化 |
| Snapshot | 捕获可发布的执行状态，成功后源继续运行 | 必须说明 artifact、恢复兼容性和源状态 |
| EnvironmentSave | 保存用于新建环境的文件系统与配置 | 新进程启动，不恢复内存；声明挂载范围 |
| Fork | 从运行状态创建独立子实例 | 保持现有每个 child 独立结果与回滚约定 |
| Volume | 挂载、封存和删除屏障需要的运行时操作 | 继续由 VolumeManager 管理预留与所有权 |

网络动态更新、统计、日志和模板构建也按实际支持提供独立接口，避免再次加入必选 runtime 方法。能力的公开描述来自真实接口和运行条件；契约测试检查“宣称支持但 accessor 缺失”的错误。不要分别维护一套无约束布尔值和一套实现。

能力可带限制，例如恢复范围为原实例、当前节点或兼容节点，保存范围是否含卷，以及支持的网络规则集合。静态 descriptor 表示 provider 上限；节点就绪能力是依赖检查后的子集；实例有效能力进一步受镜像、挂载和配置限制。未知能力默认不满足需求，不能自动视为支持。

新增后端通常只需注册；新增平台级操作仍需明确设计 capability、状态与 API，不承诺未知操作可以无修改穿过所有公共层。

## 交互协议与地址

公共交互描述按命令执行、进程会话、文件操作、日志和统计分组，协议语义沿用已有 API：退出码、流式输出、取消和文件权限等均需保留。Firecracker 与 Docker 首先共用 envd adapter，既有 `Executor` 和 HTTP/gRPC 调用逐步接入，不在首个提交重写所有 I/O。

`EnvdApi` 当前主要提供 metrics/logs，不能只重命名该 trait 就宣称命令和文件协议已经解耦。需要逐个梳理 envd client、代理和调用方。对尚未迁移的路径保留明确 adapter，不能为任意后端提供错误的“原生兼容”承诺。

交互通道可能由 IP、Unix socket、vsock 或内部 relay 实现，传输由 adapter 封装。服务端口代理独立于运行时生命周期。当前内置 HTTP 和 WebSocket 代理使用 IPv4。后端可以通过 `service_proxy_ip` 返回 `Ok(None)` 来省略代理，运行中的实例收到代理请求时返回 HTTP 501。选择接入内置代理的后端在就绪后必须提供可用地址。

路由及客户端绑定 `sandboxInstanceId` 或运行代次，避免 IP 复用后访问另一个实例。重建、重连、解冻时验证身份和地址，旧代次客户端必须失效。token 不写入通用恢复 payload，通过既有身份和安全凭据机制重建或重新签发。

## 状态与操作语义

公共状态表达用户可以做什么；provider observation 表达底层实际发生了什么，二者通过对账收敛。沿用 Creating、Running、Pausing、Paused、Resuming、Snapshotting、Forking、Killing，新增 Freezing、Frozen、Unfreezing。底层失联用诊断和过渡记录表示，不能未经确认删除记录或冒充 Running。

```text
创建：      Creating → Running
保留冻结：  Running → Freezing → Frozen → Unfreezing → Running
保存暂停：  Running → Pausing → Paused → Resuming → Running
终止：      任意可清理状态 → Killing → 删除
```

每种操作具有前置能力、允许状态、期望源状态及失败补偿。重复请求等待已有操作收敛；同一 sandbox 的生命周期转换串行化。请求取消不能中断已经承诺完成的转换；长 I/O 不持有生命周期锁，新操作通过状态门禁控制。

`Recoverable` 保留当前严格含义：返回时源已恢复 Running。底层操作超时而结果不明时记录操作意图并 inspect/reconcile，不随意包装为 recoverable。终止性失败必须撤销路由并清理，持久化失败需明确回滚结果。

freeze 不改变 sandbox 或运行实例身份，不保证外部 TCP/服务租约仍有效。pause 允许停止实例，resume 保留 sandbox ID 并产生新运行代次。snapshot 与 environment save 的启动产生新 sandbox ID。fork 对各 child 分别分配身份，不能以复制文件冒充运行状态分叉。

正常关闭根据能力和已声明保留策略执行：Firecracker 沿用保存暂停；Docker 首版冻结并保留 resident runtime。后续后端若无法保存或重连，必须在启用时明确维护/排空策略，不能静默终止后报告已保存。残留网络、设备和 lease 按所有权清理，不能由通用 shutdown 一次性撤销存量依赖。

终止实例与断开控制句柄必须分开。`stop` 表示明确终止并释放运行资源；resident 保留流程在记录落盘后，将资源所有权交给可恢复记录与后端管理服务，再失效本地客户端并释放控制句柄，不能因 handle/lease Drop 自动删除容器。Firecracker 现有临时 guard 行为由兼容 adapter 保留，不在全局修改 Drop 语义。

## 恢复记录与 artifact 协议

恢复记录至少区分两类：

| 类型 | 内容 | 恢复方式 |
| --- | --- | --- |
| Resident | 节点身份、后端运行实例身份、运行代次、期望状态及私有引用 | 重连仍存活的原实例，不能从镜像补建 |
| Checkpoint | 后端、schema 版本、兼容性条件、产物引用和私有状态 | 在允许范围内重建运行实例 |

信封包含公共格式版本、backend、后端 payload 版本、record kind、metadata 和操作阶段。payload 由后端解码；兼容性限制由后端检查，公共层只理解明确字段。KVM/PVM、CPU template 和具体 runtime 版本属于后端条件，不作为所有后端的必选属性。

复用 `LocalKvStore` 与显式 durability。v1 paused record 缺少 backend 时只按 Firecracker 读取；未知版本或未注册后端保留记录并报告不可恢复，不能猜测删除。新格式写入、回滚和旧格式读取分别测试，任何阶段不保证旧二进制可读取未来新记录。

恢复必须验证实例代次及管理所有权，旧管理进程与新进程不能同时持有资源。节点状态目录需要独占管理锁。启动先加载记录和对账，再发布服务路由及完整心跳 roster；后端失联与实例不存在是不同结果。

已提交 artifact 的通用元数据区分 `execution_snapshot` 与 `filesystem_environment`，包含 backend、后端格式版本、启动上下文、兼容性与逻辑资源引用。捕获临时 lease 一直保留到发布结束；durable 记录不依赖 node-local path。runtime cache、临时产物、仓库层和 resident Engine 资源分别定义 GC 所有权。

采用渐进迁移：先用 adapter 包裹现有 `SandboxSnapshotManifest` 和发布路径，保留 Firecracker 格式及启动记录逻辑；在第二种 artifact 真正实现时新增后端格式。公共层不直接 downcast Firecracker capture，Firecracker 专有 startup recording 由其发布适配器处理。不要第一阶段就改写全部 repository 数据结构。

## 调度与资源管理

新请求携带 backend 和公共能力要求；节点报告已就绪的 backend 及能力约束。scheduler 按身份和能力过滤，再执行现有资源过滤和策略；节点本地准入负责最终校验和预留。私有后端配置由 provider 校验，不要求 Go scheduler 理解它。

来源 artifact 决定后端与恢复约束，不能按 ID 形状猜测。CPU 架构等调度字段使用公共约束；Firecracker CPU template 协商只作用于需要它的后端。旧心跳缺失新字段按旧 Firecracker 语义处理，不能承接 Docker 请求。

区分请求/预留、当前使用量和持久化占用。Frozen Docker 仍计入 active 预算与实例名额，frozen count 是其子集；不能计入假设运行内存已释放的 paused counters。后续内存回收的调度折扣要单独验证，不因冻结就释放预算。

assignments 和完整 heartbeat roster 继续拥有绑定，生命周期事件保持 best-effort。新后端及新状态不得通过事件建立绑定。对账未完成的节点保持不接收新建请求，避免先报告空 roster 删除存量绑定。

## API 与兼容性

创建增加可选 backend，默认 Firecracker；响应增加后端、有效能力与必要诊断。backend ID 使用字符串 schema，文档列出内置值而不把网络契约封死为两个 enum。新冻结操作不重定义既有 pause/resume；Docker 首版拒绝 autoPause/autoResume。

错误区分参数无效、能力不支持、状态冲突、后端暂不可用和终止失败。初步 HTTP 映射为 400、501、409、503；稳定错误码包含 backend 和 operation，具体结构在 API 阶段与现有错误模型对齐。未知/未启用后端是请求错误，已启用后端暂时失联是服务不可用，不能混为不支持操作。

保持 E2B 既有默认路径，不宣称旧客户端理解所有新状态。freeze 等扩展接口的状态 schema 与 SDK 兼容性在生成代码阶段验证。模板构建首版仍只支持 Firecracker；后续通过明确的 Build 能力接入，不借用 runtime snapshot 方法隐式开放。

## 第一个扩展与未来后端

| 后端 | 本计划状态 | 核心能力范围 |
| --- | --- | --- |
| Firecracker | 迁移现有实现 | 保持执行、pause/resume、快照、fork、卷和模板行为 |
| Docker | 第二个实现 | 本机 Engine、受控 envd 镜像、基本交互、资源限制、freeze/reconnect；细节见专用方案 |
| QEMU 等完整 VM | 架构适配检查，不实现 | 私有配置、独立恢复格式、可选交互和路由，不被强迫使用 envd 或 OverlayBD |
| 其他容器运行时 | 后续候选，不实现 | 独立 provider，可复用已验证交互与策略适配 |
| FnCall | 未来独立任务模型 | 有限任务、输入输出、超时和取消，不实现长期会话的必选暂停语义 |

FnCall 未来可复用身份、配额、调度和节点依赖管理，但使用独立 TaskExecutor 协议。当前不实现任务池或 FnCall API，只确保公共控制面不把全部计算资源等同于一个可持久化暂停的 VM。

## 验证与长期维护

先用 Firecracker 和两个能力不同的 Mock 验证 registry、配置校验、能力缺失、恢复分派和补偿，再引入 Docker。采用共用契约测试加后端专有集成测试；契约要求是操作结果和资源所有权，不要求不同运行时采用相同实现。

新增 provider 的完成标准是：可注册、私有配置校验、依赖检查、基本生命周期、能力与实际实现一致、失败清理、恢复边界、计量、隔离、文档，以及对旧后端无回归。单纯能运行命令不能计为后端完成。

后续每个 session 从 [TODO](multi-backend-todo.md)选择一个有依赖和验收的任务，实施前阅读受影响代码及测试，完成后更新证据和下一步。变更已确定的语义时同时更新本文、后端方案和 TODO；实现细节放对应模块文档，避免三份文档复制整套接口。

本设计不假设维护者已接受上游方向。可以先在 fork 中分阶段推进，每个提交保持可评审和独立验证；发布或贡献上游时再按维护者意见调整范围。
