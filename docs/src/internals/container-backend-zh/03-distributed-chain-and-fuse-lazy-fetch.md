# AgentENV 容器后端技术文档系列 · 第 3 篇：跨节点增量分发与秒级冷启——内容寻址 Dump Layer、页表热集与 FUSE 按需懒加载

> **系列导航**：[第 0 篇：导读与快速上手](./index.md) | [第 1 篇：统一底座与生命周期](./01-architecture-storage-and-lifecycle.md) | [第 2 篇：CRIU 共享页与链合并](./02-criu-shared-pages-and-chain-merge.md) | **第 3 篇（当前）** | [第 4 篇：纵深安全隔离教程](./04-security-isolation-and-multi-tenancy.md) | [第 5 篇：实验评估报告](./05-experimental-evaluation-and-benchmarks.md)

在第 2 篇中，单机内的增量快照链通过 `.parent` 硬链接实现了零冗余存储与页缓存共享。而在**多节点分布式集群**中，沙箱在节点 A 捕获快照 `S1`、恢复改写 1% 生成 `S2`、再跨机调度到冷节点 B 恢复并继续生成 `S3` 时，若每次都将整条链打成单一大包传输并同步解包，会带来严重的**上传存储放大**与**跨机冷启下载等待**。

本篇详细拆解容器后端如何通过**内容寻址分层布局（`chain`）**、**P2P Iroh 节点间直传与 Range 流**、**页表热集采集与重映射（`hotset.rs`）**以及**内置 FUSE 按需懒加载引擎（`lazy.rs`）**，将跨机冷启动的同步拉取量压缩至整链的 **`1%` 以内**。

---

## 1. 快照存储双布局与持久化/运行期强类型分离

### 1.1 `self-contained` vs `chain` 内容寻址分层布局
容器后端通过 `container.snapshot_dump_layout`（或快照请求 `"dumpLayout"`）提供两种持久化布局：

```mermaid
flowchart LR
    subgraph SelfContained["1. self-contained (默认单包布局)"]
        SC1["Snapshot S1\nvm_state = 完整 tar (1000 MiB)"]
        SC2["Snapshot S2 (+1% 脏页)\nvm_state = L2 + .parent/L1 全量 tar (1013 MiB)"]
    end

    subgraph ChainLayout["2. chain (内容寻址分层布局)"]
        L1["共享层 Layer sha256:aaa...\n(Root 1000 MiB, 含内部文件偏移索引)"]
        L2["共享层 Layer sha256:bbb...\n(Delta 13 MiB, 含内部文件偏移索引)"]
        CS1["Snapshot S1\nvm_state = JSON 索引 [aaa]"] --> L1
        CS2["Snapshot S2\nvm_state = JSON 索引 [aaa, bbb]\n+ HotRuns 热页表"] --> L1
        CS2 --> L2
    end
```

- **增量打包与幂等去重**：`chain` 布局将父子链自底向上拆分为独立的单层确定性 tar 流（`LayerRole::Dump`），并在层元数据中记录内部每个文件的数据区精确字节偏移 `(name, offset, size)`（`DumpLayerFile`）。已存在于仓库中的祖先层在发布子快照时**零重打包、零重复上传**。
- **跨谱系节点缓存共享**：目标节点恢复 `chain` 快照时，每一层以 `layer-<hex>` 独立解包入 `DumpCache`，再通过硬链接毫秒级组装完整链；同谱系的祖先、子代或兄弟快照在该节点上 **100% 共享已解包层文件与宿主机物理页缓存**。

### 1.2 持久化 Schema 与运行期句柄解耦
为保证各阶段状态不变量清晰可推理，代码在 `src/snapshot/types/manifest.rs` 与 `src/snapshot/dump_layer.rs` 中严格分离了三种阶段类型（替代了早期混塞 `#[serde(skip)]` 可选字段的做法）：
1. **`DumpLayerRef`（纯持久化元数据）**：仅包含不可变的 `digest`、`bytes`、`compressed` 与 `files` 偏移表，写入快照 Manifest；
2. **`PreparedDumpLayer`（捕获待发布态）**：持有 `DumpLayerRef` 以及待上传的本地临时打包路径或源目录句柄；
3. **`ResolvedDumpLayer`（恢复就绪态）**：由 `RepositoryRuntimeResolver` 解析产出，明确区分本地已落盘归档（`Eager(PathBuf)`）与远程/本地按需 Range 读取源（`Lazy(DumpLayerSource)`）。

---

## 2. 页表热集（Hot Set）采集与换根重映射（`hotset.rs`）

为了让跨机懒加载“优先预取进程真正访问过的活跃内存页”，`src/sandbox/container/hotset.rs` 利用共享页映射的内核页表特征实现了零侵入热集提取：

1. **基于 `/proc/<pid>/pagemap` 的活跃页扫描（`hotset::collect`）**：
   - 共享页沙箱运行期间访问过且尚未改写的页面，在页表中精确表现为指向 `dump-cache` 下 `pages-*.img` 的**在位文件页（`PM_PRESENT | PM_FILE`）**；未触碰的冷页则 `PM_PRESENT == 0`。
   - 捕获 `chain` 快照时，系统以 `65,536` 页为批次扫描容器 cgroup 内所有进程的 `maps` 与 `pagemap`，将命中页合并为紧凑的 `(first_page, page_count)` 连续区间（`HotRuns`），按层 `sha256` 摘要索引存入快照。
2. **后台换根合并后的虚拟页重映射（`dump_lazy_hotset_remap`）**：
   - 若沙箱进程当前 `mmap` 的是旧链，而本次发布的快照采纳了后台 `MergeScheduler` 合并换根后的新层，旧层摘要已不在发布链中。
   - 开启 `dump_lazy_hotset_remap` 后，冻结窗口内通过 `hotset::collect_virtual()` 先记录各虚拟 PID（`NStgid`）的在位虚拟页号，随后解析已发布各层的 CRIU `pagemap-<pid>.img` 自顶向下反查出每个虚拟页在新发布链中的真实承载层与文件内页偏移（实测 `16,220` 个热页重映射仅耗时 **`23 ms`**）。

---

## 3. 内置 FUSE 懒加载引擎与 P2P Range 协同（`lazy.rs` + `p2p.rs`）

当开启 `container.dump_lazy_fetch = true`（未压缩层 + 支持 Range 读取的仓库 + `/dev/fuse`）时，冷节点启动快照无需等待数百 MiB 页镜像下载，而是走**“KB 级元数据先行 + FUSE 缺页按需拉取 + P2P/仓库三级优先级预取”**流水线：

```mermaid
sequenceDiagram
    participant R as SnapshotResolver (resolver.rs)
    participant P2P as P2P Iroh / RepositoryRange
    participant DC as DumpCache (dumps.rs)
    participant FUSE as LazyStore (lazy.rs 内置 FUSE)
    participant CRIU as CRIU Restore & 容器进程

    R->>P2P: Remote(OSS) 优先查找 P2P DumpLayerPeer；Local(POSIX) 校验文件存在且禁 P2P
    R->>DC: 注入 ResolvedDumpLayer::Lazy(RepositoryRange)
    DC->>P2P: 1. 聚合 Range 一次拉取全部非页小镜像 (core/mm/pagemap 等 ~200 KB)
    DC->>FUSE: 2. 注册 LazyLevel，将 pages-*.img 相对软链至 FUSE 只读虚拟文件
    DC->>FUSE: 3. 启动三级优先级后台预取 (① HotRuns 热集 -> ② 顶层增量 -> ③ 其余冷块)
    DC->>CRIU: 4. 原子发布 OnceCell<Unpacked> (含 pins 保活)，立即启动 criu restore
    par 容器迅速 Ready (实测 304 MiB 链仅按需拉取 ~2.7 MiB 即就绪)
        CRIU->>FUSE: 进程缺页触发 FUSE read(offset, size)
        FUSE->>P2P: 未命中 256 KiB Chunk 时高优 Range 拉取 (P2P 流失败自动回退仓库)
        FUSE-->>CRIU: 写入本地稀疏缓存并唤醒 Condvar 返回
    and 后台高吞吐预取与预读
        FUSE->>P2P: 合并间距 <= 1 MiB 的热区间 (最大 4 MiB/批) 并发拉取 + 内核 readahead
    end
```

### 3.1 四项关键可靠性与性能保障

1. **P2P Iroh 流式校验与 Range 自动回退**（`src/snapshot/p2p.rs`、`src/snapshot/resolver.rs`）：
   - 快照提交后自动向集群广播 `DumpLayer` P2P 制品；
   - 在 `oss` 后端上，整层拉取走 `stream_to_file` 边流式校验 Bao 树与 SHA-256 边直写目标缓存（无二次拷贝，校验通过前绝不污染缓存）；FUSE 懒加载 Range 读取优先走 P2P `fetch_byte_range`，一旦对端流中断立即丢弃残片、标记 `peer_failed` 并无缝切回对象存储 Range GET；
   - 在 `posix_fs` 共享文件仓库上，前置校验本地文件存在性并强制 `peer = None`（严格遵守 POSIX 不从 Peer 修复缺失文件的不变量），同时完整支持基于 `pread` 的 FUSE 懒加载。
2. **相对符号链接与跨目录自动重瞄准（`chain::reaim_links`）**：
   - CRIU 在容器自身的挂载命名空间内相对于镜像目录打开 `pages-*.img`，因此 FUSE 链接必须使用相对路径；每当目录在缓存组装或收编移动导致层级变化时，`reaim_links` 自动重算并更新跳出树外的相对软链。
3. **`OnceCell<Unpacked>` 原子钉住与 `LazyStore` 优雅析构**：
   - `DumpCache` 将目录路径与 `pins: Vec<Arc<LazyLevel>>` 在同一个 `OnceCell<Unpacked>` 中原子发布，杜绝并发等待协程拿到未钉住的句柄而引发提前卸载 `SIGBUS`；
   - `LazyStore` 析构时通过 `Queue::closed` 标志唤醒并回收所有后台预取线程，防止线程与 `Arc` 引用泄漏。
4. **暂停与自包含导出自动物化（`materialize_lazy`）**：
   - 当映射着 FUSE 懒加载层的沙箱执行持久化 `Pause` 或捕获 `self-contained` 快照时，自动等待相关层拉取完毕并将软链原地物化为实体硬链接文件，确保快照可跨服务端重启与跨集群独立存活。

---

**下一篇阅读建议**：继续阅读 **[第 4 篇：共享内核下的纵深安全隔离教程——UserNS、Idmapped Mounts、防逃逸挂载与多租户防侧信道](./04-security-isolation-and-multi-tenancy.md)**，了解包含 `DumpScope` 强类型跨暂停保留在内的五层容器安全隔离体系与生产配置方法。
