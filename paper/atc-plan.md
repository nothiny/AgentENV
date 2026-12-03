# ATC 投稿计划：论文主线与主实验（2026-12-03 修订，距截稿约 40 天）

> 本版合并了三份材料：
> - 我 12/03 写的初版计划（真实 RL trace 驱动的回放、停放）；
> - 你的《论文故事线与全景实验方案》；
> - 之后几轮讨论的结论：收窄范围、把热集懒恢复纳入主线、支柱四降级。
>
> 现有数据（`paper-positioning-v2.md` §3–5、`/state/bench/*`）只作为微基准和动机，主结果在新机器上重新跑。

---

## 1. 论文主线

### 1.1 一句话

**把快照页按 `MAP_PRIVATE` 文件页映射进沙箱（file-backed lineage）。这一个表示决定带来三个收益，也带来两个必须解决的代价。解决之后，容器沙箱在多代分支下既保持语义正确，性能也不退化，而且不需要 KVM。**

### 1.2 靶子：从"单层星型拓扑"到"多代谱系树"

**已有工作的假设：** 已有 C/R 工作都建立在单层星型拓扑上：一个模板快照，克隆出 N 个短命实例，用完即销毁。这类工作包括 Catalyzer、REAP、FaaSnap、Medes、TrEnv 和 Replayable Execution。

**agentic 负载的实际情况：** GRPO 组采样、树搜索、投机执行回滚、长会话，它们的状态是一棵多代演化树：

- 沙箱里常驻大内存进程，例如 IPython/Jupyter kernel、语言服务器、测试框架、数据库；
- 每一步同时改内存、rootfs 和卷；
- 要反复 fork、pause（释放内存）、resume、打增量快照，并且要能在别的节点上恢复，包括没有 `/dev/kvm` 的 K8s 或 Slurm 节点。

**把容器 + CRIU 直接用在谱系树上会遇到三个问题：**

1. **内存拷贝。**
   - 原生 restore 全量拷贝内存。
   - `--lazy-pages`（userfaultfd）是把页 `UFFDIO_COPY` 进各自的匿名页，跨沙箱无法共享。
2. **语义不闭合。** 改成 `MAP_PRIVATE` 映射 dump 文件后，又会出三种错：
   - `MADV_DONTNEED` 的语义反转：匿名内存上会清零，文件映射上却重新暴露快照的旧数据；
   - VMA 分裂后，`mremap` 失败；
   - 重转储时，maps 指向宿主快照文件，soft-dirty 可能误判。
3. **性能不闭合。**
   - 每代随机写比例为 $\epsilon$ 时，连续 $M$ 页在 $d$ 代后仍完整的概率是 $(1-\epsilon)^{Md}$。
   - 取 $\epsilon=1\%$、$M=64$，第 4 代只剩约 7.6%：映射基本退化成复制，恢复随代数变慢，还会周期性全量重转储。
   - 实测 0004 之前约 75% 的页退回复制。

### 1.3 一个表示，三个收益（论文的骨架）

| | 收益 | 代价及解决 | 章节 |
|---|---|---|---|
| ① | **跨沙箱共享物理页**，不需要活着的父进程 | 语义不闭合 → 解决：<br>• 区间相交的 seccomp `MADV_DONTNEED` 守卫（TSYNC，带魔数标记，可以自剥离）<br>• `VMA_SHARE_SPLIT` 两跳重映射<br>• 反向匿名化（`--share-images-root`）加 `--share-stamp` 四元组信任戳 | §4 |
| ② | **多代演化只叠加脏页** | 性能不闭合（碎片化） → 解决：<br>• 根锚定映射（0004，FUSE 根上跳过）<br>• 后台非阻塞链合并（0005，`adopt_merge` 硬链接重挂） | §5 |
| ③ | **免费的工作集追踪**：pagemap 里 `PM_PRESENT & PM_FILE` 的页，就是该分支实际读过的页 | 无额外代价 → 用途：<br>• 跨节点懒恢复按热集优先拉取：P0 热区（拉回后预读进 page cache），P1 本层，P2 祖先层<br>• 同租户共享 page cache | §6 |

**③ 和 REAP、FaaSnap 的区别**正好落在谱系主题上：

- 它们只在模板上单独记录一次工作集，需要额外的记录过程，而且有开销；
- 谱系树里，每一代、每个分支的工作集都在漂移；
- 我们每次 capture 都零开销地重新采集，所以每个快照带的是自己分支的热集。

### 1.4 状态模型与"支柱四"的位置

沙箱状态 = (M, R, V, I)：内存、rootfs、卷、身份。"闭合"要求每个谱系操作对这四样同时成立。§4–§6 处理 M。R、V、I 靠以下机制闭合，**它们不作为独立贡献**：

- **单冻结窗口原子切片：** 在一次冻结窗口内依次完成 CRIU dump → syncfs + FIFREEZE → OverlayBD seal/restack → thaw，保证内存和块设备来自同一瞬间。
- **身份重定基：** idmap 挂载，加 CRIU `--userns-base`，把快照恢复到另一个 65536 宽的 uid 区间。

写法：§3 用一节交代模型和不变量，细节放 §7 实现。只有 `--userns-base` 的跨 uid 区间恢复（未见先例）作为贡献列表的最后一条，一句话带过。证据只需要两样：

- DBVol 的一致性检查（见 Exp-4）；
- userns 和 idmap 的开销（见 A5）。

### 1.5 定位与诚实边界

- **对 Firecracker：** 卖点是不需要 KVM，以及高并发下的密度。低并发时单次延迟 FC 占优（resume 112 对 354 ms），论文里如实承认，并在主图里保留交叉点。FC 的 guest 内部 madvise 碰不到宿主映射，所以没有"语义不闭合"问题。这一点要主动说明：这三个问题是容器路线特有的，我们解决它们，是为了在不需要 KVM 的同时拿到 microVM 那样的分支能力。
- **Related work 必须覆盖：**
  - Catalyzer、REAP、FaaSnap、Medes、TrEnv、MITOSIS、Replayable Execution；
  - **gVisor checkpoint/restore**（同样不需要 KVM）；
  - DeltaBox、BunshinRL（依赖活着的模板进程，或者改内核）。
- **数字纪律：**
  - 对 FC 的内存优势约 2 倍（每实例 37 对 72 MiB），**不是 8–38 倍**；38 倍是相对普通 CRIU（1029 MiB）。
  - "双重 page cache 税"、`mapped_ratio > 99.9%`、代码行数，都先测再写。
  - 全量重转储尖峰实测是 2.2–2.5 s。
- **候选题目：** *Arbor: Closed, Zero-Copy Container Lineage for Branching Agentic Sandboxes*。不用 "Algebraically Closed"。

### 1.6 贡献列表（预期）

1. 指出多代谱系负载下容器 C/R 的语义不闭合和性能不闭合问题，并给出碎片化模型。
2. 闭合的零拷贝共享页 C/R（§4）。
3. 有界的谱系演化：根锚定映射和非阻塞合并（§5）。
4. 由 MMU 页表免费得到的分支热集，以及基于它的跨节点懒恢复（§6）。
5. 实现：不改内核、不需要特权（userns，跨 uid 区间恢复）；用真实 RL rollout trace 做端到端评估。

### 1.7 12 页正文结构

| 章节 | 页数 | 内容 |
|---|---|---|
| Abstract | 0.25 | |
| §1 Introduction | 1.25 | 谱系树、不需要 KVM 的需求、三个问题、一个表示三个收益、贡献 |
| §2 Background & Motivation | 1.5 | 星型拓扑对比谱系树；动机实测 A1（Copy、UFFD、Reread 的内存与正确性）和 A2-naive（链越深越慢、有尖峰） |
| §3 Overview & State Model | 1.0 | (M, R, V, I) 模型、操作原语、闭合不变量、架构图；原子切片和身份重定基各一段 |
| §4 Closed Shared-Page C/R | 2.0 | 守卫、两跳重映射、反向匿名化与 share-stamp |
| §5 Bounded Lineage Evolution | 1.5 | 碎片化模型、根锚定映射、非阻塞合并 |
| §6 Hot-Set Lazy Lineage | 1.25 | pagemap 热集、内容寻址层、三级优先拉取与 page cache 预热 |
| §7 Implementation | 0.5 | Rust server 与 CRIU patch 规模（实测行数）、ublk/OverlayBD、冻结窗口顺序、idmap |
| §8 Evaluation | 2.25 | 见第 3 节 |
| §9 Discussion & Related Work | 0.5 | |

---

## 2. 开发清单（第 1 周内完成）

**已完成（12/03，未提交）：**

- seccomp 守卫改为区间相交判断；
- 不重叠时直接移动（修复 can't move a piece）；
- lazy 链的 adopt 重新对准链接并 pin 住层；
- 快照 rebase 用 scope 后的 key；
- FC 子沙箱 PSS 漏采；
- E4、E13、E14 的统计问题；
- RL 的 pyc 问题；
- analyze 的 FC 比值；
- `BENCH_POOL_LOW`；
- E0 镜像预热。

> 你方案 2.1 里的 Bug 1、3、5 和镜像预热都在其中，不用再做。

**要新增的：**

| # | 内容 | 位置 | 规模 |
|---|---|---|---|
| D1 | 提交 12/03 的修复：代码到 `container-backend`，脚本到 `bench` | git | 0.5 天 |
| D2 | 热集开关 `dump_lazy_hotset`：nohot 传空热集；**stale 模式**用根快照的热集 | `cfg.rs`、`dumps.rs:396` | 0.5 天 |
| D3 | `--no-share-root-map`（CRIU 0004）和对应的 Rust 配置 | patch 0004、`bundle.rs` | 1 天 |
| D4 | 在 `samples.jsonl` 里统计 `mapped_ratio`（从 restore.log 汇总 `nr_mapped`、`nr_overlaid`、`nr_share_read`） | `experiments.py`、`rl.py` | 0.5 天 |
| D5 | **带 think time 的 trace 格式**、转换器、开环回放器 E15（组结构、同步或异步到达、停放策略、内存预算） | `rl.py` 或新建 `trace.py` | 3 天 |
| D6 | 运行时负载 3 种：Python/Jupyter、Go（gopls）、jemalloc 或 JVM；外加 DBVol | `workloads/` | 2 天 |
| D7 | 跨节点脚本 E16：MinIO 加两个 server，`tc netem` 控制延迟和带宽 | `multinode.py` | 1.5 天 |
| D8 | CT-uffd 对照组，**限 2 天**，见下方说明 | `runtime.rs` | ≤2 天 |
| D9 | `setup.sh`、每个结果目录的 `manifest.json`、自动出图 `plots/` | `scripts/benchmark` | 1 天 |

**D8 说明（CT-uffd）：**

- **现状（12/03 在 yzd_106 上查过）：**
  - 在 dev 容器里以 root 运行时，CRIU 的 `uffd` 和 `uffd-noncoop` 都可用。
  - 但宿主机 `vm.unprivileged_userfaultfd = 0`，我们的 CRIU 也没有用 `UFFD_USER_MODE_ONLY`。
  - userns 沙箱里的 userfaultfd 是被恢复的进程自己创建的，它们在初始 user namespace 里没有 `CAP_SYS_PTRACE`，预计会得到 EPERM。
  - 结论：**在我们的部署约束（非特权 + userns）下，CT-uffd 大概率跑不通。**
- **对论文的影响：** 不大。
  - CT-uffd 只出现在 A1 的动机对比里，主图不依赖它。
  - "`UFFDIO_COPY` 拷进各自的匿名页，无法跨沙箱共享"是由语义决定的。
  - "需要特权或修改 sysctl"本身就是支持我们主线的论据。
- **测量方案（只在新机器上做；yzd_106 不用 `--privileged`，也不碰特权容器）：**
  1. **首选：** 特权容器，加不开 userns 的 profile。恢复进程以真正的 root 运行，uffd 可用。同样条件下也要测一组 Ours 的 CT-share（不开 userns），保证两边可比。
  2. **或者：** 把宿主机 sysctl 设为 `vm.unprivileged_userfaultfd=1`，再开 userns 测，这样和 CT-share-u 的条件更接近。这是全局设置，要在新机器上明确决定后再改。
  3. **都做不通时：** 不经过 server，直接用 CRIU 的 `lazy-pages` 把同一个 1 GiB 进程恢复 N 次，测总 PSS，证明内存随 N 线性增长。约半天。
  4. **最差情况：** 只做定性论证，引用 REAP 和 FaaSnap 报告的内存行为。
- **论文写法：** "在我们的部署约束（非特权、userns）下，CRIU lazy-pages 不可用；为了对比，我们在放宽约束（特权、无 userns）的条件下测量它。"

**暂不做：** Bug 4（有子进程时不共享）。先用 D4 在真实负载上统计覆盖率。大内存进程通常是叶子进程（例如 ipykernel），可能根本不受影响。真受影响时再改，而且必须处理三件事：子进程从父进程继承来的 VMA（`vma_inherited`）、守卫要覆盖子进程（TSYNC），以及"边界完全相同的继承不会被裁剪"这一点要验证。

---

## 3. 实验设计（12/03 晚修订：吸收 V1–V5 实测与 trace 方案）

> 本节是主实验和消融的**执行规格**。每个实验写明：要回答的问题、负载、对比配置、自变量与取值、固定参数、步骤、指标定义、轮数、出图形式、成立判据、依赖的修复或开发、预计耗时。
> 实验编号：Exp-* 是论文主实验，A* 是消融和微基准，E* 是 bench 框架里的实验 id（`run.sh OUT E? PROFILES ROUNDS -- 参数`）。
> 标注 **【待开发】** 的参数或开关在 bench 里还没有，标注 **【依赖 V?b】** 的实验要等对应修复验证通过。

### 3.0 第一周实测对实验设计的约束（必须先读）

| 来源 | 实测 | 对实验设计的影响 |
|---|---|---|
| V1 | 合成负载 mapped_ratio 95–98%；真实运行时 py 66–72%（真实脏页）、go 降到 77.5%（EINVAL 后回退到 mmap，导致碎片化）、pyjemalloc 33–44%（尺寸类空洞） | 映射率和"碎片化损失"要**分开报告**；修复问题 4（空洞填充）、6（VMA 合并）之后，A6 要做修复前后对比 |
| V2 | Go 的 ΔRSS ≤ 0.2%，代价转移到 VMA 碎片化；**问题 10：链合并之后，合并出的镜像是该沙箱私有的，PSS 跳到接近 RSS** | Exp-1 的停放会频繁触发合并：问题 10 不解决，停放后的密度优势会流失。Exp-1 和 A7 都要单独测"合并后的共享" |
| V3 | 每秒 14–15 次恢复，约 70 ms 串行，`spawn_ms` 膨胀；档与档之间 warm pool 来不及补满（问题 11） | Exp-1 的规模上限 ≈ 恢复吞吐 × 每步周期；所有并发扫描**每档之间要等池子补满**；新机器先做 A4 定位 |
| V4 | 就绪前全量拉取；hot 比 nohot 慢 10 倍；召回和精度被 fault-around 放大 | Exp-3 **依赖 V4b**（问题 12a、12b、12c）；召回和精度改按拉取块计算，并对照负载自己记录的访问集 |
| V5 | userns 下不带标志的 userfaultfd 返回 EPERM | CT-uffd 不做定量，A1 里做定性说明（D8 已放弃） |
| trace R0 | R2E 沙箱没有常驻进程，等 LLM 时 anon 可能只有几十 MB | 回放分 **stateless 和 stateful 两种运行形态**（见 3.2） |

### 3.1 对比配置（与 `profiles.py` 对应）

| 论文里的名称 | profile / 设置 | 含义 | 用在 |
|---|---|---|---|
| **Ours** | `CT-share-u` | 共享页 + 守卫 + 根映射 + 非阻塞合并 + userns | 全部 |
| Ours-chain | `CT-share-u` + `--set snapshot_dump_layout=chain` | 快照按链分层存储，供跨节点和树搜索使用 | Exp-2、Exp-3 |
| Ours-nohot | Ours-chain + `--set dump_lazy_fetch=true --set dump_lazy_hotset=false` | 懒加载，不带热集 | Exp-3 |
| Ours-stale | 同上，用根快照的热集（由 hotset 负载构造） | REAP 式"只在模板上记录一次" | Exp-3 |
| Ours-hot | `dump_lazy_fetch=true`，`dump_lazy_hotset=true` | 完整系统 | Exp-3 |
| Eager | Ours-chain，不开懒加载 | 先整条链拉完再恢复 | Exp-3 |
| Naive | `CT-share-u-naive` | 没有根映射，也没有合并 | A2 |
| Rootmap | `CT-share-u-rootmap` | 有根映射，没有合并 | A2 |
| Sync-merge | Ours + **【待开发】** `dump_merge_blocking=true` | 合并期间阻塞 capture（非阻塞合并之前的行为） | A2 |
| Copy | `CT-runc-u` | 普通 CRIU 拷贝恢复 + userns | 全部 |
| Reread | `CT-reread` | 共享页，不加守卫（只用来测量，会损坏分配器） | A1、A6 |
| Ours-nouserns | `CT-share` | 关闭 userns | A5 |
| Nopre | `CT-nopre` | 不做 pre-dump | A3（可选） |
| FC | `FC` | Firecracker 部署形态 | Exp-1、Exp-2、Exp-4、A1 |
| Cold | E15 `--start cold` | 每个 episode 冷建容器并跑 setup，不用快照 | Exp-1 |

CT-crun、CT-share-crun、CT-uffd 不进正文。

### 3.2 负载

**W-Trace（主负载，trace 那边的 session 负责采集）**

- 采集轮次（rLLM + R2E-Gym，DeepSWE 配方，单个 8 卡节点）：

| 轮 | 策略模型 | 模式 | 任务 × G | 用在 |
|---|---|---|---|---|
| R0 pilot | DeepSWE-Preview | 同步 | 1 × 8 | 验证钩子和内存采样 |
| R1 主 trace | DeepSWE-Preview | 同步 | 50 × 8 | Exp-0、V6、Exp-1（同步） |
| R2 | DeepSWE-Preview | 异步 | 32 × 8 | Exp-1（异步） |
| R3 | Qwen3-32B | 同步 | 32 × 8（与 R1 前 32 个任务相同） | 训练前后策略的对比（敏感性） |
| R4（可选） | DeepSWE-Preview | 同步，每副本 16 并发 | 16 × 8 | think time 随推理负载的变化 |
| T5（可选） | DeepSWE-Preview | **分叉式 rollout**：每 5–10 步 fork 成 m=2–4 份，深度 ≤ 5 | 32 × 分叉 | Exp-2 的真实树形 |

- **两种运行形态**（回放时选，同一份 trace）：
  - `stateless`：按 R2E 原样，每步起一个一次性进程（`docker exec` 语义）。代表 R2E、SWE-Gym 这类评测式 scaffold。
  - `stateful` **【待开发：E15 `--runtime-form`】**：沙箱里常驻一个 IPython kernel（导入仓库的主包）和一个持久 bash。每步动作照常执行，文件系统的效果相同。代表 OpenHands、E2B、Code Interpreter 这类常驻 kernel 的 runtime。
  - 两种形态都报告。论文里写明：动作和时间来自真实 RL rollout，运行形态是另外指定的。
- **分叉 trace：** 没有 T5 时，从 R1 的组内公共前缀推导出前缀树，在分叉点 fork（论文写作"derived from real rollout prefix structure"）。

**W-Zoo（E18，运行时与正确性）**

- py（glibc + CPython）、pyjemalloc（`LD_PRELOAD` jemalloc）、go。V1b、V2b 修正了负载：Python 摘要改成增量计算；shrink 后调用 `malloc_trim(0)`；jemalloc 加 `background_thread:true,dirty_decay_ms:0`。
- **【待开发】** DBVol：PostgreSQL 持续写卷，WAL 放在卷上；检查 fork 之后的子沙箱满足"内存计数 = WAL 最后序号"。

**W-Synth（合成负载）**

- `pattern.c`、workset：1 GiB 工作集，按比例随机写或按步长写。只用在 A1–A5 和动机图。

### 3.3 指标定义（所有实验统一）

| 指标 | 定义 | 采集位置 |
|---|---|---|
| PSS | 沙箱所有进程 PSS 之和。**论文里内存一律用 PSS**，因为 memcg 不计入共享的页缓存 | `probe.sandbox_memory` |
| 节点内存 | 所有沙箱 PSS 之和 + server 进程 + dump cache 的页缓存 | `probe.node_sample` |
| mapped_ratio | mapped / (mapped + overlaid + read) | restore.log 的 `nr_*`，samples 里的 `share_*` |
| 碎片化损失 | read / (mapped + read)：本来能映射，却因段太短只能读入的比例 | 同上 |
| 共享度 | 1 − Σ私有页 / Σ RSS | smaps |
| 恢复时延 | API 返回时间；**就绪时延** = 第一条命令能执行的时间（`first_exec_ms`） | server |
| 附加延迟 | 回放中每一步"动作到达 → 执行开始"的时间，包括 resume、排队和 launch | E15 |
| step 膨胀 | 实际训练步墙钟 / 零环境开销的理想墙钟 − 1 | E15 |
| 正确性 | fingerprint oracle 一致率、`checks.jsonl` 失败数；**任何一项不是 100% 都不能入图** | 全部 |

**统计：** 正文的点都是 ≥ 3 轮（prod 用 5 轮）的中位数，误差棒为 95% bootstrap 置信区间。不跨轮挑选。各系统按轮交替执行（A B C A B C）。

---

### 3.4 主实验

#### Exp-1 真实 trace 驱动的节点容量（主图 1）

**要回答的问题：** 给定节点内存预算，用真实 RL rollout 的时间特征回放，各系统能同时撑起多少 episode？代价（每步附加延迟、训练步膨胀）是多少？

- **bench：** E15（`aenvbench/replay.py`）
- **负载：** R1（同步）、R2（异步），形态 ∈ {stateless, stateful}
- **对比：**
  - Ours：τ=∞（不停放）、τ=2 s、τ=10 s、τ=0（每次等待 LLM 都停放）；
  - Copy：τ=10 s；
  - FC：τ=∞（FC 的 pause 不释放内存，所以只做常驻）；
  - Cold：每个 episode 冷建。
- **自变量：**
  - 节点上的并发 episode 数 N = 16, 32, 64, 128, 256（用 `--trainers` × `--groups-per-step` × G 组合出来；上限按 3.0 里 V3 的规律估算）；
  - 内存预算 M ∈ {32 GiB, 64 GiB, 不限} **【待开发：用 cgroup `MemoryMax` 限住 server，禁用 swap】**。
- **固定参数：** G=8，`--think-scale 1`，`--start snapshot`，`--oracle-every 8`，`--net-steps run`；每次回放的 trace 窗口取 20 分钟（`--time-limit-s 1200`）。
- **步骤：**
  1. E0 预热镜像；
  2. 每个任务准备好 S0；
  3. 按 trace 回放；
  4. 每 10 s 采一次节点内存；
  5. 每档之间等 warm pool 补满（问题 11）。
- **指标：**
  - 训练步墙钟和 step 膨胀（同步）；
  - steps/s 和 episodes/h（异步）；
  - 附加延迟的 p50 和 p99；
  - 节点内存的峰值和时间平均（PSS 口径）；
  - 停放次数、恢复次数、恢复排队时间；
  - OOM 和 5xx 次数；
  - mapped_ratio 和共享度随时间的变化；
  - 磁盘写入字节数。
- **出图：**
  - (a) 横轴 N，纵轴节点内存，每个系统一条线；
  - (b) 横轴 N，纵轴 p99 附加延迟；
  - (c) 在预算 M 下、满足 p99 附加延迟 < 1 s 时的最大 N（柱状图）。
  - stateless 和 stateful 各画一组。
- **成立判据：** stateful 形态下，Ours（τ=2–10 s）在预算 M 下的最大 N ≥ 2 × FC，且 p99 附加延迟 < 1 s。stateless 形态下，常驻的 Ours 的内存低于 FC（预期优势来自 FC 的 guest 内存）。
- **补充图：** `--think-scale` ∈ {0.1, 0.25, 0.5, 1, 2}，画出停放收益消失的边界；R3 和 R4 作为敏感性分析。
- **依赖：**
  - V6 成立（空闲比例 ≥ 50%）；
  - V3 定位（决定 N 能扫到多大）；
  - **问题 10 的决定**（合并之后是否仍然共享）；
  - E15 的 stateful 形态和 MemoryMax 两项开发；
  - R1、R2 采集完成。
- **耗时估计：** 5 档 N × 2 档 M × 约 7 个配置 × 2 种形态 × 3 轮 × 20 分钟 ≈ 140 小时。**需要裁剪：** prod 只跑 M=64 GiB 一档、stateful 为主、stateless 只跑 Ours 和 FC，约 35 小时；分到 3 台机器上，约一晚。

#### Exp-2 多代分叉：树搜索与分叉式 rollout（主图 2）

**要回答的问题：** 在多代 fork、pause、resume、snapshot 交替进行时，各系统的操作延迟和存储是否随代数和树规模保持有界，并且始终正确？

- **bench：** E12（树），T5 trace 到位后改由 E15 驱动分叉式回放 **【待开发：E15 支持 fork 事件】**
- **负载：** R1 的动作（stateful 形态）；T5 的真实树（如果有）；W-Zoo 的 py 作为对照（V1b 之后）。
- **对比：** Ours-chain、Naive、Copy、FC。
- **自变量（两种树形）：**
  - 窄深树：depth=8，branch=2，回溯概率 0.3，max_live=16；
  - 宽树剪枝：depth=5，branch=4，回溯概率 0.4，max_live=24。
- **固定参数：** 每个节点执行 3 个动作，随机种子 1–5（每轮一个）。
- **步骤：**
  1. 按树形展开：被选中的节点 fork，未选中的 pause；
  2. 按回溯概率回到某个已 pause 的节点，resume 后继续展开；
  3. 每层随机挑一个节点打快照并 launch，校验状态；
  4. 最后抽 3 个叶子，用线性重放 oracle 校验。
- **指标：**
  - 每层 fork、pause、resume、snapshot 延迟的 p50 和 p90，以及它们随深度的斜率；
  - 父沙箱冻结时长；
  - 累计存储 `tree_store_mib` 和 dump cache；
  - 每个保留状态平均占用的存储（"保留 1000 个中间状态的成本"按此外推）；
  - 活跃节点的总 PSS；
  - oracle 一致率（必须 100%）；
  - 父沙箱删除后，子节点仍可恢复（检查项）。
- **出图：**
  - (a) 横轴深度，纵轴 resume 和 fork 的延迟（Naive 随深度上升，Ours 平坦）；
  - (b) 横轴保留的状态数，纵轴累计存储（Ours 对 FC 全量快照）。
- **成立判据：**
  - Ours 的 resume p50 在深度 8 时比深度 1 增加不超过 20%；
  - 存储增长与写入量成正比，相对 FC 全量快照至少省一个数量级；
  - 正确性 100%。
- **依赖：** V1b（真实运行时的映射率）；T5 可选。
- **耗时估计：** 2 种树形 × 4 个配置 × 5 轮 × 约 15 分钟 ≈ 10 小时。

#### Exp-3 跨节点热集懒恢复（主图 3）【依赖 V4b】

**要回答的问题：** 冷节点启动一个多代快照时，按热集优先的懒恢复能否显著缩短就绪时间和首步耗时？每代重新采集热集，是否优于只在模板上记录一次（stale）？

- **bench：** **【待开发 E16】**（以 `multinode-chain.sh` 和 V4 的 `hotset.sh` 为基础，改写成 bench 实验）
- **环境：** 首选两台真机加一台 MinIO；用 `tc netem` 设延迟 {2 ms, 20 ms} × 带宽 {1 Gbps, 10 Gbps}。不得已时同机模拟，用 `AENV_TEST_DUMP_RANGE_DELAY_MS`，并在论文里注明。
- **负载：** 访问稀疏的工作集：常驻进程加载 1 GiB，每步只访问其中约 10–15%。用 V4 的 hot 负载（有自己记录的访问集，可以作为真值），外加一个真实负载（stateful 形态的 kernel 加 R1 的动作）。
- **对比：** Eager、Ours-nohot、Ours-stale、Ours-hot。
- **场景：**
  - 冷节点：A 演化出 S0→S3 并发布；B 清空缓存后并发 launch 16 个 S3，每个一就绪就执行第一步；
  - 半暖节点：B 已缓存 S0 和 S1；
  - 接力（可选）：A→B→A 交替改写。
- **指标：**
  - 分段耗时：元数据与拉取、CRIU restore、首步执行（含远程缺页等待）；
  - 就绪前拉取的字节数，以及 16 并发时的总下载量；
  - demand 与 prefetch 字节数；
  - **按拉取块计算的召回和精度**（对照负载记录的访问集，排除 fault-around 的影响）。
- **出图：**
  - (a) 分段堆叠柱：4 个配置 × 2 个场景（20 ms 档）；
  - (b) 召回和精度（hot 对 stale）；
  - (c) 横轴延迟或带宽，纵轴就绪时间。
- **成立判据：** Ours-hot 的就绪时间 ≤ 0.5 × Eager，首步完成时间不劣于 nohot；hot 的召回比 stale 高 ≥ 15 个百分点。
- **降级预案：** 到 12/12 V4b 仍不达标，§6 降级为"热集零开销采集与准确性"，只保留 (b)，不声称加速。
- **耗时估计：** 4 个配置 × 2 个场景 × 4 档网络 × 3 轮 × 约 3 分钟 ≈ 5 小时，外加两台机器的部署。

#### Exp-4 运行时与正确性（正文小表）

**要回答的问题：** 在真实运行时上，共享页的密度、恢复延迟和映射率怎样？守卫有什么副作用？语义是否完全正确（包括卷）？

- **bench：** E18（zoo），加 DBVol **【待开发】**
- **负载：** py、pyjemalloc、go（V1b、V2b 修正后的版本）、DBVol。
- **对比：** Copy、Reread、Ours、FC。
- **固定参数：** `--mib 1024 --samples 6`，每个运行时 launch 4 个实例；DBVol 在持续写卷期间 fork 成 4 个。
- **列：**
  - launch 后每实例 PSS，以及第 5 轮之后的 PSS（含合并之后）；
  - 恢复时延和就绪时延；
  - mapped_ratio 和碎片化损失（修复前后各一列，与 A6 对应）；
  - 守卫拒绝 madvise 的次数（**【待开发】**：从守卫的计数或 strace 采样）；
  - shrink 时相对 Copy 的 ΔRSS；
  - 正确性：堆状态一致；DBVol 的 WAL 连续、计数一致。
- **Reread 那一列：** 用 `pattern.c` 确定性地复现脏读，说明为什么需要守卫。
- **成立判据：**
  - 修复后，3 种运行时在 launch 时的 mapped_ratio ≥ 90%；
  - 第 5 轮时的碎片化损失 ≤ 10%；
  - 正确性 100%。
- **依赖：** V1b（问题 4、6）和 V2b。
- **耗时估计：** 4 个配置 × 3 轮 × 约 20 分钟 ≈ 4 小时。

---

### 3.5 消融与微基准

#### A1 恢复机制对比（动机图 + §4）

- **问题：** 拷贝恢复、共享页（不加守卫）、共享页加守卫（Ours）、FC，在恢复时延、内存和正确性上各是什么样？
- **bench：** E3（launch N 个后逐页校验），E9 的 madvise 探针。
- **对比：** Copy、Reread、Ours、FC。UFFD 只做定性说明（V5）。
- **自变量：** 工作集 {256 MiB, 1 GiB, 4 GiB} × N {1, 8, 32}。
- **指标：**
  - 恢复时延和就绪时延；
  - 刚启动时的 PSS，以及工作集全部读一遍之后的 PSS；
  - Reread 的脏读复现次数。
- **出图：**
  - (a) 横轴 N，纵轴总 PSS（Copy 线性增长，Ours 和 FC 平缓）；
  - (b) 正确性表（Reread 读回快照数据，Ours 正确）。
- **耗时：** 约 3 小时。

#### A2 多代演化的四条递进线（§5 核心图）

- **问题：** 根映射、合并、非阻塞合并各自的贡献是什么？
- **bench：** E5，60 轮 pause/resume，每轮随机写 1%，1 GiB 工作集。
- **对比（四条线）：** Naive → Rootmap → Sync-merge **【待开发】** → Ours。
- **指标：**
  - 每轮的 resume 和 pause 时延；
  - dump 大小；
  - mapped_ratio 和碎片化损失；
  - 链深度；
  - 全量重转储的次数。
- **出图：** 横轴轮次，纵轴 resume 时延，4 条线。另附一张 mapped_ratio 随轮次变化的小图，和 V1 E5 的锯齿对照。
- **预期：**
  - Naive 每轮递增，并有全量尖峰（2.2–2.5 s）；
  - Rootmap 不再递增，但仍有全量尖峰；
  - Sync-merge 消掉了全量尖峰，但每 4 轮出现约 0.9 s 的合并等待；
  - Ours 全程平坦。
- **附加一组：** 每轮写入 0.1%、1%、10% 三档，验证碎片化模型 $(1-\epsilon)^{Md}$：理论曲线和实测 mapped_ratio 画在一起。
- **耗时：** 4 条线 × 3 轮 × 约 15 分钟，加上写入比例一组，约 5 小时。

#### A3 脏页比例与交错写入步长（§5）

- **E6：** 每轮脏页率 {0%, 0.1%, 1%, 10%, 50%, 100%}，测冻结时长、dump 大小、capture 耗时和存储增长。
- **E8：** 按步长写，每隔 {2, 4, 16, 32, 63, 64, 65, 128} 页写一页（刚好跨过 64 页的映射门槛），测恢复时延、mapped_ratio 和碎片化损失。
- **出图：**
  - (a) 横轴脏页率，纵轴冻结时长和 dump 大小；
  - (b) 横轴步长，纵轴 mapped_ratio。预期在 64 附近有一个台阶，用来说明门槛的取舍。
- **耗时：** 约 3 小时。

#### A4 恢复并发与串行瓶颈（解释 Exp-1 的规模上限）

- **问题：** 恢复吞吐的上限在哪里？串行段是什么？优化后能提高多少？
- **bench：** E3，`--set restore_concurrency={2,4,8,16,32,64,128}` × N={32,64,128}，`BENCH_POOL_LOW=128`。每档之间等池子补满。
- **定位（新机器，需要 root）：** 在并发启动期间跑 `perf record -a -g`、`perf lock`、PSI、`/proc/lock_stat`。对照相关工作给出的嫌疑：mount namespace（SOCK）、cgroup 创建（RunD）、RTNL（Liu 等），以及 runc 和 CRIU 的启动阶段。
- **指标：**
  - 稳态恢复吞吐（次/秒）；
  - `restore_ms`、`spawn_ms`、`queued_ms` 的分布；
  - 各阶段耗时；
  - 锁等待时间排名。
- **出图：** 横轴 restore_concurrency，纵轴吞吐（修复前后两条线），外加一张锁等待的分解图。
- **耗时：** 测量约 2 小时，定位视情况而定。

#### A5 延迟拆解与隔离开销（§8 末尾）

- **拆解：** E1（冷建）和 E3（恢复）的各阶段：存储、网络槽、idmap、runc 加 CRIU、envd。画成堆叠柱，Ours 和 FC 各一根。
- **守卫开销：** E9 微基准，在 0、40、320 个区间的守卫下，测 `read`、`write`、`futex`、`mmap`、`madvise` 的单次耗时，以及文件 I/O 吞吐。目标是开销 < 1%。
- **隔离开销：** 对比 Ours 和 Ours-nouserns 的冷建、恢复和 fork 时延。目标是差别 < 5%。
- **耗时：** 约 2 小时。

#### A6 真实分配器带来的碎片化及其修复（§5 新的小节）【依赖 V1b】

- **问题：** 尺寸类空洞和 Go 的 mmap 回退造成多大的碎片化？空洞填充（问题 4）和 VMA 合并（问题 6）分别修回多少？
- **bench：** E18，py、pyjemalloc、go。
- **对比：** 修复前（当前 CRIU）、只开空洞填充、只开 VMA 合并、两者都开。**【待开发：两个修复各配一个开关】**
- **指标：**
  - launch 时和第 5 轮的 mapped_ratio 及碎片化损失；
  - restore 日志中 VMA 的数量；
  - 读入的页数；
  - 4 个实例的总 PSS；
  - dump 大小（空洞填充会写入零页，要测它的存储代价）。
- **出图：** 分组柱状图（3 种运行时 × 4 种修复组合）。
- **成立判据：** 两者都开后，碎片化损失 ≤ 10%，存储增加 ≤ 5%。

#### A7 合并与共享（问题 10）【需要先做设计决定】

- **问题：** 链合并之后，合并出的镜像是这个沙箱私有的，PSS 会跳到接近 RSS。停放频繁时，这会吃掉多少密度？修复方案能否保住共享？
- **bench：** E18 的长周期版本（20 轮，每 4 轮合并一次），以及 Exp-1 的一个代表点（N=64，τ=2 s）。
- **对比：** 当前实现、修复后的实现（例如合并时以共享根为基、只合并上层，或者让同一快照的兄弟沙箱共享合并结果；方案由主 session 决定）。
- **指标：**
  - 合并前后的 PSS 和共享度；
  - 节点总内存随时间的变化；
  - 合并耗时和 I/O 量。
- **用途：** 如果修复成功，A7 放进 §5；如果没修，Exp-1 要如实报告停放场景下的密度流失，并把它写进局限。

---

### 3.6 依赖与执行顺序

| 实验 | 依赖的修复或开发 | 依赖的 trace | 最早可跑 |
|---|---|---|---|
| A1、A3、A5 | 无 | 无 | 现在（新机器 smoke 之后） |
| A2 | Sync-merge 开关 | 无 | D 开发完成后（Naive、Rootmap、Ours 三条线现在就能跑） |
| A4 | 无（定位需要新机器的 root） | 无 | 新机器 |
| A6、Exp-4 | V1b、V2b（问题 4、6），DBVol | 无 | V1b 之后 |
| A7 | 问题 10 的设计决定 | 无 | 决定之后 |
| Exp-2 | V1b | R1（T5 可选） | R1 之后 |
| Exp-3 | V4b（问题 12a、12b、12c），E16 | 无 | V4b 之后 |
| Exp-1 | V3 定位，问题 10，E15 的 stateful 形态和 MemoryMax | R1、R2（R3、R4 可选） | 最晚，预计 12/18 前后 |

**建议顺序：** A1、A3、A5（新机器的第一晚）→ A4 定位 → A2 → V1b 和 V2b 修复后跑 A6 和 Exp-4 → R1 到位后跑 Exp-2 → V4b 之后跑 Exp-3 → 最后跑 Exp-1（依赖最多）。

### 3.7 正文图表名单（目标，约 9 张）

| 位置 | 图或表 | 来源 |
|---|---|---|
| §2 动机 | 拷贝恢复随 N 的内存爆炸；Reread 脏读 | A1 |
| §2 动机 | Naive 随代数变慢 | A2 的 Naive 线 |
| §5 | 四条递进线 + 碎片化模型 | A2 |
| §5 | 真实分配器的碎片化及修复 | A6（V1b 不成立时删掉） |
| §8 主图 1 | 节点容量（stateful 和 stateless） | Exp-1 |
| §8 主图 2 | 多代分叉的延迟和存储 | Exp-2 |
| §8 主图 3 | 跨节点懒恢复 | Exp-3（V4b 不成立时降级） |
| §8 小表 | 运行时与正确性 | Exp-4 |
| §8 末尾 | 延迟拆解、守卫和 userns 开销 | A5 |
| 附录或文中 | 恢复并发与串行瓶颈；脏页比例和步长 | A4、A3 |

**择优规范：** 进正文的切面必须保留全部轮次，报中位数和 95% 置信区间；不挑单次极值；保留低并发时 FC 占优的交叉点，以及停放收益消失的边界。

### 3.8 机时预算（prod，单台机器）

| 实验 | 约 |
|---|---|
| A1 + A3 + A5 | 8 h |
| A2 | 5 h |
| A4 | 2 h + 定位 |
| A6 + Exp-4 | 6 h |
| Exp-2 | 10 h |
| Exp-3 | 5 h + 两台机器部署 |
| Exp-1（裁剪后） | 35 h |
| **合计** | **约 71 h，即 3 台机器约一天一夜** |

pilot（每个实验 1 轮、少量参数）约 8 小时，用于前期调参。

---

## 4. 可重复运行的工程

1. **`setup.sh` 一键部署：**
   - 拉 `container-backend` 和 `bench` 分支；
   - 用 `images/criu/build.sh` 编译 CRIU；
   - 编译 release server 和 FC 资源；
   - 运行 E0 镜像预热；
   - 记录全部二进制的 sha。
2. **每个结果目录有 `manifest.json`：** git sha、CRIU sha、内核版本、机器配置、trace sha、gear。
3. **三挡运行（沿用你的设计）：**
   - `smoke`：约 15 分钟，每次改完代码都跑；要求 0 失败检查、无残留、oracle 100%、`mapped_ratio` 达标；
   - `pilot`：1 轮，真实规模，挑代表参数，约 2 小时，用于前两周的调参；
   - `prod`：3–5 轮，完整参数网格，夜间跑。
4. **运行纪律：**
   - 各系统按轮交替跑（A B C A B C）；
   - 每台机器只跑一个 server，按实验或系统分机器并行；
   - 每轮之前确认没有残留的 mount、netns 或进程；
   - 页缓存要么每轮都冷、要么都热，并在论文里写明。
5. **`analyze.py` 输出 `scoreboard.md`：**
   - 失败检查和非零退出置顶；
   - `mapped_ratio < 0.9` 的恢复单独列出；
   - 各对比的收益倍数和置信区间。
   `plots/` 直接从 CSV 出 PDF 图，不手抄数字。
6. **冻结点：** 第 18 天给代码打 tag，主结果全部基于这个 tag。之后只修会让结果出错的 bug，修完重跑受影响的实验。

---

## 5. 第一周必须验证的假设（不成立就调整叙事）

| 假设 | 怎么验证 | 不成立时 |
|---|---|---|
| 真实负载上 `mapped_ratio` 高 | D4，在 OpenHands/Jupyter 负载上统计 | 做 Bug 4，或者在论文里限定适用范围 |
| 守卫下 RSS 增长可以接受 | Exp-4 的 Go 和 jemalloc 先跑 | 讨论按区间放开，或写进局限 |
| 32 并发以上恢复没有致命的串行瓶颈 | A4，在新机器上测 64 和 128 并发 | Exp-1 改为强调内存预算下的容量，不比时延 |
| 真实 trace 里沙箱空闲比例高 | W-Trace 的 think time 分布 | Exp-1 的停放部分降级，主线靠 Exp-2 和 Exp-3 |
| 热集的召回和精度都好 | Exp-3 的小规模试跑 | 调整采集方式（例如合并相邻的小区间） |
| CT-uffd 在 userns 下可用 | D8，限 2 天 | 改为定性对比，引用 CRIU 文档 |

---

## 6. 时间线（12/03 → 约 01/12）

| 时间 | 实验与开发 | 写作 | 里程碑 |
|---|---|---|---|
| **第 1 周** 12/03–12/09 | D1–D4、D9；新机器部署，跑 smoke；定 trace 来源并开始采集；第 5 节的验证；A1、A2 先跑 prod | LaTeX 模板；§2 和 §4 初稿 | 动机图和 §5 核心图定稿 |
| **第 2 周** 12/10–12/16 | D5–D8；Exp-1、Exp-2、Exp-3、Exp-4 跑 pilot 并迭代参数 | §3、§5、§6 | 定下正文图表名单 |
| **第 3 周** 12/17–12/23 | **12/20 冻结并打 tag**；所有实验跑 prod 第 1 遍 | §7；出图脚本 | 带置信区间的正式数据 |
| **第 4 周** 12/24–12/30 | 修 bug，跑 prod 第 2 遍；单点补跑 | §8、§1 | 12/30 完整初稿，没有 TODO |
| **第 5 周** 12/31–01/06 | prod 第 3 遍（最终数字）；只做小规模防御实验 | related work；请师兄审读；精修 | |
| **最后几天** 01/07–截稿 | 封板 | 核对每个数字和图；匿名化；控制在 12 页 | 提前交稿 |
