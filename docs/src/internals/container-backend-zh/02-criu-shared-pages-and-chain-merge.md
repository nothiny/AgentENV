# AgentENV 容器后端技术文档系列 · 第 2 篇：高密度内存快照核心——定制 CRIU 4.3.1 共享页 COW、增量父链与自适应保根/换根后台合并

> **系列导航**：[第 0 篇：导读与快速上手](./index.md) | [第 1 篇：统一底座与生命周期](./01-architecture-storage-and-lifecycle.md) | **第 2 篇（当前）** | [第 3 篇：分层快照与 FUSE 懒加载](./03-distributed-chain-and-fuse-lazy-fetch.md) | [第 4 篇：纵深安全隔离教程](./04-security-isolation-and-multi-tenancy.md) | [第 5 篇：实验评估报告](./05-experimental-evaluation-and-benchmarks.md)

本篇聚焦容器后端最核心的内存子系统设计，对应最新重构后的四个专职模块：`src/sandbox/container/dumps.rs`（解压缓存与恢复门控）、`src/sandbox/container/chain.rs`（父子链结构与合并判定）、`src/sandbox/container/merge.rs`（后台 `MergeScheduler` 调度器）、`src/sandbox/container/lineage.rs`（单实例 `DumpLineage` 状态机）以及定制版 **CRIU 4.3.1** 分支 `nothiny/criu@agentenv`。

---

## 1. 原生 CRIU 并发恢复的两大瓶颈与节点级缓存门控

在未做优化的原生容器恢复流程中，假设一个预热好 Python AI 环境的快照包含 `1 GiB` 进程内存归档（`criu.tar`），当节点同时收到 32 个恢复请求时，会发生两重系统级退化：
- **解包与回写风暴**：32 个请求各自将 `1 GiB` 归档解包成临时目录，恢复完又立即删除；内核块层被 `32 GiB` 无复用价值的脏页回写（writeback throttling）彻底堵死。
- **物理内存线性拷贝**：CRIU restorer 进程在容器内调用 `mmap(MAP_ANONYMOUS | MAP_PRIVATE)` 分配 `1 GiB` 匿名内存，再通过 `pread()` 把 `pages-*.img` 逐页拷贝进去——32 个容器瞬间消耗 `32 GiB` 不可共享的私有物理内存。

### 1.1 第一层优化：`NodeRestores` 并发门控与 `DumpCache` 单次解包共享

即使在不开启定制 CRIU 的标准模式下，`src/sandbox/container/dumps.rs` 也通过两项机制消除了第一重瓶颈：
1. **节点级恢复并发信号量（`NodeRestores::gate`）**：通过 `container.restore_concurrency` 控制全节点同时处于解包与 `runc/crun restore` 阶段的沙箱数；一旦容器恢复进入 `running`，`DumpLineage::finish_restore_turn()`（`src/sandbox/container/lineage.rs`）即刻归还许可（非共享页沙箱同时释放解压目录租约）。
2. **基于 `OnceCell<Unpacked>` 的单飞（Single-Flight）解包缓存 `DumpCache`**：
   - CRIU 在 `restore` 期间对镜像目录是**纯只读**的（日志输出到各沙箱独立的 `--work-path`）。
   - 同一快照在 `DumpCache` 中通过 `StagingDir`（带失败自动回滚清理的 RAII 临时目录守卫）仅解包一次，完成后将路径、字节大小与懒加载层引用打包进 `Unpacked` 结构体一次性原子发布；
   - **源节点原地收编（`DumpCache::adopt`）**：当节点自身捕获快照时，打包生成归档后直接通过 `rename` 将刚写好的 CRIU 目录收编入 `DumpCache`，使本机随后对该快照的启动直接 `0 ms` 命中缓存（`DumpSource::Hit`）；
   - **锁内安全改名 LRU 淘汰**：空闲（`holders == 0`）的缓存条目超出 `container.dump_cache_mb` 时，先在哈希表锁内 `rename` 至 `.evicted-<uuid>` 再在锁外异步删除文件，避免文件删除 I/O 阻塞并发恢复路径，且任何被 `DumpLease` 持有的条目绝不会被淘汰。

---

## 2. 定制 CRIU 4.3.1：跨沙箱物理页 COW 共享（`--share-pages`）

为彻底消除第二重瓶颈（`O(N)` 匿名内存拷贝），我们在 `nothiny/criu@agentenv`（基于上游 CRIU 4.3.1）中实现了 `--share-pages` 系列特性，由 `container.shared_pages = true` 开启。

### 2.1 从 `read()` 匿名拷贝到 `MAP_PRIVATE` 页镜像直接映射

```mermaid
flowchart TB
    subgraph Native["原生 CRIU 恢复 (shared_pages = false)"]
        Img1["DumpCache: pages-1.img (1 GiB Page Cache)"]
        Img1 -->|"pread() 全量内存拷贝"| P1["沙箱 1: 私有匿名页 (+1 GiB RSS)"]
        Img1 -->|"pread() 全量内存拷贝"| P2["沙箱 2: 私有匿名页 (+1 GiB RSS)"]
        Img1 -->|"pread() 全量内存拷贝"| P3["沙箱 3: 私有匿名页 (+1 GiB RSS)"]
    end

    subgraph Shared["定制 CRIU 共享页恢复 (shared_pages = true)"]
        Img2["DumpCache: pages-1.img (1 GiB 宿主机共享 Page Cache)"]
        Img2 -.->|"mmap(MAP_PRIVATE) 零拷贝引用"| S1["沙箱 1 (仅改写 1% -> +10 MiB COW 页)"]
        Img2 -.->|"mmap(MAP_PRIVATE) 零拷贝引用"| S2["沙箱 2 (全量只读 -> ~0 MiB 额外页)"]
        Img2 -.->|"mmap(MAP_PRIVATE) 零拷贝引用"| S3["沙箱 3 (仅改写 5% -> +50 MiB COW 页)"]
    end
```

- **恢复期零拷贝映射**：CRIU restorer 重建目标进程 VMA 时，对大小不低于 `shared_pages_min_vma_mb` 的私有匿名内存区间，直接打开 `DumpCache` 中的 `pages-*.img` 文件描述符执行 `mmap(..., MAP_PRIVATE | MAP_FIXED, fd, file_offset)`（支持跨相邻匿名 VMA 边界的连续运行段合并映射）。
- **全生命周期租约锁定**：`DumpLineage` 在 `shared_pages == true` 时将 `mapped_dump` 租约一直保留至沙箱 `stop()`，确保进程 `mmap` 的底层文件页在运行期永不失效。
- **消除锁与日志开销**：`criu.conf` 默认写入 `network-lock skip`（省去每次 dump/restore 各约 `120 ms` 的 iptables 锁）及 `verbosity=1`（覆盖 `runc` 默认 `-v4`，消除多进程并发写 `restore.log` 的锁争用）。

### 2.2 关键陷阱攻克：`MADV_DONTNEED` 零页语义防护（`--share-pages-guard`）

将匿名 VMA 替换为文件支撑的 `MAP_PRIVATE` 映射会触发一个关键内核语义差异：
- 在**匿名 `MAP_PRIVATE`** 上，`madvise(addr, len, MADV_DONTNEED)` 释放物理页后再次读取会得到**全零页**（`jemalloc` 强制清退等现代分配器高度依赖此行为）；
- 而在**文件支撑的 `MAP_PRIVATE`** 上，`MADV_DONTNEED` 丢弃 COW 脏页后再次读取会**穿透回底层 `pages-*.img` 重新读出快照历史旧数据**，造成严重的静默内存污染！

**解决方案**：定制 CRIU 的 `--share-pages-guard`（默认 `shared_pages_discard = "fail"`）在进程恢复末尾自动注入精确限定在共享映射地址区间内的 **Seccomp BPF 过滤器**：
- 首先按系统调用号在纳秒级快速放行所有常规调用，仅当遇到 `madvise`（`MADV_DONTNEED` / `MADV_DONTNEED_LOCKED`）或 `mremap` 且目标地址范围与共享映射区间相交时，直接返回 `-EINVAL`（`errno = 22`）；
- `glibc` 与 `Go` 忽略该返回值，`jemalloc` 收到 `EINVAL` 后将该页视为未清退脏页安全保留复用，**在不牺牲任何正确性的前提下保住了跨沙箱零拷贝共享**。

---

## 3. 多代树状增量链与跨层直接映射

从共享页恢复出的沙箱支持继续执行任意次 `Pause/Resume`、`Full Fork` 与 `Snapshot`，构建多代树状探索分支：

1. **软脏页世代戳记（`--share-stamp` & `--share-images-root`）**：
   - 转储时，定制 CRIU 将落在 `--share-images-root`（节点 `dump-cache`）下的私有文件映射自动还原识别为匿名内存；
   - 依据恢复时写入 `criu-share.stamp` 的虚拟 PID 与 `share-id` 软脏页基线，下次捕获传入 `--parent-path` 时**仅写出软脏位置位的新改写页**，未修改页全部记为父层稀疏引用，随后由 `chain::materialize_parent`（`src/sandbox/container/chain.rs`）将父层目录树以**零空间开销的硬链接**挂载至 `.parent/`。
2. **跨层根页与上层区间直接映射（`--share-root-map` & `--share-upper-map`）**：
   - **`shared_pages_root_map = true`（默认开启）**：多层链恢复时直接从链底 **Root 层**整块 `mmap` 连续页区间，仅用批处理 `preadv` 将上层增量改写过的少量脏页覆盖上去，使恢复耗时仅取决于累计脏页量而非链层数；
   - **`shared_pages_upper_map`（可选增强）**：对上层增量层中连续不少于 `64` 页（`256 KiB`）的覆写段也直接执行 `mmap(MAP_PRIVATE | MAP_FIXED)` 覆盖映射，进一步省去大块脏页拷贝。

---

## 4. `MergeScheduler` 非阻塞后台合并与 `DumpLineage` 自适应换基底

随着捕获代数增加，链层数不能无限堆积（硬上限 `chain::MAX_DEPTH = 8`，达到后下次转储将退化为全量转储）。为此，`src/sandbox/container/merge.rs` 与 `src/sandbox/container/lineage.rs` 协同实现了**前台零等待、自适应保根/换根的后台链合并架构**。

### 4.1 保根合并（`Upper`） vs 全量换根（`Full`）的自适应判定

`chain::merge_kind()`（`src/sandbox/container/chain.rs`）根据链深 `depth`、根层体积 `root` 与上层累计增量体积 `upper` 动态选择最优合并模式：

```mermaid
flowchart TD
    Start["检查当前父链 (depth, root_bytes, upper_bytes)"] --> CheckOff{"dump_flatten_depth == 0\n或 depth == 0 ?"}
    CheckOff -->|"是"| Skip["不触发合并 (None)"]
    CheckOff -->|"否"| CheckDepth{"depth >= dump_flatten_depth\n(默认 4 层) ?"}
    CheckDepth -->|"是"| CheckPct{"upper * 100 < root * keep_root_max_pct\n(默认上层 < Root 的 25%) ?"}
    CheckPct -->|"是 (轻量局部修改)"| Upper["MergeKind::Upper (保根合并)\ncriu merge-images --keep-root\n仅压平上层增量，硬链接保留原共享 Root"]
    CheckPct -->|"否 (改写比例较大)"| Full["MergeKind::Full (全量换根合并)\ncriu merge-images\n重写全链生成无父级新 Root，回收被覆写死页"]
    CheckDepth -->|"否 (尚未达深度阈值)"| EarlyFull{"depth >= 2 且 upper > root\n(高覆写率提前换根) ?"}
    EarlyFull -->|"是"| Full
    EarlyFull -->|"否"| Skip
```

- **保根合并（`MergeKind::Upper`）**：仅合并 Root 之上的小增量层（实测几 MiB 仅需 **`11 ~ 14 ms`**），并将原 Root 硬链接为合并层的 `.parent`，**完美保留与同源兄弟沙箱的 Root 页缓存共享**；
- **全量换根合并（`MergeKind::Full`）**：当脏页占比 `>= 25%` 或高覆写率（`depth >= 2 && upper > root`）时重写全链换掉旧根，回收历史死页；
- **软脏页无缝延续**：合并产物继承原顶层的 `share-id`，运行中进程无需冻结或重置页表即可在下次转储时直接衔接新链。

### 4.2 `MergeScheduler` 分级门控与 `DumpLineage` 单锁双指针换基底

```mermaid
sequenceDiagram
    participant DL as DumpLineage (lineage.rs)
    participant MS as MergeScheduler (merge.rs)
    participant DC as DumpCache (dumps.rs)

    Note over DL: 恢复完成或活体捕获 rebase() 后
    DL->>MS: schedule_merge() 检查链深与合并去重表
    alt 满足条件且同链/子链无运行中任务 (MS.begin == true)
        MS-->>MS: tokio::spawn 获取信号量 (Full 额外排单许可 full_merge_gate)
        MS-->>DC: flatten_chain() 后台执行 criu merge-images
    end
    Note over DL: 后台合并期间，前台新 Capture 绝不阻塞等待！
    DL->>DL: shared_parent() 直接返回当前未合并链继续毫秒级增量 Dump
    MS->>MS: 合并完成，写入 Merges.done (保留最近 dump_merges_kept=8 个)
    Note over DL: 下一次 Capture / Pause / Fork 到来时
    DL->>MS: adopt_merge() 查询链中任意祖先层的最新合并产物
    MS-->>DL: 命中第 index 层的合并基底 merged
    DL->>DC: relink(&levels[..index], merged) 硬链接嫁接上层新增增量 (0~2 ms)
    Note over DL: 单一 Mutex<LineageState> 内原子更新 flat_parent；原 mmap 的 mapped_dump 保持不动
```

1. **`MergeScheduler` 分级并发与跨生命周期留存**（`src/sandbox/container/merge.rs`）：
   - `MergeKind::Full` 必须先排单许可的 `full_merge_gate` 再取常规 `merge_gate` 槽位，确保全量重写绝不堵死并行的轻量保根合并；
   - `Merges.done` 驻留在节点级上下文中，哪怕触发合并的源沙箱在 `Pause` 后立即销毁，稍后 `Resume` 回来的实例或同租户兄弟实例依然能直接复用合并结果。
2. **`DumpLineage` 单锁双指针状态机**（`src/sandbox/container/lineage.rs`）：
   - `restore_permit`、`mapped_dump`（运行进程当前 `mmap` 的物理文件租约）与 `flat_parent`（经 `adopt_merge` 嫁接在合并基底上的更短父链）全部封装在**同一个 `Mutex<LineageState>`** 内，彻底根除了多锁交叉死锁风险，且所有旧租约的 `drop` 均移出锁外执行以避免缓存驱逐 I/O 持锁。

---

**下一篇阅读建议**：继续阅读 **[第 3 篇：跨节点增量分发与秒级冷启——内容寻址 Dump Layer、页表热集与 FUSE 按需懒加载](./03-distributed-chain-and-fuse-lazy-fetch.md)**，查看链式快照如何通过内容寻址层、P2P Iroh Range 流与内置 FUSE 在跨机冷启动时仅拉取不到 1% 数据即刻就绪。
