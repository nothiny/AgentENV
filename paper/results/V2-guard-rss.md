# V2 守卫下的 RSS 增长

> 状态：已测试（待下结论）　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

Go、jemalloc、glibc 在 CT-share-u 与 CT-runc-u 上第 N 轮的 RSS 与 PSS 差；≤ 工作集 10%。

## 相关工作

没有找到对应的已有工作。"守卫拒绝 `MADV_DONTNEED` 后 RSS 增长多少"是我们的设计引入的代价，需要自己量化，并写进 §4 和局限部分。

## 方法与命令

1. **复用 V1 已采集的 E18 数据并核对完整性**
   - 检查 4 个轮次目录的 `exit-status`（均为 `0`）与 `checks.jsonl`（均为 `0 failed`）：
     ```bash
     docker exec -u 0 yzd-aenv-ct-dev bash -c "head -v /state/bench/week1/E18/{CT-share-u,CT-runc-u}/r{1,2}/exit-status"
     ```
   - 原始采集命令（已在 V1 执行）：
     ```bash
     docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv yzd-aenv-ct-dev \
       bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E18 E18 CT-share-u,CT-runc-u 2 -- --mib 1024 --samples 6"
     ```

2. **指标汇总与逐实例分析**
   ```bash
   docker exec -u 0 yzd-aenv-ct-dev python3 /state/bench/week1/tools/analyze_v2.py
   docker exec -u 0 yzd-aenv-ct-dev python3 /state/bench/week1/tools/inspect_v2_inst.py
   ```

## 环境

- **宿主机 / 容器**：`yzd_106`（`sigma106`） / `yzd-aenv-ct-dev`
- **AgentENV-ct HEAD**：`1dbd5cc33ea8a60b2366c39f469e514b00a038bf`
- **CRIU sha256**：`5a2e6745b6c2ad2528cfc71a6dcb3d66367f37f372aa833765b546ca95fc3098`（`/var/tmp/i_yinzida/aenv-ct/state/criu-shared/criu`）
- **内核版本**：`Linux sigma106 6.8.0-138-generic #138~22.04.1-Ubuntu SMP PREEMPT_DYNAMIC Fri Aug  7 13:43:15 UTC  x86_64 x86_64 x86_64 GNU/Linux`
- **uptime（V2 分析时）**：`15:04:55 up 68 days,  6:18,  9 users,  load average: 8.83, 9.30, 11.09`
- **数据目录**：
  - E18 原始数据：容器 `/state/bench/week1/E18/{CT-share-u,CT-runc-u}/r{1,2}/`（宿主机 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/E18/{CT-share-u,CT-runc-u}/r{1,2}/`）
  - 分析脚本：容器 `/state/bench/week1/tools/{analyze_v2.py,inspect_v2_inst.py}`

## 结果

原始数据路径：`/state/bench/week1/E18/{CT-share-u,CT-runc-u}/r{1,2}/samples.jsonl` 及 `checks.jsonl`。

### 表 1：各运行时 `rss_mib`、`pss_mib`、`memcg_current_mib` 与 `image_mapped_mib`

每轮先取 4 个实例的平均值，再取 2 轮的中位数（单位：MiB）；差值为 `share − runc`，百分比分母为 `1024 MiB`。

#### 1a. `py`（Python，glibc malloc）

| state (cycle) | share RSS | runc RSS | ΔRSS (% of 1024) | share PSS | runc PSS | ΔPSS (% of 1024) | share memcg | runc memcg | share image_mapped |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| launched (0) | 15.8 | 1147.2 | -1131.4 (-110.5%) | 9.9 | 1141.8 | -1131.9 (-110.5%) | 19.3 | 1155.3 | 0.9 |
| step 1 | 1153.3 | 1154.1 | -0.7 (-0.1%) | 627.9 | 1148.6 | -520.8 (-50.9%) | 467.6 | 1163.4 | 1131.2 |
| step 2 | 1157.2 | 1157.9 | -0.7 (-0.1%) | 694.6 | 1152.5 | -457.9 (-44.7%) | 555.0 | 1166.6 | 1132.3 |
| step 3 | 1158.8 | 1159.6 | -0.8 (-0.1%) | 738.5 | 1154.2 | -415.7 (-40.6%) | 613.6 | 1168.3 | 1133.0 |
| step 4 | 1160.4 | 1161.2 | -0.8 (-0.1%) | 771.4 | 1155.9 | -384.4 (-37.5%) | 657.8 | 1169.6 | 1133.3 |
| step 5 | 1162.0 | 1162.8 | -0.8 (-0.1%) | 917.6 | 1157.4 | -239.9 (-23.4%) | 658.3 | 1171.5 | 1133.8 |
| shrink (6) | 1147.8 | 1157.2 | -9.3 (-0.9%) | 911.3 | 1151.8 | -240.5 (-23.5%) | 681.7 | 1165.7 | 1119.9 |

#### 1b. `pyjemalloc`（Python + `LD_PRELOAD` jemalloc）

| state (cycle) | share RSS | runc RSS | ΔRSS (% of 1024) | share PSS | runc PSS | ΔPSS (% of 1024) | share memcg | runc memcg | share image_mapped |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| launched (0) | 670.6 | 1192.9 | -522.3 (-51.0%) | 664.6 | 1187.5 | -522.9 (-51.1%) | 678.3 | 1204.0 | 0.8 |
| step 1 | 1199.8 | 1201.3 | -1.4 (-0.1%) | 1108.5 | 1195.9 | -87.4 (-8.5%) | 1095.8 | 1213.5 | 521.6 |
| step 2 | 1202.7 | 1204.2 | -1.4 (-0.1%) | 1151.5 | 1198.7 | -47.3 (-4.6%) | 1152.0 | 1215.9 | 522.9 |
| step 3 | 1204.3 | 1205.7 | -1.4 (-0.1%) | 1173.8 | 1200.3 | -26.4 (-2.6%) | 1182.8 | 1217.5 | 523.2 |
| step 4 | 1205.3 | 1206.3 | -1.0 (-0.1%) | 1185.6 | 1200.9 | -15.3 (-1.5%) | 1198.8 | 1217.8 | 523.7 |
| step 5 | 1207.0 | 1208.8 | -1.9 (-0.2%) | 1196.0 | 1203.4 | -7.5 (-0.7%) | 1193.5 | 1220.8 | 524.4 |
| shrink (6) | 1210.8 | 1207.3 | +3.5 (+0.3%) | 1202.3 | 1201.9 | +0.4 (+0.0%) | 1214.3 | 1219.3 | 524.9 |

#### 1c. `go`（Go，每轮 `FreeOSMemory`）

| state (cycle) | share RSS | runc RSS | ΔRSS (% of 1024) | share PSS | runc PSS | ΔPSS (% of 1024) | share memcg | runc memcg | share image_mapped |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| launched (0) | 17.8 | 1044.9 | -1027.0 (-100.3%) | 11.6 | 1039.5 | -1027.9 (-100.4%) | 20.9 | 1051.0 | 1.2 |
| step 1 | 1045.5 | 1045.4 | +0.1 (+0.0%) | 310.1 | 1040.0 | -729.9 (-71.3%) | 79.8 | 1053.1 | 978.3 |
| step 2 | 1045.7 | 1045.6 | +0.1 (+0.0%) | 350.4 | 1040.3 | -689.9 (-67.4%) | 120.3 | 1051.3 | 939.5 |
| step 3 | 1045.8 | 1045.7 | +0.1 (+0.0%) | 390.5 | 1040.4 | -649.9 (-63.5%) | 173.8 | 1051.4 | 889.6 |
| step 4 | 1045.9 | 1045.8 | +0.1 (+0.0%) | 426.5 | 1040.5 | -613.9 (-60.0%) | 222.4 | 1051.4 | 847.4 |
| step 5 | 1046.0 | 1045.9 | +0.1 (+0.0%) | 644.7 | 1040.6 | -395.9 (-38.7%) | 262.3 | 1051.8 | 800.7 |
| shrink (6) | 534.2 | 534.2 | -0.1 (-0.0%) | 332.0 | 528.9 | -196.9 (-19.2%) | 149.0 | 540.1 | 402.6 |

---

### 表 2：shrink 前后的回收量（`rss(step 5) − rss(shrink)`，单位：MiB）

每轮取 4 个实例的平均值，再取 2 轮中位数：

| lang | 配置 | rss(step 5) | rss(shrink) | 回收量 `step 5 − shrink` (med) | r1 / r2 |
|---|---|---:|---:|---:|---:|
| py | CT-share-u | 1162.0 | 1147.8 | +14.1 | +14.2 / +14.1 |
| py | CT-runc-u | 1162.8 | 1157.2 | +5.6 | +5.7 / +5.6 |
| pyjemalloc | CT-share-u | 1207.0 | 1210.8 | -3.8 | -3.4 / -4.3 |
| pyjemalloc | CT-runc-u | 1208.8 | 1207.3 | +1.6 | +2.9 / +0.2 |
| go | CT-share-u | 1046.0 | 534.2 | +511.9 | +511.9 / +511.8 |
| go | CT-runc-u | 1045.9 | 534.2 | +511.7 | +511.6 / +511.8 |

---

### 表 3：4 个实例的总 PSS（单位：MiB，2 轮中位数）

| lang | state (cycle) | CT-share-u 总 PSS | CT-runc-u 总 PSS | 差值 (share − runc) | share / runc |
|---|---|---:|---:|---:|---:|
| py | launched (0) | 39.7 | 4567.3 | -4527.6 | 0.009x |
| py | step 5 | 3670.2 | 4629.8 | -959.5 | 0.793x |
| py | shrink (6) | 3645.1 | 4607.2 | -962.1 | 0.791x |
| pyjemalloc | launched (0) | 2658.3 | 4750.0 | -2091.7 | 0.560x |
| pyjemalloc | step 5 | 4783.9 | 4813.7 | -29.8 | 0.994x |
| pyjemalloc | shrink (6) | 4809.3 | 4807.5 | +1.8 | 1.000x |
| go | launched (0) | 46.5 | 4158.1 | -4111.6 | 0.011x |
| go | step 5 | 2578.6 | 4162.3 | -1583.7 | 0.620x |
| go | shrink (6) | 1328.0 | 2115.6 | -787.6 | 0.628x |

---

### 正确性核对（`checks.jsonl`）

| 配置 | lang | `cycle ends in the same heap everywhere` 通过 / 失败 | 备注 |
|---|---|---:|---|
| CT-share-u | py | 12 / 0 | 2 轮 × 6 cycle 全通过 |
| CT-share-u | pyjemalloc | 12 / 0 | `pyjemalloc setup` 两轮均成功，2 轮 × 6 cycle 全通过 |
| CT-share-u | go | 12 / 0 | `go setup` 两轮均成功，2 轮 × 6 cycle 全通过 |
| CT-runc-u | py | 12 / 0 | 2 轮 × 6 cycle 全通过 |
| CT-runc-u | pyjemalloc | 12 / 0 | `pyjemalloc setup` 两轮均成功，2 轮 × 6 cycle 全通过 |
| CT-runc-u | go | 12 / 0 | `go setup` 两轮均成功，2 轮 × 6 cycle 全通过 |

## 发现的问题

1. **`go` 在 `CT-share-u` 下 `shrink` 同样回收了 511.9 MiB，且 `image_mapped_mib` 同步下降约 398 MiB**：`CT-share-u` 中 `go` 的 4 个实例（包括执行过 pause/resume 的 `inst0` 以及未执行 pause/resume 的 `inst1–3`）在 `shrink (6)` 均将 `rss_mib` 从 ~1046.0 MiB 降至 ~534.2 MiB（回收 +511.9 MiB，与 `CT-runc-u` 的 +511.7 MiB 一致）；其中 `image_mapped_mib` 从 800.7 MiB 降至 402.6 MiB（-398.1 MiB），`anon_mib` 从 245.5 MiB 降至 132.1 MiB（-113.4 MiB）。
2. **`py` 和 `pyjemalloc` 在无守卫的 `CT-runc-u` 下 `shrink` 也未回收 512 MiB**：`CT-runc-u` 中 `py` 仅回收 +5.6 MiB，`pyjemalloc` 仅回收 +1.6 MiB（`CT-share-u` 分别为 +14.1 MiB 和 -3.8 MiB）。
3. **`CT-share-u` 中 `step 4 -> step 5` 的 `pss_mib` 出现阶跃跳升**：逐实例数据（`r1`）显示，`inst0` 在第 4 轮 pause/resume 后，于 `step 5` 时其 `private_mib` / `pss_mib` 变为接近全量 `rss_mib`（`py`: `inst0 pss=1156.5 MiB` vs `inst1–3 pss=837.8 MiB`；`go`: `inst0 pss=1040.7 MiB` vs `inst1–3 pss=512.6 MiB`），同时 `inst0` 的 `anon_mib` 和 `memcg_current_mib` 反而低于 `inst1–3`（`py`: `inst0 anon=540.2 MiB` vs `inst1–3 672.3 MiB`）。
4. **`pyjemalloc` 在 `CT-share-u` 的 `launched (0)` 阶段 `rss_mib` 即达 670.6 MiB**：对应 `anon_mib = 659.9 MiB`、`image_mapped_mib = 0.8 MiB`（与 V1 中 `pyjemalloc` 初始 launch 存在 167,448 页 `nr_share_read` 一致）；而 `py` 与 `go` 在 `launched (0)` 时 `rss_mib` 仅 15.8 MiB 与 17.8 MiB。
5. **`CT-share-u` 的 `memcg_current_mib` 显著小于 `rss_mib`**：例如 `go step 1` 中 `rss_mib = 1045.5 MiB`、`image_mapped_mib = 978.3 MiB`，而单实例 `memcg_current_mib` 仅 `79.8 MiB`（`memcg_anon = 63.6 MiB`、`memcg_file = 10.7 MiB`），共享映射的快照文件页未计入各沙箱的 `memcg_current_mib`。

## 结论

**判定：** 在这三种负载上，守卫**没有带来可测的 RSS 增长**：每一轮 share 与 runc 的 RSS 差都在 ±0.2% 以内，shrink 时也在 ±0.9% 以内，满足"≤ 10%"。但 Python 的两组没有真正测到守卫，这一项只算部分完成。

1. **Go：内存照样归还。** EINVAL 之后，Go 回退到 `mmap(MAP_FIXED)`，shrink 时两种配置回收的量几乎一样（511.9 MiB 对 511.7 MiB）；CT-share-u 的 image_mapped 同步下降约 398 MiB，就是被这样覆盖掉的部分。所以对 Go 来说，守卫的代价不是 RSS，而是 VMA 碎片化和 mapped_ratio 下降（见 V1）。
2. **Python 两组测不出守卫的影响：shrink 时 runc 自己也几乎不归还内存**（py 5.6 MiB，pyjemalloc 1.6 MiB）。
   - glibc 主 arena 只在堆顶那块空闲时才 trim；
   - jemalloc 的衰减（decay）要靠之后的分配事件来推进。

   所以分配器根本没有发出 madvise，守卫无从起作用。要重测，工作负载需要改：shrink 后调用 `malloc_trim(0)`；jemalloc 设 `background_thread:true,dirty_decay_ms:0`。
3. **密度会随写入而流失。**
   - launch 时 4 个实例的总 PSS 只有 runc 的 0.9%（py、go）和 56%（pyjemalloc，受空洞读入拖累）；
   - 到 step 5 变成 0.79×（py）、0.62×（go）、0.99×（pyjemalloc：空洞读入的页加上脏页，几乎全部变成私有）。
   - 第 4 轮链被合并以后，inst0 的 PSS 跳到接近 RSS：合并出的镜像是这个沙箱私有的文件，它就不再和其他实例共享页。这是一个设计取舍，对"停放"主线影响很大，见问题 10。
4. **`memcg_current` 不计入共享的页缓存**（只计给第一个读入它的 cgroup）。论文里的内存一律用 PSS，并说明这一口径。

**后续：** 修正工作负载后重测 Python 两组（V2b）；问题 10 需要先做决定。
