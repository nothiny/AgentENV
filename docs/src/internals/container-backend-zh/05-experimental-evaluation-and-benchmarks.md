# AgentENV 容器后端技术文档系列 · 第 5 篇：实验评估与基准测试报告——性能、内存密度、消融分析与故障注入验证

> **系列导航**：[第 0 篇：导读与快速上手](./index.md) | [第 1 篇：统一底座与生命周期](./01-architecture-storage-and-lifecycle.md) | [第 2 篇：CRIU 共享页与链合并](./02-criu-shared-pages-and-chain-merge.md) | [第 3 篇：分层快照与 FUSE 懒加载](./03-distributed-chain-and-fuse-lazy-fetch.md) | [第 4 篇：纵深安全隔离教程](./04-security-isolation-and-multi-tenancy.md) | **第 5 篇（当前）**

本篇汇集了 AgentENV 容器后端（含 21 模块重构与 P2P/FUSE 懒加载完整闭环后）的全部实验评估数据、缺陷拦截复盘以及基准测试复现指南，旨在用可重复验证的实测指标回答四个核心问题：
1. 相比 **Firecracker 微虚拟机**与**原生拷贝模式 CRIU**，定制共享页容器在恢复延迟、多路 Full Fork、物理内存 PSS 与增量快照体积上表现如何？
2. 开启 `shared_pages` 后，随着工作集从只读演进到 10% 改写、100% 改写以及三代树状分支，单实例边际物理内存究竟如何增长？
3. 在跨节点分布式场景与连续 50 轮捕获长链场景下，`chain` 分层存储、`dump_lazy_fetch` FUSE 稀疏按需拉取与非阻塞自适应保根/换根后台合并能带来多少存储、网络拉取与尾延迟收益？
4. 在 `16 GiB` 严格内存限流、双 OCI 运行时（`runc`/`crun`）、高频并发写卷 Fork、Failpoint 故障注入与 `SIGKILL` 强杀崩溃下，系统是否正确且无资源泄漏？

---

## 1. 实验环境与有状态校验方法

- **硬件与宿主机环境**：
  - **CPU 与内存**：AMD Ryzen 7 9700X（单路 8 物理核 / 16 线程，SMT2，46.2 GiB DDR5 RAM）；全量功能与消融实验在施加了 **`memory.max = 16 GiB` cgroup v2 硬上限**的隔离特权容器中执行，确保零宿主机内存溢出且全程零 OOM。
  - **内核与存储**：`Linux 6.18.58.1-wsl2-aenv+ x86_64`，ZHITAI TiPlus7100 1TB NVMe SSD（ext4），启用 KVM API 12、ublk 控制设备、`/dev/fuse` 与 OverlayBD `v1.0.18-aenv.1`。
- **对比软件栈版本**：
  - **微虚拟机组（Firecracker）**：`Firecracker 1.15.1-patch-v2` + `vmlinux-6.18`（本次分支对 `src/sandbox/firecracker/` 改动为 **0 行**，保证基线绝对纯净）；
  - **原生拷贝容器组（Baseline Copy）**：`runc 1.1.15+ds1` + 仅含新内核 Socket 兼容修复的标准拷贝恢复 CRIU；
  - **定制共享页容器组（Patched Shared-Pages）**：`runc 1.1.15+ds1`（及双运行时测试中的 `crun 1.21`）+ 定制 **CRIU 4.3.1（`nothiny/criu@agentenv` `f92ed0f`）**，启用 `--share-pages`、`--share-pages-guard`、`--share-root-map`、`network-lock skip` 与后台 `merge-images`。
- **拒绝“空容器跑分”的严格状态校验**：所有基准测试在记录延迟和采集物理内存 PSS / cgroup `anon` 前，均强制要求恢复后的驻留进程通过**内存随机校验码（nonce / 确定性 PRNG 图案）、全量内存页 SHA-256 哈希遍历、Rootfs 文件代际校验以及独占持久化 Volume 读写隔离校验**。

---

## 2. 实验一：1 GiB 工作集下三后端全生命周期性能与内存密度对比

实验通过 `scripts/benchmark/oci/run.py` 在同一节点上对比三种后端配置。每个沙箱分配 2 vCPU、Python 3.12 环境与 `256 MiB` 独占持久化 Volume；常驻 Python 进程（`scripts/benchmark/oci/guest.py`）分配 **`1 GiB`（`262,144` 个 `4 KiB` 页）** `os.urandom` 高熵随机内存（杜绝内核零页去重干扰）。预热后采集多轮中位数（恢复指标汇总每轮 **4 并发实例**请求，Full Fork 为单次 API 并发克隆 **4 个子沙箱**，二次快照前每隔 100 页翻转 1 字节即改写 **`~1%` / `2,622` 页**，原始记录见 `benchmark-results/report.md` 与 `benchmark-results/summary.csv`）：

| 评估指标（1 GiB 高熵常驻内存 + 256 MiB 独占卷） | Firecracker | runc + 原生 CRIU (拷贝) | runc + 定制 CRIU (共享页) | 定制 CRIU 相对原生 CRIU 提升 |
| --- | ---: | ---: | ---: | --- |
| **首次快照捕获 API 延迟** (ms) | `3,299` | `1,952` | `2,905` | 含首次缓存建链，仍快于 Firecracker `11.9%` |
| **4 并发快照恢复 API 延迟** (ms) | `178` | `962` | **`517`** | **提速 `1.86×`（延迟降低 `46.3%`）** |
| **恢复至首条命令执行就绪** (ms) | `249` | `993` | **`550`** | **提速 `1.81×`（延迟降低 `44.6%`）** |
| **单次 4 子代 Full Fork API 延迟** (ms) | `313` | `2,109` | **`1,013`** | **提速 `2.08×`（延迟降低 `52.0%`）** |
| **4 个恢复实例总物理内存 PSS** (MiB) | `1,297` | `4,168` | **`1,066`** | **内存降低 `74.4%`（净省 `3.1 GiB`，比 FC 低 `17.8%`）** |
| **改写 ~1% 页后二次快照 API 延迟** (ms) | `334` | `1,914` | **`542`** | **提速 `3.53×`（延迟降低 `71.7%`）** |
| **首次快照新增进程 Dump 体积** (MiB) | N/A | `1,037.6` | `1,037.6` | 同为完整 1 GiB 随机页镜像 |
| **改写 ~1% 页后新增进程 Dump 体积** (MiB) | N/A | `1,038.5` | **`13.0`** | **体积缩减 `98.7%`（减小近 `80×`）** |

> [!TIP]
> **关键发现**：
> - **单机内存密度跃升近 `4×` 并反超微虚拟机**：4 个实例全部读完并校验完整 1 GiB 内存后，原生拷贝模式消耗 `4,168 MiB` PSS；定制共享页模式 4 个实例合计仅占 **`1,066 MiB` PSS**，且由于无需运行 4 个独立 Guest Linux 内核与 VMM 进程，总内存占用比 Firecracker（`1,297 MiB`）还节省 **`231 MiB`（`17.8%`）**。
> - **11 项全生命周期语义校验全绿**：包括模板构建、删除源实例与源卷后的快照独立启动、同 ID 暂停恢复、重启后恢复、4 子代并发写隔离及增量父层复用在内的 11 项语义测试在三组后端下均 **100% `PASS`**（`benchmark-results/correctness.md`）。

---

## 3. 实验二：Shared-Pages COW 受控消融与三代树状分支评估（256 MiB × 4，CRIU 4.3.1）

为剥离其他变量、精确测量 `--share-pages` 开关本身对并发吞吐和不同脏页比例下物理内存分配的影响，我们使用 **CRIU 4.3.1** 运行了 `scripts/tests/container-backend-sharedpages/sharedpages.sh`（源沙箱驻留 `256 MiB` PRNG 图案进程 `pattern.c`，并发拉起 **4 个沙箱**，依次推进至空闲、全量读取、改写 10% 页面、改写 100% 页面）：

| 测量阶段 / 评估指标（`256 MiB` 工作集 × 4 并发） | `shared_pages = false` | `shared_pages = true` | 消融收益分析 |
| --- | ---: | ---: | --- |
| **4 并发批量恢复总墙钟耗时** (Batch Wall) | `910 ms` | **`358 ms`** | **批量恢复吞吐提速 `2.54×`（耗时降低 `60.7%`）** |
| **单实例 HTTP 请求总耗时** | `832 ~ 832 ms` | **`319 ~ 322 ms`** | **端到端 API 延迟降低 `61.4%`** |
| **单实例 CRIU `restore_ms`** | `321 ~ 329 ms` | **`207 ~ 217 ms`** | 省去页拷贝系统调用，单实例内核恢复耗时降低 `34.8%` |
| **单实例边际匿名内存 `anon` — 空闲 (Idle)** | `+270 MiB` | **`+10 MiB`** | **启动即省去 `96.3%` 匿名物理页分配** |
| **单实例边际匿名内存 `anon` — 全量读完 256 MiB** | `+270 MiB` | **`+11 MiB`** | **全量只读遍历零 COW 膨胀，节省 `95.9%` 匿名页** |
| **单实例边际匿名内存 `anon` — 改写 10% (25.6 MiB)** | `+271 MiB` | **`+37 MiB`** | **精确按需 COW（仅 ~10 MiB 进程基数 + ~27 MiB 实际脏页）** |
| **单实例边际匿名内存 `anon` — 改写 100% (256 MiB)** | `+271 MiB` | **`+269 MiB`** | 100% 覆写后平滑收敛至常规水平，无任何额外开销 |
| **共享映射上 `MADV_DONTNEED` 返回值** | `0`（匿名页清零） | **`EINVAL / errno 22`** | Seccomp 精确拦截共享区间清退，源实例匿名内存不受影响 |

**三代混合树状分支实测**（在同一测试中继续对共享页实例执行 `改写 10% → Pause/Resume → 改写 1% → 二次 Pause/Resume → 2×2 子代/孙代 Full Fork → 连续增量 Snapshot → 服务重启跨代恢复`）：
- **增量归档精确度**：改写 10% 后首次 Pause 归档仅 **`27 MiB`**（总工作集 256 MiB）；再改写 1% 后二次 Pause 归档仅 **`4 MiB`**（`capture_ms = 243 ~ 291 ms`）；Fork 子代再改写 1% 后二次 Snapshot 归档仅 **`7 MiB`**（冻结窗口 `frozen_ms = 220 ~ 266 ms`）。
- **隔代一致性与持久性**：全部 4 个子代与孙代均保持 `shared_pages = true` 及 `MADV_DONTNEED` 防护，孙代全量覆写 100% 内存不影响兄弟与父代；服务端重启清空缓存后，暂停的子代与链式快照均完整恢复。

---

## 4. 实验三：双节点跨机谱系演化——`self-contained` vs `chain` vs FUSE `lazy` 全绿对比（128 MiB）

使用 `scripts/tests/container-backend-sharedpages/multinode-chain.sh` 模拟双节点（Node A 与 Node B，在每次远程 Range 读取上注入 `20 ms` 网络 RTT 延迟）上的 4 代跨机快照传递：Node A 捕获初始快照 `S1` → 恢复并改写 1% 捕获 `S2` → 再改写 1% 捕获 `S3`（自动提取并记录 `32,440` 个热页）→ **冷节点 Node B** 跨机拉起三层链 `S3`（总链体积 `304,066,046 B`）、接着拉起同谱系祖先 `S2` → Node B 改写 10% 捕获 `S4` → **回迁 Node A** 拉起四层链 `S4`：

| 快照布局与拉取策略 | `S1` / `S2`(+1%) / `S3`(+1%) / `S4`(+10%) 仓库增长 | 4 代累计仓库占用 | 冷节点 Node B 首次拉起三层链 `S3` 同步解包量 / 就绪前按需拉取量 | Node B 接着拉起同谱系祖先 `S2` 解包量 / 延迟 | Node A 拉起跨机 `S4` 同步解包量 / 就绪前按需拉取量 |
| --- | --- | ---: | --- | --- | --- |
| **`self-contained`（单包全链）** | `+284` / `+134` / `+138` / `+154 MiB` | `711 MiB` | 同步解包 `138 MiB` | 重复解包 `134 MiB` / `375 ms` | 同步解包 `154 MiB` |
| **`chain`（分层预解包）** | `+284` / **`+3`** / **`+2`** / **`+15 MiB`** | **`304 MiB`** | 同步解包 `136 MiB`（3 层） | **零解包 `0 MiB` / `197 ms`（`1.90×`）** | 仅解包顶层 `15 MiB`（底 3 层命中） |
| **`chain` + `dump_lazy_fetch`（FUSE 懒加载）** | `+284` / **`+3`** / **`+2`** / **`+15 MiB`** | **`304 MiB`** | **同步解包 `0 MiB`！仅按需拉取 `2.74 MiB` + 元数据 `218 KB`（占全链 `< 1%`）即达 `ready`** | **零解包 `0 MiB`、零网络拉取 `0 B`** | **同步解包 `0 MiB`！仅按需拉取 `2.00 MiB` + 元数据 `425 KB` 即达 `ready`** |

- **仓库增量瘦身 `90.1% ~ 98.5%`**：`chain` 与 `lazy` 模式下每次派生快照仅上传顶层薄增量，4 代累计仓库占用从 `711 MiB` 降至 **`304 MiB`（节省 `57.2%`）**；
- **冷节点 `< 1%` 数据传输即刻就绪**：在 `dump_lazy_fetch = true` 模式下，冷节点 Node B 面对 `304 MiB` 的三层快照链 `S3`，无需整包下载解压缩，仅通过 Tar 尾部索引拉取 **`218 KB` 元数据**并在 CRIU 恢复与首条探针就绪前按需拉取 **`2.74 MiB`（`2,741,248 B`）页面块**——**不到全链体积的 `1%`** 即让沙箱进入可服务状态，与此同时后台预取线程并行利用空闲带宽预热 `hotset.json` 热页（就绪时刻后台累计预热已达 `135.9 MiB`），彻底消除了冷节点大内存快照的网络传输阻塞窗口。

---

## 5. 实验四：连续 50 轮紧凑捕获与深度链后台合并 / 热集重映射压测

1. **50 轮连续 `Pause / Resume` 长链收敛实验**（`1 GiB` 内存每轮改写 1%，`dump_flatten_depth = 4`）：
   - **尾延迟优化**：改为前台无等待继续增量捕获 + 后台 `MergeScheduler` 合并完成后 `adopt_merge/relink` 换基底后，**Pause P90 延迟从同步等待时的 `920 ms` 降至 `772 ms`**（合并后首次 Pause 从 `909 ms` 降至 `~755 ms`）；
   - **100% 合并采纳率**：50 轮共触发 **13 次后台合并，13 次全部被后续代际采纳**，全过程链深稳定维持在 **`2 ~ 5` 层**，**0 次**退化为全量重转储。
2. **深度链专项边界压测**（`dump_flatten_depth = 2` + `shared_pages_upper_map = true` + `dump_lazy_hotset_remap = true`）：
   - 连续 4 代演化实测确认：后台 `criu merge-images --keep-root` 保根合并耗时仅 **`11 ~ 14 ms`**；`adopt_merge` 在线硬链接切换父链耗时仅 **`0 ~ 2 ms`**；换根/压平后的 `hotset::remap` 在 **`23 ms`** 内完成 `164` 段连续区间（共 `16,220` 个活跃热页）向合并后新层的精确重映射。

---

## 6. 实验五：全栈正确性、双运行时、安全隔离、崩溃恢复及 5 项缺陷闭环复盘

在 21 模块可维护性重构落地后，我们在 `memory.max = 16 GiB` 隔离环境（服务端与守护进程日常活跃内存仅 `320 ~ 870 MiB`，服务端匿名内存仅 `1.5 ~ 2.6 MiB`）下重新执行了全量单测与端到端回归套件：

| 验证类别 | 测试套件 | 结果与核心验证结论 |
| --- | --- | --- |
| **静态门禁与全栈单测** | `cargo fmt`、全工作区 `clippy --all-targets --all-features -D warnings`、`agentenv --lib`（含特权 `--ignored` FUSE/netns 用例）、`aenv` CLI、Go `services/` | **全零警告；`1,217+` 项核心单测（容器子模块 `92` 项）+ `141` 项 CLI 单测 + 6 个 Go 包单测全部 `PASS`（`0 failed`）** |
| **启动快速失败与无 KVM 节点** | 非 root 启动校验、`c1/smoke.sh`、`c2/smoke.sh`、`c2b/smoke.sh`、`c3/smoke.sh`×3、`pause/pause.sh`（**`runc 1.1.15` & `crun 1.21`**）、`snapshot/snapshot.sh`（12 并发门控） | **全部 `PASS`**；非 root 启动在拉起守护进程前即快速退出；无 `/dev/kvm` 节点顺利构建多步容器模板；12 并发恢复 `restore_ms` 稳定在 `170 ~ 185 ms` |
| **Full Fork 内存—卷同刻一致性** | `fullfork/fork.sh` + `consistency.sh`（`genlog.c` 每毫秒写一页序号并 `fsync`，计数器仅在内存） | **全部 `PASS`**；所有并发 Fork 子代磁盘日志均为 `1..N` 严格连续无断层、无乱码 |
| **纵深安全隔离与租户隔离** | `isolation/isolation.sh`（`user_namespace = true/false`、`probe.c` 系统调用探针、`io.max`、`DumpScope` 多租户映射） | **全部 `PASS`**：双沙箱分配独立非特权主机 UID `268500992` / `268566528` 且落盘仍为 `uid 0`；`20 MiB/s` `io.max` 限速下 `60 MiB` 直写精确写入 `62,914,560 B`、耗时 `3,053 ms`；同租户共享页 `inode`、异租户物理隔离 |
| **多节点混合网关路由** | `c6/multinode.sh`（Go Gateway + Scheduler + 容器节点 + Firecracker 节点） | **`18/18` 项检查全部 `PASS`**：容器请求与容器模板 100% 路由至容器节点，Firecracker 请求路由至 FC 节点，未知后端返回 `400` |
| **故障注入与 `SIGKILL` 崩溃自愈** | `review/regressions.sh`（Failpoint 多盘中途失败、`subPath` 恶意软链）+ `recovery/crash.sh`（双后端持卷时连续两轮 `SIGKILL`） | **全部 `PASS`**：恶意软链 `subPath` 100% 拦截且无设备残留；`SIGKILL` 后 **1s 内重启对账完毕**，死沙箱持有的卷立即可删，iptables/veth/ublk 100% 回归基线 |

> [!NOTE]
> **测试与代码走查联合捕获并闭环的 5 项真实工程缺陷复盘**：
> 1. **共享 POSIX 仓库下的 FUSE 懒加载分支顺序回归（P0）**：`multinode-chain.sh` 捕获到 P2P 接入时将 `locate_blob` 本地路径短路置于 `if lazy` 之前，导致 `PosixFsRepository` 绕过了 FUSE 按需 Range 读取；现已修正为先校验本地文件存在性（遵守 POSIX 绝不从 P2P 修复缺失文件约束），再进入 `if lazy` 分支以 `peer = None` 构造 `RepositoryRange`，三组跨机模式全绿通过。
> 2. **`DumpCache` 并发初始化的懒加载层引用原子发布竞态（P1）**：原先 `Entry` 将目录路径与 `Vec<Arc<LazyLevel>>` 保活引用分步写入，极端并发下后唤醒者可能拿到空保活列表导致 FUSE 提前卸载或误触发本地 `merge-images`；现已合并为单一 `OnceCell<Unpacked>` 原子发布。
> 3. **多租户 `dump_scope` 跨 `Pause → Resume → Snapshot` 丢失（P1）**：可维护性审查发现 `ContainerPausedState` 原先未持久化租户作用域，暂停恢复后再打快照会退化为未隔离缓存键；现已引入 `DumpScope`（`t<16-hex>`）并在 `ContainerPausedState` 与 `SandboxProfile` 中强制贯穿持久化，新增单测锁定。
> 4. **`LazyStore` 后台预取线程退出泄漏与摘要前缀误匹配（P2）**：原先 `LazyStore` 析构时后台预取线程持有的 `Arc<Shared>` 循环引用会导致线程驻留，且 `prefetch` 使用 `starts_with` 匹配摘要；现已在 `Queue` 中增加 `closed` 标志 + `Drop` 广播唤醒干净回收线程，并改为完整 `"sha256:..."` 精确相等匹配。
> 5. **Linux 6.16+ 新内核对 CRIU 4.3.1 的版本依赖与非 root 启动时序（P1/P2）**：在 `6.18` 内核上旧版 `CRIU < 4.3` 因 `getsockopt` 行为变更导致活动 Socket 捕获报错；现已切换至定制 **CRIU 4.3.1**，在 `caps.rs` 增加新内核旧版 CRIU 主动告警，并将 root/运行时校验前移至 `setup::check_container_runtime()` 快速失败。

---

## 7. 实验与基准测试一键复现手册

若需在本地或评测机上复现本报告中的实验，可按如下步骤在隔离开发容器中执行：

```bash
# 1. 编译定制 CRIU 4.3.1 与核心二进制
bash images/criu/build.sh /tmp/aenv-criu
cargo build --release -p agentenv --bin server -p uvm-ublk-daemon --bin uvm-ublk-daemon -p aenv --bin aenv

# 2. 运行 Rust 核心单元测试（含容器后端 21 个子模块单测）与 Go 调度器单测
cargo test -p agentenv --lib sandbox::container
make -C services test

# 3. 复现实验一：三后端（Firecracker / 原生 CRIU / 定制共享页 CRIU）1 GiB 生命周期与 PSS 对比基准
python3 scripts/benchmark/oci/run.py --help

# 4. 在特权测试容器中复现实验二～五的专项端到端套件（示例）
export AENV_CONTAINER_CRIU_PATH=/tmp/aenv-criu/criu
bash scripts/tests/container-backend-isolation/isolation.sh          # 纵深安全隔离与 DumpScope 多租户测试
bash scripts/tests/container-backend-pause/pause.sh                  # 持久化 Pause/Resume (可设 PAUSE_RUNTIME=crun)
bash scripts/tests/container-backend-fullfork/consistency.sh         # Full Fork 内存与持久化卷同刻原子一致性
bash scripts/tests/container-backend-sharedpages/sharedpages.sh      # 256 MiB x 4 共享页消融与三代树状分支
bash scripts/tests/container-backend-sharedpages/multinode-chain.sh  # 双节点 chain / lazy / self-contained 全绿对比
bash scripts/tests/container-backend-c6/multinode.sh                 # 多节点 Gateway + Scheduler 混合调度
bash scripts/tests/container-backend-recovery/crash.sh               # 双后端运行期 SIGKILL 崩溃对账恢复
```
