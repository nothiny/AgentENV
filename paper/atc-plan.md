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

## 3. 实验设计

### 3.1 对比配置

| 名称 | 配置 | 用在 |
|---|---|---|
| **Ours**（CT-share-u） | shared_pages + userns + 合并 | 全部 |
| Ours-chain | 加 `snapshot_dump_layout = chain` | Exp-2、Exp-3 |
| Lazy-nohot / **Lazy-stale** / **Lazy-hot** | chain + lazy fetch；热集分别为：无、用根快照的、用自己的 | Exp-3 |
| CT-share-naive | 关闭根映射，`dump_flatten_depth = 0` | 动机、A2 |
| CT-share-rootmap | 开根映射，不合并 | A2 |
| CT-reread | 不加守卫 | 动机、A1、Exp-4 |
| CT-runc-u | 普通 CRIU 拷贝恢复 | 全部 |
| CT-uffd | CRIU lazy-pages（如能做通） | A1、Exp-1 |
| FC | Firecracker 默认配置 | 全部 |
| Docker-cold | 每个 episode 冷建容器再跑 setup | Exp-1 |

删掉 CT-crun（不支持我们的 userns）。CT-share（关闭 userns）只在 A5 里测隔离开销。

### 3.2 负载

- **W-Trace（主负载）：** 真实 RL rollout trace，包含动作、每步 LLM think time、GRPO 组结构、到达模式、episode 长度。
  - 来源 A：真实训练的沙箱 API 日志。
  - 来源 B（拿不到 A 时）：vLLM 加开源代码模型，配 SWE-agent 或 OpenHands scaffold，在 SWE-Gym 或 SWE-bench-Verified 上每任务跑 G=8 个 rollout，记录每步时间戳。论文写成 "rollout traces collected from a real agentic RL setup"。
  - 来源 C：公开轨迹，只用来扩充动作，think time 从 B 的分布中采样，并注明。
- **沙箱的内存状态用真实框架自带的常驻进程：** 优先 **OpenHands runtime**（自带 Jupyter/IPython kernel），而不是人为塞 dmypy 和 pytest 常驻服务。审稿人会质疑后者是"为了内存快照特意造的"。W-DataSci（数据科学 kernel）可以保留，它对应 Code Interpreter 场景，理由成立。
- **W-Zoo（缩到 3 种运行时，加 DBVol）：**
  - Python/Jupyter（pymalloc 加 mmap）；
  - Go/gopls（scavenger 周期性 madvise）；
  - jemalloc 程序（clangd 或 jemalloc 服务）或 JVM G1；
  - PostgreSQL 加卷（检查一致性）。
- **合成负载**（`pattern.c`、1 GiB 随机写）只用在动机和消融里。

### 3.3 主实验

#### Exp-1 真实 trace 驱动的并发密度（头牌主图）

- **回放方式：** 开环回放 W-Trace，LLM 换成按 `think_ms` 睡眠。每一步后用 fingerprint oracle 校验状态。
- **两种到达模式：**
  - 同步 GRPO：每个训练步开 B×G 个 episode，全部结束才进入下一步；
  - 异步：按 trace 时间连续到达。
- **停放策略：** 空闲超时 τ ∈ {不停放, 0, 2 s, 10 s}（可以用 server 的 autoPause）。
- **约束和扫描：** 用 cgroup 给 server 设硬上限，`MemoryMax` 取 64G 和 128G，并禁用 swap。并发扫描 N = 32, 64, 128, 256, 512（按机器内存定上限）。另外固定 N，扫描 G = 4, 8, 16, 32。
- **指标：**
  - 训练步墙钟时间，以及相对"零环境开销"的膨胀比例；
  - 每步环境附加延迟，p50 和 p99；
  - 吞吐：episodes/h、steps/s；
  - 成功率：是否出现 OOM 或 5xx；
  - 内存分解：Anon、Mapped Image、PageCache；
  - 磁盘写入；
  - `mapped_ratio`。
- **结论形式：** 在内存预算 M 下，满足 p99 附加延迟小于 1 s 时的最大并发；保留低并发时 FC 占优的交叉点。
- **补充图：** think time 缩放 ×0.1 到 ×2，画出停放收益消失的边界。

#### Exp-2 树搜索（第二张主图）

- **负载：** W-Trace 的动作，加 W-DataSci。
- **两种树形：**
  - 窄深树：depth=8，branch=2，回溯概率 0.3；
  - 宽树剪枝：depth=5，branch=4，max_live=24，回溯概率 0.4。
- **对比：** CT-runc-u、CT-share-naive、Ours-chain、FC。
- **指标：**
  - 每层 fork、pause、resume、snapshot 延迟，p50 和 p90；
  - 累计存储 `tree_store_mib`；
  - 保留 1000 个中间状态所需的存储；
  - 叶子节点的 oracle 一致率（必须 100%）；
  - 父沙箱删除后，分支仍可恢复。
- **可选：** 同组 G 个 rollout 的公共前缀只执行一次，在分叉点 fork（M2-b 投机回滚视篇幅而定）。

#### Exp-3 跨节点热集懒恢复（第三张主图）

- **环境：** 两台真机，加一台跑 MinIO；用 `tc netem` 设置延迟 2 ms 和 20 ms，以及带宽档位 1 Gbps 和 10 Gbps。实在不行就同机模拟，并在论文里注明。
- **场景：**
  - **冷节点**：节点 A 演化出 S0→S1→S2→S3 并发布；清空缓存的节点 B 并发拉起 16 个 S3，每个一就绪就执行第一步。
  - **半暖节点**：节点 B 已缓存 S0、S1。
  - **接力**（可选）：A 产生 S1，B 懒恢复后改写产生 S2，A 再懒恢复改写产生 S3。
- **对比：** Eager、Lazy-nohot、**Lazy-stale**、**Lazy-hot**。
- **指标：**
  - 分段耗时：拉取与元数据准备、CRIU restore、第一步执行（含远程缺页等待）；
  - 就绪前拉取的字节数，以及 16 并发的总下载量；
  - **热集准确性：** 恢复后的远程缺页落在热集内的比例（召回），以及热集中最终被用到的比例（精度）。
- **负载要求：** 工作集必须小于总内存，例如 kernel 或语言服务器，加载 1 GiB 但每步只碰一部分。不能用逐页全读的负载，那样热集等于全集，看不出收益。
- **要说明的局限：** pagemap 只反映当前还映射着的页，所以热集是近似工作集。被写过的页在上层 dump 里，会作为 P1 拉取，不影响正确性。

#### Exp-4 运行时与正确性小表

- **对象：** W-Zoo 的 3 种运行时加 DBVol。
- **步骤（三联测）：**
  1. 并发恢复 16 个，并执行一步；
  2. Fork(4)：DBVol 在后台持续写卷期间 fork，之后检查内存计数和 WAL 严格连续；
  3. 做 20 轮"GC 或写入 → pause → resume → 校验"。
- **对比：** CT-runc-u、CT-reread、Ours、FC，以及 CT-uffd（如果能做通）。
- **列：**
  - 每实例 PSS；
  - 恢复延迟；
  - `mapped_ratio`；
  - **守卫下的 RSS 增长**：守卫返回 EINVAL 后内存不归还，要量化 GC 频繁的运行时被吃掉多少密度；
  - 正确性。

### 3.4 消融与微基准

| 编号 | 内容 | 图 |
|---|---|---|
| A1 | 恢复机制对比：Copy、UFFD、Reread、Ours、FC；内存 256 MiB、1 GiB、4 GiB × 并发 1、8、32；指标为恢复耗时、空闲 PSS、全部读完后的 PSS；Reread 用 `pattern.c` 确定性地展示脏读（分配器崩溃不作为承诺，复现了算加分） | 动机 + 消融 |
| A2 | 60 轮 pause/resume，每轮写 1%，四条递进线：naive → rootmap → 同步合并 → Ours（非阻塞合并） | §5 核心图 |
| A3 | 脏页率 0% 到 100% 对冻结时间和 dump 大小的影响（E6）；交错写入步长 2 到 128 页对映射覆盖率的影响（E8） | §5 |
| A4 | `restore_concurrency` 取 2 到 64，加 32 并发以上的串行瓶颈分析 | 解释 Exp-1 交叉点 |
| A5 | 延迟拆解堆叠柱：存储、网络槽、idmap、runc + CRIU、envd；满载守卫对系统调用的开销（E9）；userns 和 idmap 的隔离开销 | §8 末尾 |

### 3.5 正文图表名单（目标）

- 动机：A1 一张、A2-naive 一张；
- 主图：Exp-1、Exp-2、Exp-3，外加 Exp-4 小表；
- 消融：A2 完整版、A3、A5，空间不够时放 A4。

**择优规范：** 选进正文的切面必须保留全部轮次，报中位数和 95% bootstrap 置信区间；不挑单次极值，保留交叉点。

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
