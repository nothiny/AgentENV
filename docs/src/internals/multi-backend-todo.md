# AgentENV 多后端开发 TODO

更新日期：2026 年 11 月 13 日。Docker 首版已实现，正在收尾验证和准备评审。

设计依据：[整体设计](multi-backend-design.md)、[Docker 首版方案](docker-multi-backend-design.md)。本文件是跨 session 的工作入口，checkbox 表示对应交付物已完成，不表示未来后端已实现。

## 当前进度与下一步

- 工作分支：`codex/extensible-sandbox-backends`。
- 创建基点：`75100ce`，来自 `codex/bench-resume-to-command`，其中已有 benchmark 提交。提交本任务或准备 PR 时需核对基线，不将该提交误算成本任务实现。
- checkout 另有 benchmark、sandbox-testing、部署文件及学习文档等既有未提交改动；不得随本任务批量提交、重置或删除。
- 维护者讨论文案已在聊天中准备，尚未确认发布，也没有收到维护者反馈。
- **M1 至 M4 已完成，M5.1–M5.4 已按条目验收**。Docker 单节点、Docker-only 集群和混合调度已有验证。M5 阶段门槛仍需补跑 Firecracker 默认路径和真实混合集群的 Firecracker 侧。
- **M6.1–M6.4 已完成**。新后端可以省略内置 IPv4 代理，Mock 已通过无 envd 和 OverlayBD 的编排生命周期验证。M6.5 的交付分支为 `nothiny/AgentENV:codex/docker-backend`，包含 M6.2 补验。

## 任务状态规则

只在验收完成且写入证据后勾选。部分完成保留未勾选，在交接记录注明。一次 session 优先完成一个可独立验证的小任务；受环境阻塞时记录具体原因，不能以“未发现问题”代替通过。

实现阶段的每个任务记录 commit 或 diff 范围、运行的检查及结果；维护者意见可以改变范围，但不能仅在聊天中改约定。设计变更先同步整体设计和对应后端方案。

## M0 设计与讨论

- [x] **M0.1** 整理可注册后端、可选能力、交互适配和恢复边界。验收：整体设计与 Docker 专用方案不再使用相互冲突的架构。
- [x] **M0.2** 建立长期 TODO、阶段依赖、验收和交接格式。验收：新 session 可直接确定下一项任务及其完成条件。
- [ ] **M0.3** 与维护者讨论方向并记录链接与反馈。验收：区分接受的方向、待定问题和上游是否愿意接收。只有用户明确要求发布时才提交 issue 或 Discussion。
- [ ] **M0.4** 确定 fork 持续维护还是准备上游系列 PR。验收：记录目标仓库、基线和提交拆分；不夹带已有 benchmark 改动。

M0.3、M0.4 不阻塞 fork 内抽象工作，不代表已获上游接受。

## M1 接口基线与后端注册

依赖：M0.1、M0.2。完成前不引入 Docker 运行时依赖。

- [x] **M1.1** 梳理 Firecracker 现有操作与副作用，运行可用的窄基线检查并记录环境缺口。见下方基线与交接记录。
- [x] **M1.2** 引入经校验的 BackendId、descriptor 与显式注入 registry。验收：测试重复 ID、未知 ID、未启用/未就绪、默认 Firecracker；通过增加 Mock provider 而不修改公共 dispatch 分支完成注册。
- [x] **M1.3** 拆分基础 Runtime 与可选能力接口，以兼容 adapter 迁移 Firecracker/Mock。验收：至少两个 Mock 能力组合不同；不支持能力 accessor 缺失；Firecracker 原功能保持，异步接口满足对象安全及 Send 约束。
- [x] **M1.4** 统一能力描述与实际实现的校验。验收：descriptor 上限、节点就绪能力、实例有效能力有清晰关系；不支持操作在状态转换和资源分配前拒绝。

阶段门槛：接口契约测试通过，Firecracker 相关回归与模块依赖检查通过；无法运行的硬件测试有明确记录。不要为了适配 Mock 将原有错误保证放宽。

## M2 创建流程与交互边界

依赖：M1。

- [x] **M2.1** 分离通用创建字段与后端私有强类型配置。验收：MMDS、启动参数、驱动槽位不再是所有 provider 必选字段；未知私有字段、版本及来源后端冲突均被拒绝。
- [x] **M2.2** 将镜像/环境准备交给 provider，并建立创建意图、预算和 lease 转交顺序。验收：校验早于副作用；prepare/start 失败、超时和取消不泄漏网络/设备/预算；Firecracker 继续用现有 ImageResolver 与块设备管理。
- [x] **M2.3** 梳理 envd 命令、进程、文件、日志、指标和代理的全部调用点，引入交互 adapter。验收：现有 I/O 行为保持；用非 envd Mock 验证公共 runtime 不要求 envd 实现；长 I/O 不阻塞生命周期锁。
- [x] **M2.4** 定义服务路由能力和运行代次失效机制。验收：当前 IPv4 代理仍正常；无服务代理能力的 Mock 被明确拒绝；旧地址/旧客户端不能访问新代次实例。
- [x] **M2.5** 后端依赖按配置启用，默认仍只初始化 Firecracker。验收：仅注册 Mock 的节点不访问 KVM/ublk；Firecracker 启动与模板流程回归通过。

阶段门槛：公共创建流程不按后端名称分支，受影响 API 与交互测试通过。模板构建保持 Firecracker-only，不顺手重写构建系统。

## M3 生命周期与恢复协议

依赖：M1、M2；可在 Docker 前用 Mock 实现。

- [x] **M3.1** 定义 Freezing/Frozen/Unfreezing 转换与并发门禁。验收：重复、冲突、删除、请求取消和结果未知场景可收敛；现有 pause/resume 含义不变。
- [x] **M3.2** 引入版本化 Resident/Checkpoint 信封与后端解码分发。验收：v1 Firecracker 记录可读；未知 backend/schema 不误删；KVM/PVM 限制只用于相关 provider；敏感凭据不进入 payload。
- [x] **M3.3** 建立创建/冻结/解冻意图和对账接口。验收：持久化或底层操作失败时可补偿；区分运行实例不存在与后端失联；重连绝不补建原进程。
- [x] **M3.4** 按保留策略处理 shutdown，建立独占管理与资源所有权规则。验收：Firecracker 持久化暂停保持；resident Mock 不被 stop 或通用网络清理破坏；并发管理进程被拒绝。
- [x] **M3.5** 用 adapter 包裹现有捕获/发布输入，移出公共层 Firecracker-specific downcast。验收：快照 guard 持续至发布结束；startup recording、恢复、卷与缓存 GC 不回归；不更改现有仓库存量格式。

阶段门槛：故障注入与旧格式恢复测试通过，状态、路由、运行实例和记录的结果一致。

## M4 Docker 最小实现

依赖：M1 至 M3。先做专用方案中待验证项，按结果调整任务，不绕过失败的能力校验。

- [x] **M4.1** 验证专用 Engine、版本、cgroup v2、envd 入口、权限和网络规则组合，确定客户端依赖。验收：受控镜像能启动 envd；记录 engine/host 条件，不在生产 daemon 运行试验。
- [x] **M4.2** 实现 Docker provider 和窄 Engine 适配，包含身份、标签与镜像固定。验收：创建/启动/inspect/删除幂等；超时先对账；私有仓库凭证遵循运行用户配置且不进入容器。
- [x] **M4.3** 接入 envd、文件/进程交互和服务代理。验收：命令、退出码、流、文件和 HTTP/SSE/WebSocket 可用；镜像 VOLUME、非空扩展参数等首版不支持输入明确拒绝。
- [x] **M4.4** 实现 CPU、内存、PID、日志上限及准入。验收：实际限制生效，失败释放预留；指标为容器范围，不把 envd 看到的宿主机 /proc 数值误报为容器值；未支持磁盘配额显式说明。
- [x] **M4.5** 实现冻结/解冻、resident 重连与启动对账。验收：相同内存进程冻结后继续，AgentENV 重启后仍是同一容器与进程；Engine/主机重启后的状态丢失不会冒充成功恢复。
- [x] **M4.6** 实现 Frozen 删除/TTL 和正常关闭保留。验收：清理不依赖被冻结 envd；保留网络所有权；孤儿处理只作用于本节点管理的资源。
- [x] **M4.7** 完成网络及宿主权限隔离。验收：跨容器、宿主管理端点、DNS/IPv6 和拒绝策略测试通过；不支持规则在操作前拒绝。

阶段门槛：专用测试环境中完整生命周期和故障注入通过。Docker-only 节点无 KVM/ublk 可启动；不将开发原型视作可公开服务。

### M4 专用 Engine 复验

在专用 Linux VM 中运行 Engine，保持 Docker 的 bridge 防火墙管理开启。下面以
`10.240.1.0/24` 为示例，替换为测试 VM 内未占用的网段。安装宿主入站规则后
再配置 bridge 地址，容器分配范围与宿主地址分开。重建网络时重新配置地址。

```sh
export DOCKER_HOST=unix:///run/aenv-docker.sock
docker network create --internal --subnet 10.240.1.0/24 --ip-range 10.240.1.0/25 \
  --opt com.docker.network.bridge.name=aenv-isolated \
  --opt com.docker.network.bridge.gateway_mode_ipv4=isolated \
  --opt com.docker.network.bridge.enable_icc=false agentenv-isolated
sudo iptables -I INPUT 1 -i aenv-isolated -j DROP
sudo iptables -I INPUT 1 -i aenv-isolated -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
sudo ip addr add 10.240.1.254/24 dev aenv-isolated
```

在专用测试仓库中发布由 `images/docker-sandbox/Dockerfile` 构建的镜像，
使用它的 `registry/repo@sha256:…` 引用。以能访问测试 socket 的非
root 用户运行：

```sh
AENV_TEST_DOCKER_SOCKET=/run/aenv-docker.sock \
AENV_TEST_DOCKER_NETWORK=agentenv-isolated \
AENV_TEST_DOCKER_IMAGE="$TEST_IMAGE" \
  make test-docker-backend
```

## M5 API 与集群支持

依赖：M1 的 descriptor 后可设计；集成验收依赖 M3、M4。

- [x] **M5.1** 修改 OpenAPI 的 backend、能力、错误和冻结操作，更新生成代码。验收：旧请求默认 Firecracker，Docker 高级操作明确拒绝；新状态与旧 SDK 边界文档化。
- [x] **M5.2** gateway 提取 backend/来源约束，scheduler 心跳增加 ready backends/能力。验收：混合节点不误调度，未知能力不被当作支持；模板请求仍定位 Firecracker。
- [x] **M5.3** 更新资源投影和 roster。验收：Frozen 计入 active 预算且不重复计算；节点对账完成后才报告完整 roster；事件不能建立绑定。
- [x] **M5.4** 生成 protobuf 并验证 Rust/Go，覆盖滚动升级兼容。验收：旧心跳语义保持；旧节点不接 Docker 请求；后端暂不可用返回正确错误。

阶段门槛：单节点、Docker-only、混合集群三个部署场景均通过；默认 Firecracker 端到端行为保持。

## M6 发布与维护

依赖：M1 至 M5。

- [x] **M6.1** 补齐配置、能力矩阵、部署和故障恢复文档。验收：清楚区分服务容器部署与 Docker sandbox；列出记录版本、排空/回滚和持久化保证。
- [x] **M6.2** 完成新增 provider 检查表和可复用契约测试入口。验收：以未来完整 VM 的纸面适配复查接口，没有被强迫使用 envd、OverlayBD、IPv4 或 Firecracker 状态格式；不实现该 VM 后端。
- [x] **M6.3** 建立 Docker 测试任务与依赖隔离，完成适用的 Rust/Go 检查。验收：真实缺失项单独报告，CI 不触碰生产状态；不能用跳过硬件测试替代后端兼容验证。
- [x] **M6.4** 在真实仓库任务上测量创建、执行、冻结/解冻、占用与失败清理。验收：记录环境、样本及原始结果，不引用 DSec 数字当作本项目性能。
- [x] **M6.5** 核对基线、拆分 Conventional Commits，并按当前交付范围将分支推送到用户的 fork。

## 后续候选任务

以下不阻塞 Docker 首版，不得提前勾选为支持。

- [ ] **F1** Docker 文件系统环境保存、独立 artifact 格式、凭证清理和发布回滚。
- [ ] **F2** 托管卷与 attached drives 的容器适配，保留 exclusive/ro、上传屏障、fork 与 GC 约束。
- [ ] **F3** 任意 OCI 镜像的 envd 注入与入口兼容。
- [ ] **F4** cgroup 主动内存回收与 swap；基于测量再讨论容量折扣。
- [ ] **F5** 环境层组合与镜像按需加载，独立比较现有存储方案。
- [ ] **F6** QEMU 或其他第三后端的独立提案与实现。
- [ ] **F7** FnCall TaskExecutor 及任务池的独立设计。
- [ ] **F8** CRIU 等执行检查点实验；通过前不承诺 durable pause、live fork 或迁移。

## 检查与证据要求

文档变更检查 diff、链接、目录和示意命令。Rust 实现按范围执行窄测试、`make fmt`、`make clippy` 和相关测试；聚合测试不覆盖所有 crate。services 变更运行 `make -C services test`、`make -C services fmt-check vet`，涉及共享包在 services 中运行 `go test ./...`。OpenAPI 用 `make agentenv-server`，protobuf 用 `make -C services proto` 并同时验证 Rust/Go。

测试以非 root 身份运行，Firecracker 特权测试复用 Make runner。设置隔离的 `AENV_TEST_STATE_DIR`、`AENV_TEST_DEPS_PATH`，必要时设置 `AENV_CONFIG_PATH`；Docker 使用专用测试 Engine/VM、标签与网络。缺少 KVM、ublk、Docker、权限或服务时逐项记录。

## M1.1 Firecracker 行为基线

| 操作 | 迁移时保留的行为 | 代表测试 |
| --- | --- | --- |
| 创建与恢复 | Factory 从 OverlayBD 启动参数、已提交快照或 Firecracker paused payload 构建实例。启动和 readiness 成功后发布路由。恢复沿用 sandbox ID，失败退回 Paused 并允许重试。 | `build_from_paused_state_rejects_wrong_snapshot_type`、`resume_sandbox_wait_ready_failure_from_launch_rolls_back_to_paused_and_allows_retry` |
| 暂停与关闭 | 捕获 VM、内存及磁盘状态。Orchestrator 先持久化再发布 Paused，随后停止实例。持久化失败尝试恢复原实例，终止性失败撤销路由并清理。正常关闭走暂停保存，BuildKit worker 有独立清理路径。 | `pause_persists_before_publishing_paused_metadata`、`pause_persistence_failure_rolls_back_to_running`、`pause_terminal_failure_removes_sandbox_and_metrics`、`shutdown_pauses_running_sandboxes_and_rejects_new_lifecycle_operations` |
| 暂停记录 | v1 记录区分 Paused 与 Resuming。成功恢复后移除记录，产物按运行时引用管理。启动清理遗留 Resuming 与孤立产物。不同虚拟化模式的记录保持可见并拒绝恢复。 | `file_persister_round_trips_paused_record`、`resuming_records_are_cleaned_on_load`、`delete_record_removes_record_but_keeps_artifacts`、`paused_record_from_other_mode_is_visible_but_not_resumable` |
| 快照与模板 | 普通快照捕获后恢复源实例，捕获 guard 持有产物直至发布。模板用 `capture_to_dir` 保持 VM 暂停，随后停止 VM 并发布。普通 capture 的 rootfs 保持原格式，模板压缩按自身配置执行。 | `capture_snapshot_returns_snapshot_and_preserves_running_sandbox`、`capture_snapshot_recoverable_failure_rolls_back_to_running_and_allows_retry`，以及 [snapshot 集成测试](../../../tests/integration/snapshot.rs) |
| Fork | 源只捕获一次，并在启动子实例前恢复。子实例分别启动和报告结果，失败子实例清理资源，成功兄弟实例继续运行。 | `fork_sandbox_creates_running_children_from_one_source`、`fork_sandbox_keeps_successful_siblings_when_one_start_fails` |
| 卷与删除 | VolumeManager 管理预留、就绪和所有权。fork 为子实例复制独占卷并共享只读卷。删除先冻结并封存可写卷，失败可解冻或保留清理记录供重试。卷快照与 attached drive 分开记录。 | `volume_deletion_stop_failure_preserves_runtime_for_retry`、`volume_deletion_publication_and_terminal_cleanup_failures_are_retryable`、`frozen_volumes_survive_deletion_without_vm_snapshot` |

测试入口为 [Orchestrator 测试](../../../src/orchestrator/tests.rs)、[Factory 测试](../../../src/sandbox/firecracker/factory.rs)、[暂停记录测试](../../../src/orchestrator/persistence/file_backed.rs)、[模板 runner 测试](../../../src/template/runner.rs)和 [attached drive 集成测试](../../../tests/integration/snapshot_attached_drive.rs)。表中是已有测试覆盖点，执行结果见下方。

## Session 交接记录

每次结束追加一条，长期摘要保留在“当前进度与下一步”，避免新 session 需要重读全部聊天。

```text
日期与分支：
任务 ID 与状态：
改动文件及 commit 或 diff 范围：
验证命令与结果：
未运行检查及原因：
新增决策或设计调整：
阻塞项及所需条件：
下一步任务及入口：
```

### 2026 年 11 月 12 日

完成 M0.1、M0.2；创建分支，新增整体设计与 TODO，更新 Docker 方案的抽象边界及文档目录。文档尚未提交。已检查三份文档本地链接、代码围栏、行尾空白、目录入口及 42 个任务 ID 唯一性，`git diff --check` 通过；六个既有无关文件内容哈希保持一致。仅文档变更，未运行 Rust/Go 或硬件测试，无 issue/PR 发布。下一步为 M1.1，不在本 session 开始实现。

### 2026 年 11 月 12 日 · M1.1

- 基线为 `75100ce`，分支为 `codex/extensible-sandbox-backends`。本次更新本 TODO。
- 用 `rustc --edition=2021 --test src/module_cycles.rs` 独立编译运行已有测试，设置 `CARGO_MANIFEST_DIR` 为仓库根目录。4 项通过，含顶层模块无依赖环检查。
- `cargo fmt --all -- --check` 和 `git diff --check` 通过。
- 使用临时 `AENV_TEST_STATE_DIR` 与 `AENV_TEST_DEPS_PATH` 尝试 `cargo test -p agentenv --lib -- orchestrator:: sandbox::firecracker::factory:: template::runner:: module_cycles::`。退出码 101，`openssl-sys` 编译时找不到 OpenSSL 开发头文件和 pkg-config 描述。上述 Cargo 测试未进入执行。
- VM 和 ublk 集成测试未运行。设备节点存在，当前用户对 `/dev/kvm` 和 `/dev/ublk-control` 缺少访问权限，非交互式 sudo 要求密码。
- 下一步按 Makefile 的测试目录映射设置隔离的 `AENV_HOME_PATH`、`AENV_RUNTIME_PATH` 和 `AENV_DEPS_PATH`。在有 OpenSSL 开发依赖的环境补跑 Cargo 窄测试，在有设备权限的节点用仓库 runner 补跑 VM 集成测试。M1.2 先处理 BackendId 与显式 registry，并以现有 Firecracker 默认路径作为回归基线。


### 2026 年 11 月 12 日 · M1 实施

- 服务入口注入后端注册表。新增注册、就绪查询和按身份构建接口。旧冷启动和 v1 暂停记录仍选择 Firecracker。
- 将暂停、快照、fork 和卷操作迁移到可选能力 trait。现有调用入口转发到能力接口。注册表检查运行实例能力是否超出 provider 声明。
- Orchestrator 在开始暂停、捕获和 fork 前检查能力。API 在准备 fork 卷前检查 fork 能力。补充注册、Mock 能力差异和拒绝操作后的状态测试。
- 临时构建环境位于 `/tmp/aenv-build.dTh4kf`，可读取其中的 `env.sh` 复用依赖路径。窄测试输出位于该目录的 `test.log`。VM 测试仍需具备 KVM 和 ublk 访问权限的节点。
- `cargo test -p agentenv --lib -- orchestrator:: sandbox::registry:: sandbox::firecracker::factory:: template::runner:: module_cycles::` 通过，176 项通过、0 失败。测试使用隔离的 home、run 和 deps 目录。最终结果在 `/tmp/aenv-build.dTh4kf/final-test.log`。
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`、`cargo fmt --all -- --check` 和 `git diff --check` 通过。Cargo 单独报告依赖 `proc-macro-error2` 的未来兼容提示。
- 对照基线逐个核对了迁移的 8 个 Firecracker 方法体。现有并发暂停、恢复回滚、快照、fork、卷清理、旧记录和模块依赖测试均在上述测试范围内。
- M1.2 至 M1.4 验收完成。下一步从 M2.1 开始，优先梳理冷启动请求、`FreshSandboxBuildSpec` 与 `SandboxLaunchConfig` 的字段归属。

### 2026 年 11 月 13 日 · M2 实施

- M2.1：公共创建请求和启动配置携带后端 ID、版本和私有配置。Firecracker 将私有配置解码为强类型，拒绝未知字段、未知版本和来源冲突。
- M2.2：冷启动镜像由 registry 分派给 provider 准备。Firecracker 继续调用 ImageResolver。Orchestrator 先写入 Creating 记录并计入资源，再构建和启动运行时。启动前保护镜像引用，注册 handle 后移交保护。HTTP 创建任务持有待交接的卷预留，客户端断开后继续完成交接或清理。
- M2.3：日志、指标和 BuildKit 内部命令使用 SandboxInteraction。调用方克隆 adapter 后释放生命周期锁。Firecracker 的 envd adapter 保留命令和进程处理。模板内的进程和目录操作继续走 SandboxExecutor，卷同步是 Firecracker 内部操作。外部 SDK 的文件、命令和进程请求沿用 HTTP 代理，由运行时自己的服务处理。
- M2.4：后端通过可选地址提供 IPv4 服务路由。缺少路由的启动沿用清理路径。路由替换或移除会撤销旧代次的 HTTP/SSE 和 WebSocket 请求。BuildKit 使用运行时交互句柄，进程句柄复用 envd 的存活标记。
- M2.5：新增 `enabled_sandbox_backends` 配置，默认启用 Firecracker。根据已启用 provider 的要求初始化 VM 依赖。Mock 节点测试覆盖跳过主机初始化。
- 创建超时覆盖镜像准备和 readiness。Firecracker 启动若已进入设备分配，等待该调用交还资源后执行超时回滚。跨进程的创建意图和重启对账由 M3 处理。
- 验证：隔离目录中的 AgentENV 窄测试 548 项通过，0 失败，3 项需要网络权限的测试忽略。覆盖 Orchestrator、sandbox、HTTP/SSE/WebSocket 代理、创建 API、模板、BuildKit、setup 和模块依赖检查。全工作区全目标全功能 Clippy、格式与差异检查通过。
- 真实 Firecracker 启动、模板构建和设备回收的集成测试未运行。当前用户仍无法访问 KVM 和 ublk。Clippy 编译了这些测试目标。下一步从 M3.1 开始，并在具备设备权限的测试节点补跑 VM 集成测试。


### 2026 年 11 月 13 日 · M3 验收

- M3.1：内部冻结和解冻使用 Freezing、Frozen、Unfreezing。与删除共享实例操作锁。测试覆盖重复冻结、取消调用、与删除并发、未知结果重试及旧 pause 路径。
- M3.2：Checkpoint v2 按后端和 payload 版本解码。保留 v1 Firecracker 兼容。Resident v1 通过独立键空间保存实例身份和阶段。未知版本与无法解码的新 checkpoint 保留原记录和产物。KVM/PVM 校验限于 Firecracker checkpoint。
- M3.3：常驻实例的创建、冻结、解冻和删除写入阶段记录。观测结果不明确时保持路由不可用。启动通过 provider 重连原实例，区分已确认缺失和后端失联。失联阻止启动完成并保留记录供重试。
- M3.4：关闭会冻结并保留常驻实例。现有 Firecracker checkpoint 关闭路径继续生效。节点主目录的进程锁在主机资源初始化前获取。RocksDB 另保护记录库。存在常驻记录时跳过全局网络清理。
- M3.5：Firecracker 捕获对象携带 startup recording 工厂。公共发布流程持有捕获产物及其 lease，并调用工厂。已提交快照仓库格式保持兼容。
- 验证：隔离目录运行 Orchestrator、sandbox、snapshot、template、setup、代理和模块依赖测试，666 项通过，0 失败，3 项特权网络测试跳过。全工作区全目标全功能 Clippy、格式和差异检查通过。扩大测试范围时出现过一次 credential helper 脚本的 `Text file busy`，最终重跑通过。
- KVM 与 ublk 设备权限仍不足，真实 VM 集成测试待有权限的节点补跑。下一项是 M4.1。

### 2026 年 11 月 13 日 · M4 验收

- M4.1：在 QEMU 软件虚拟化的 Ubuntu 24.04 VM 内，以独立 socket 和数据目录运行 Docker Engine 29.1.3，使用 cgroup v2 和 overlayfs。以非 root 用户启动 Docker-only AgentENV，未使用 KVM 或 ublk。测试镜像使用 tools drive 0.1.1 的 envd 0.5.15。宿主共享 Engine 未用于试验。
- M4.2：运行操作使用 reqwest Unix socket API。首次拉取使用运行用户的 Docker CLI，实测私有 TLS 测试仓库经 `DOCKER_CONFIG` 调用 credential helper。容器固定到 Engine image ID。模拟 Engine 覆盖创建成功但响应失败、失联、身份变化和重复删除。
- M4.3：实测 envd 命令输出、退出码、文件上传下载和 HTTP/SSE/WebSocket。envd 使用 CHOWN、SETUID 和 SETGID 完成文件归属和任务用户切换，默认任务用户为 nobody。声明 VOLUME 的镜像和非空扩展参数被拒绝。
- M4.4：实测 CPU 配额产生节流、内存上限触发 cgroup OOM kill、PID 上限拒绝创建进程、22 MiB 日志触发两文件轮转。容器范围指标来自 Engine。准入拒绝后可在容器清理后重新创建。磁盘配额与磁盘用量指标不在首版范围。
- M4.5：实测冻结前启动的进程在解冻后保持同一 PID。AgentENV 正常关闭并重启后保留同一冻结容器和进程；关闭 live-restore 的测试 Engine 重启后，失效实例返回 404。模拟 Engine 覆盖进程身份变化。
- M4.6：实测运行态 TTL 删除、冻结态 TTL 删除、用户主动删除冻结实例及保留网桥。启动对账清除本节点孤儿容器，保留其他 owner 的容器。
- M4.7：实测容器间连接、宿主监听端口、外部 IPv4、外部 DNS 被拒绝。容器内 IPv6 关闭，检查了 seccomp、no-new-privileges、普通任务进程的有效 capabilities 和 Docker socket 的可见性。隔离网桥默认无宿主地址，需按上方步骤提供专用地址和入站防火墙；未配置的节点无法通过 envd readiness。
- 回归检查：Rust 窄测试 470 项通过、0 失败、4 项忽略。其中真实 Docker 测试在专用 VM 单独通过，另 3 项特权网络测试未运行。全工作区全目标全功能 Clippy、server 构建、格式和差异检查通过。真实 Firecracker 测试仍需要可用的 KVM 和 ublk。
- 下一步 M5.1。M4 的接入入口是 Docker-only 节点上的 `POST /sandboxes-cold`。混合节点请求级选择、公开冻结/解冻和集群调度仍由 M5 处理。


### 2026 年 11 月 13 日 · M5 实施与验证

- M5.1：冷启动请求增加 `backend`，省略时默认 Firecracker。模板创建允许声明期望的 backend，并校验模板来源。响应新增 `backend`、`capabilities` 和 `runtimeState`。旧 `state` 继续使用 running/paused，冻结相关状态映射为 paused。公开 `POST /sandboxes/{sandboxID}/freeze` 与 `/unfreeze`，重复调用幂等，保留原进程与 TTL。Docker 的 checkpoint pause/resume、snapshot、fork 和运行时网络修改等操作返回 501。
- M5.2：Gateway 为冷启动、模板和 builder 请求发送后端约束。Scheduler 按新心跳的就绪后端及能力筛选，再应用资源限制。未知能力不会满足请求，Docker-only 节点不参加 Firecracker CPU template 协商。Gateway 对创建体设 64 KiB 上限，超限返回 413。
- M5.3：Frozen、Freezing 和 Unfreezing 计入 active 实例、CPU 和内存，checkpoint Paused 单独计数。节点加载和对账后才发布完整 roster。存在不能读取的持久记录时报告不完整，Scheduler 跳过绑定对账。绑定由 assignment 和完整 roster 维护。
- M5.4：已更新 OpenAPI 及 Rust 生成代码，已生成 Go protobuf 并编译 Rust gRPC 客户端。旧心跳按 Firecracker 处理。新 Gateway 收到未确认显式 Docker 约束的旧 Scheduler 响应时返回 503。真实 Docker Engine 暂停服务后，节点撤下 Docker 就绪能力，Gateway 返回结构化 503。
- 实机使用专用 QEMU VM 内的 Docker Engine 29.1.3，运行真实 AgentENV、Gateway 和 Scheduler。验证 Docker-only 单节点和 Docker-only 集群的显式选择、公开冻结与解冻、原 PID 和到期时间不变、冻结预算、删除和 Engine 失联。混合集群使用真实 Docker 节点和发送旧格式心跳的 Firecracker 替身，验证默认创建及模板请求派给旧节点、显式 Docker 只派给 Docker 节点，以及按 ID 转发生命周期请求。
- Rust 回归测试 549 项通过，0 失败，4 项忽略。首轮有一项 Firecracker 能力断言需要随新增 Freeze 能力更新，另有既有网络并发测试触及默认 1024 文件描述符软上限；修正断言并将测试进程软上限调至 8192 后通过。全工作区 Clippy、Go 测试、Go vet、格式及差异检查通过。
- 阶段门槛仍待实机补验。当前宿主用户无法访问 KVM 和 ublk，非交互 sudo 需要密码。M5.4 的协议兼容已验证，真实 Firecracker 回归单独跟踪。下一步在具备设备权限的节点跑 Firecracker 默认冷启动、模板创建与 checkpoint pause/resume，再用真实 Firecracker 与 Docker 节点复验混合集群。

### 2026 年 11 月 13 日 · M6 交付与验证

- M6.1：[Docker 部署和运维](../deployment/docker-backend.md)包含能力矩阵、运行前提、记录版本、排空、回滚和恢复。配置参考列出 Docker socket、隔离网络、固定镜像和运行限额。
- M6.2：[provider 检查表](backend-provider-checklist.md)和 Mock/Docker 共享契约已交付。编排层现接受运行时主动关闭内置代理。运行中的无代理实例返回 501，缺失预期路由仍返回 502。Firecracker 和 Docker 继续要求各自的 IPv4 路由。
- M6.2 补验：两个编排测试通过 registry 注册 Mock，覆盖冷启动、fork、私有 checkpoint 暂停、文件持久化、重启解码与恢复，以及冻结、解冻、运行态和冻结态重连、删除。测试实例没有 IPv4、envd 交互或 OverlayBD 产物。现有 SDK 协议、共享缓存及已提交模板快照仍各有独立适配边界。
- M6.2 回归：Rust 库测试 1062 项通过、6 项忽略，全工作区 Clippy、格式、server 构建和文档构建通过。默认并发首轮有一项既有大请求代理测试超过 100 毫秒测试超时，该项单独运行及 4 线程全量复跑均通过。独立 Docker Engine 契约和新 server 的真实 API 冒烟通过，覆盖创建、文件上传、命令代理、冻结、解冻、删除及启动失败清理。Firecracker 实机复验继续见 M5。
- M6.3：`make test-docker-backend` 使用独立 Engine socket、网络和临时状态。专用 Ubuntu 24.04 VM 的 Docker 29.1.3 实测 1 项通过。独立 GitHub Actions job 通过 actionlint，尚待远端首次运行。Rust 库测试共 1059 项通过、6 项忽略，CLI 137 项通过。全工作区 Clippy、Rust 格式、Go 测试、格式和 vet 通过。Firecracker 回归单独记录。
- M6.4：[性能记录](docker-backend-performance.md)包含固定 AgentENV 源码的 10 次连续样本和 3 次启动失败。预加载镜像时创建中位数 5.79 秒，仓库检查 7.84 秒，冻结 881 毫秒，解冻 501 毫秒，删除 2.96 秒，冻结内存 32.64 MiB，失败清理 8.14 秒，3 次失败均无残留。
- M6.5：交付分支 `codex/docker-backend` 基于 upstream `fb3d97f`，按设计、实现、CI、性能、文档及 M6.2 补验拆分。原有 benchmark 提交和无关工作区改动未随分支推送。Docker 实测在开发分支完成。
- M5 补验：开发宿主的 KVM 和 ublk 对当前用户不可用。专用 QEMU TCG VM 内的嵌套 KVM 能创建 VM，ublk 能启动并分配设备。默认 CPU template 协商遇到不支持的 CPUID leaf；在该测试 VM 暂停协商后，Firecracker 接受 `InstanceStart`，但默认冷启动、延长至 125 秒的冷启动及 `fc::microvm_lifecycle_and_snapshot_preserve_disk_state` 均未等到 envd 就绪。该结果未定位到生产环境的根因。
- M5 混合集群补验：两个真实节点均在 Gateway 列为就绪。显式 Docker 请求通过 Gateway 完成创建、冻结、解冻、执行和删除。默认请求进入真实 Firecracker 节点，Gateway 返回 504，节点日志确认 envd 等待超时。真实 Firecracker 模板和 checkpoint 未进入验证步骤。下一步在原生 KVM/ublk 主机上用默认 CPU template 配置补跑冷启动、模板、checkpoint 和双节点端到端。
