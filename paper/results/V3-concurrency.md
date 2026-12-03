# V3 32 并发以上的串行瓶颈

> 状态：yzd_106 趋势已测（待新机器正式测量与下结论）　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

N=1..128 恢复总时间与 FC 的交叉点；定位串行资源。

## 相关工作

| 工作 | 发现 | 对我们的用处 |
|---|---|---|
| [SOCK](https://usenix.org/conference/atc18/presentation/oakes)（ATC'18） | 高并发下 network namespace 和 mount namespace 有扩展性瓶颈；绕开后比 Docker 快 18 倍 | mount namespace 是我们的候选瓶颈。netns 由 warm pool 预建，可以用 `BENCH_POOL_LOW` 的对照来排除 |
| [RunD](https://www.usenix.org/system/files/atc22-li-zijun-rund.pdf)（ATC'22） | 高并发启动时 cgroup 创建是串行的；改用"预建 cgroup + rename"的池 | 对应候选瓶颈"cgroup 创建"，如果定位到这里，可以借鉴它的修法 |
| [Liu 等，安全容器网络启动](https://bohrium.dp.tech/paper/arxiv/59a02e68b161e8ad1a7b6df6) | RTNL mutex 和 spinlock 竞争；按阶段限流后，端到端启动时间缩短 18.8% | 与"调大 `restore_concurrency` 后单次变慢、总时间不变"一致：后面有共享锁 |
| [SEUSS](https://arxiv.org/pdf/1910.01558) | 每多一个并发创建，最短创建时间增加约 60 ms | 并发启动线性变慢的先例 |
| [σCRIU](https://dspace.mit.edu/handle/1721.1/164651)（MIT，2025） | 为突发并行改造 CRIU：按需分页、压缩元数据 | 最接近"大量并发 CRIU 恢复"，只读过摘要 |

**定位清单：** cgroup 创建（RunD）、mount namespace（SOCK）、RTNL 和 netns（Liu 等）、runc 自身。perf 和 `perf lock` 重点看 `cgroup_mutex`、`namespace_sem`、`rtnl_mutex`。

**论文写法：** "与 SOCK 和 RunD 观察到的一致，我们定位到 X；采用 Y 后……"

> 以上细节来自搜索摘要，写进论文前要核对原文数字。

## 方法与命令

（新机器正式测量待补；yzd_106 趋势实验见下节。）

## 环境

（新机器环境待补；yzd_106 环境见下节。）

## 结果

（新机器正式测量结果待补；yzd_106 趋势结果见下节。）

## yzd_106（趋势）

### 方法与命令

本机无法运行 Firecracker，按用户确认本次仅跑 `CT-share-u`。另因 `BENCH_POOL_LOW=128` 触发 `profiles.py` 未同步抬高 `high_watermark` 的 bug，经用户授权在 `/home/i_yinzida/AgentENV-ct/scripts/benchmark/aenvbench/profiles.py` 做最小临时修改（未 commit/push，详情见“发现的问题”）后执行：

1. **前置检查**
   ```bash
   ss -ltn | grep -c ':18000 '                    # 0
   ps -u i_yinzida -o args | grep -c '[r]un.sh'   # 0
   free -g                                        # available: 450 GB（组 1 前）、449 GB（组 2 前）
   docker exec -u 0 yzd-aenv-ct-dev bash /state/aenv-ct-root-setup.sh
   docker exec yzd-aenv-ct-dev grep -n "set" /src/scripts/benchmark/bench.py
   ```

2. **组 1：扫描 N（`CT-share-u`，2 轮，`--mib 1024 --levels 1,8,32,64,128`，`BENCH_POOL_LOW=128`）**
   - 同步每 2 秒采样宿主机 `/proc/pressure/{cpu,io,memory}` 与 `uptime` 写入 `/state/bench/week1/tools/v3_g1_psi.log`。
   ```bash
   docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv \
     -e BENCH_POOL_LOW=128 yzd-aenv-ct-dev \
     bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/V3/E3 E3 CT-share-u 2 -- --mib 1024 --levels 1,8,32,64,128"
   ```

3. **组 2：扫描 `restore_concurrency`（`rc = 8, 32, 128`，`CT-share-u` 各 1 轮，`--mib 1024 --levels 32,64,128`，`BENCH_POOL_LOW=128`）**
   ```bash
   for rc in 8 32 128; do
     docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv \
       -e BENCH_POOL_LOW=128 yzd-aenv-ct-dev \
       bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/V3/E3-rc$rc E3 CT-share-u 1 -- --mib 1024 --levels 32,64,128 --set restore_concurrency=$rc"
   done
   ```
   - 跑完后核对三轮 `server.toml` 均确认写入 `restore_concurrency = 8 / 32 / 128`（行 427）。

4. **分析脚本**
   ```bash
   docker exec -u 0 yzd-aenv-ct-dev python3 /state/bench/week1/tools/analyze_v3.py
   ```

### 环境与宿主机负载

- **宿主机 / 容器**：`yzd_106`（`sigma106`） / `yzd-aenv-ct-dev`
- **AgentENV-ct HEAD**：`1dbd5cc33ea8a60b2366c39f469e514b00a038bf`
- **CRIU sha256**：`5a2e6745b6c2ad2528cfc71a6dcb3d66367f37f372aa833765b546ca95fc3098`
- **内核版本**：`Linux sigma106 6.8.0-138-generic #138~22.04.1-Ubuntu SMP PREEMPT_DYNAMIC Fri Aug  7 13:43:15 UTC  x86_64 x86_64 x86_64 GNU/Linux`
- **每组开始时的 `uptime`**：
  - 组 1 开始前：`15:19:27 up 68 days,  6:33, 10 users,  load average: 7.77, 8.41, 9.67`（`r2` 开始时：`load average: 12.86, 9.63, 10.02`）
  - 组 2 `rc=8` 开始前：`15:22:22 up 68 days,  6:36, 10 users,  load average: 10.40, 10.30, 10.25`
  - 组 2 `rc=32` 开始前：`15:23:05 up 68 days,  6:36, 10 users,  load average: 23.66, 13.90, 11.48`
  - 组 2 `rc=128` 开始前：`15:23:48 up 68 days,  6:37, 10 users,  load average: 21.96, 14.72, 11.86`
- **数据目录**：
  - 组 1：容器 `/state/bench/week1/V3/E3/CT-share-u/r{1,2}`（宿主机 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/V3/E3/CT-share-u/r{1,2}`）
  - 组 2：容器 `/state/bench/week1/V3/E3-rc{8,32,128}/CT-share-u/r1`（宿主机 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/V3/E3-rc{8,32,128}/CT-share-u/r1`）
  - PSI 日志与分析脚本：容器 `/state/bench/week1/tools/{v3_g1_psi.log,analyze_v3.py}`

### 表 1（组 1）：扫描 N（`CT-share-u`，2 轮；FC 本机未跑）

| N | CT `launch_all_ms` 中位数 (r1 / r2) | CT `launch_first_ms` 中位数 | CT `launch_http_ms` p50 / p90 | CT `restore_ms` p50 / p90 | CT 每实例 `pss_mib` 中位数 | CT `node_cgroup_mib` 中位数 | FC / 比值 (CT ÷ FC) |
|---:|---:|---:|---:|---:|---:|---:|---|
| 1 | 445.8 (473.8 / 417.7) | 445.8 | 348.0 / 369.5 | 298.0 / 320.4 | 1032.1 | 12900.2 | N/A |
| 8 | 748.9 (774.0 / 723.9) | 648.0 | 568.9 / 616.8 | 374.0 / 437.0 | 133.3 | 13065.3 | N/A |
| 32 | 2154.3 (2099.4 / 2209.2) | 623.7 | 1262.0 / 1962.9 | 365.0 / 429.8 | 36.8 | 13608.7 | N/A |
| 64 | 4528.3 (4385.2 / 4671.4) | 721.7 | 2465.6 / 4132.4 | 387.0 / 487.9 | 21.3 | 14357.6 | N/A |
| 128 | 9633.9 (9034.2 / 10233.6) | 665.8 | 4527.9 / 8484.2 | 376.0 / 435.0 | 13.5 | 15878.8 | N/A |

### 表 2（组 2）：扫描 `restore_concurrency`（`CT-share-u`，各 1 轮）

| N | rc=8 `launch_all_ms` | rc=8 `restore_ms` p50 / p90 | rc=32 `launch_all_ms` | rc=32 `restore_ms` p50 / p90 | rc=128 `launch_all_ms` | rc=128 `restore_ms` p50 / p90 |
|---:|---:|---:|---:|---:|---:|---:|
| 32 | 2510.8 | 427.5 / 509.0 | 1639.5 | 860.0 / 893.3 | 1720.4 | 785.0 / 918.7 |
| 64 | 4621.1 | 394.0 / 475.8 | 3173.2 | 762.5 / 842.4 | 4079.6 | 1421.0 / 1485.1 |
| 128 | 9948.0 | 405.5 / 463.7 | 8856.9 | 883.5 / 1155.3 | 8869.8 | 3471.5 / 5264.1 |

### 表 3：阶段拆解（`CT-share-u`，N=128，`server.log` 中 `container ready` 事件，单位：ms）

（列举组 1 `r1` 默认并发及组 2 `rc=8, 32, 128` 各自的 N=128 波次，每项为 `p50 / p90`）

| 阶段字段 | G1 r1（默认 rc） | G2 rc=8 | G2 rc=32 | G2 rc=128 |
|---|---:|---:|---:|---:|
| `queued_ms` | 3971.5 / 7366.1 | 4031.5 / 7863.7 | 2207.0 / 5920.2 | 0.0 / 0.0 |
| `storage_ms` | 14.0 / 21.0 | 14.0 / 21.0 | 16.0 / 25.3 | 60.0 / 106.0 |
| `network_ms` | 0.0 / 5.0 | 0.0 / 295.6 | 4.0 / 1265.6 | 1.5 / 1973.3 |
| `slot_ms` | 0.0 / 0.0 | 0.0 / 295.6 | 0.0 / 1265.6 | 0.0 / 1971.3 |
| `netns_ms` | 0.0 / 0.0 | 0.0 / 0.0 | 0.0 / 0.0 | 0.0 / 0.0 |
| `veth_ms` | 0.0 / 0.0 | 0.0 / 0.0 | 0.0 / 0.0 | 0.0 / 0.0 |
| `dump_ms` | 0.0 / 0.0 | 0.0 / 0.0 | 0.0 / 0.0 | 0.0 / 0.0 |
| `spawn_ms` | 62.0 / 84.0 | 62.0 / 81.0 | 346.5 / 410.4 | 1336.0 / 2024.9 |
| `restore_ms` | 391.5 / 435.6 | 405.5 / 463.7 | 883.5 / 1155.3 | 3471.5 / 5264.1 |
| `envd_ms` | 5.0 / 16.0 | 5.0 / 16.0 | 5.5 / 16.0 | 3.0 / 13.0 |
| `init_ms` | 16.5 / 27.3 | 16.0 / 27.0 | 14.0 / 24.0 | 14.0 / 19.3 |
| `warm_slots == 0` 次数 | 6 / 128（r2 为 0 / 128） | 20 / 128 | 51 / 128 | 45 / 128 |

### 表 4：N=128 运行期间的宿主机 PSI 与负载（组 1，`v3_g1_psi.log`）

| 窗口（UTC） | 对应波次 | `uptime` 1m load | CPU PSI `some avg10` | IO PSI `some avg10` / `full avg10` | Mem PSI `some avg10` |
|---|---|---:|---:|---:|---:|
| 07:19:53 – 07:20:03 | G1 r1 N=128 | 10.21 – 12.61 | 0.00% | 14.37% – 22.79% / 13.67% – 22.36% | 0.00% |
| 07:20:41 – 07:20:55 | G1 r2 N=128 | 14.03 – 15.95 | 0.00% | 14.98% – 25.37% / 14.17% – 24.82% | 0.00% |

### 检查结果（`checks.jsonl`）

- **`launch verifies` 全部 0 失败**（HTTP 状态码均为 `201`）：
  - 组 1：`CT-share-u r1` 233/233 通过、`r2` 233/233 通过；
  - 组 2：`rc=8` 224/224 通过、`rc=32` 224/224 通过、`rc=128` 224/224 通过。

### 发现的问题

1. **`profiles.py` 的 `BENCH_POOL_LOW` 脚本 bug**：`/src/scripts/benchmark/aenvbench/profiles.py:37-40` 在处理 `BENCH_POOL_LOW=128` 时只替换了 `low_watermark = 128`，未同步调整模板默认的 `high_watermark = 64`，导致 `server` 启动直接报错退出：`Error: invalid network pool config: low_watermark (128) must be <= high_watermark (64)`。经用户授权在该文件临时加入 `high_watermark = max(existing, low_v)` 补丁后跑通（未 commit/push，待后续修复）。
2. **本机无法运行 FC**：本次 `yzd_106` 趋势实验仅采集 `CT-share-u`，无 FC 对照数据。
3. **调高 `restore_concurrency` 时 `spawn_ms`、`restore_ms`、`storage_ms` 同步膨胀**：N=128 时 `rc` 从 8 → 32 → 128，`launch_all_ms` 为 9948.0 → 8856.9 → 8869.8 ms（`rc=32` 与 `rc=128` 基本持平），但 `restore_ms` p50 从 405.5 → 883.5 → 3471.5 ms（p90 达 5264.1 ms），`spawn_ms` p50 从 62.0 → 346.5 → 1336.0 ms（p90 达 2024.9 ms），`storage_ms` p50 从 14.0 → 16.0 → 60.0 ms。
4. **`BENCH_POOL_LOW=128` 下连续波次仍出现 `warm_slots == 0` 导致 `slot_ms` 飙升**：在 `N=32 -> 64 -> 128` 连续推进时，N=128 出现 `warm_slots == 0`（G1 r1 6/128，G2 `rc=8` 20/128、`rc=32` 51/128、`rc=128` 45/128），`rc=32/128` 的 `slot_ms` p90 分别达 1265.6 ms 和 1971.3 ms（max 2016 ms）。
5. **宿主机持续存在背景 I/O 压力**：N=128 期间 CPU 与 Memory PSI 均为 `0.00%`，但 IO PSI `some avg10` 在 `14.37%–25.37%`（`avg300` 约 45%–50%），1 分钟 load 在 `10.2–23.7` 之间波动。

## 结论

**判定（yzd_106 的趋势）：** 恢复吞吐被一段串行开销卡住了。主图 1 能不能出现与 FC 的交叉点，取决于能否在新机器上定位并缩短这一段。

1. **默认的 `restore_concurrency=8`：**
   - `restore_ms` 一直稳定在 375–390 ms；
   - `launch_all_ms` 随 N 线性增长，大约每多一个实例多 75 ms，N=128 时 9.6 s；
   - 时间主要花在排队上：`queued_ms` 的 p50 是 4.0 s。
2. **把并发上限调到 32 或 128，总时间仍是 8.86 s，不再下降：**
   - `restore_ms` 的 p50 从 405 ms 涨到 883 ms 再到 3,472 ms；
   - `spawn_ms` 从 62 ms 涨到 347 ms 再到 1,336 ms；
   - 也就是说，稳态吞吐固定在每秒 14–15 次恢复，大约有 70 ms 的工作是串行做的。
   - `spawn_ms`（runc 启动进程）的膨胀最明显，嫌疑落在 runc 或 CRIU 启动阶段的全局锁、mount namespace、cgroup 上。
3. **对主线的影响：** 停放方案要求节点的恢复吞吐不低于 step 的速率。按每秒 14 次、think time 10 秒算，稳态下最多只能轮转大约 140 个停放的沙箱。所以这一段串行开销是新机器上的**第一优先级**（V3 新机器 prompt：perf 和 `perf lock`）。
4. **测量问题：** E3 连续扫描各档时，档与档之间 warm pool 来不及补满（每个槽大约 1.2 s），N=128 时有 45–51 次是现建网络槽。bench 需要在档之间等池子补满，否则 `slot_ms` 会污染结果，见问题 11。
5. **FC 在 yzd_106 上跑不了：** 交叉点只能在新机器上测。
