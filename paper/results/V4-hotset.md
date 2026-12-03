# V4 热集召回和精度

> 状态：已测试（待下结论）　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

召回 ≥ 80%，精度 ≥ 50%。

## 相关工作

| 工作 | 做法 | 和我们的区别 |
|---|---|---|
| [REAP](https://infoscience.epfl.ch/record/283308/files/asplos21-reap.pdf)（ASPLOS'21） | 假设工作集在多次调用间稳定，只在第一次调用时记录（guest 侧缺页）；启动时同步加载 | 谱系里工作集随代漂移，Lazy-stale 对照组就是为了证明这一点 |
| [FaaSnap](https://www.sysnet.ucsd.edu/~voelker/pubs/faasnap-eurosys22.pdf)（EuroSys'22） | 在宿主侧用 `mincore` 记录工作集，比 REAP 更完整；并发分页，guest 可以先开始执行 | 我们用 pagemap，在每次 capture 时零开销地重新采集，不需要单独的记录过程 |
| [Picocenter](https://www.cs.umd.edu/~dml/papers/picocenter_eurosys16.pdf)（EuroSys'16） | ActiveSet 预取；镜像在 S3 上时约 250 ms 完成恢复 | 跨节点懒恢复的早期先例 |

召回和精度这两个指标与上述工作的评估口径一致，可以放在同一个框架里比较。

> 以上细节来自搜索摘要，写进论文前要核对原文数字。

## 方法与命令

首次冒烟因 `hotset.sh` 传入 `"secure":true` 触发 `check_capture` HTTP 400（见“发现的问题”），经用户授权临时将 `/src/scripts/bench/hotset/hotset.sh` 第 148、171 行的 `"secure":true` 改为 `"secure":false`（未 commit/push）后依次执行：

1. **前置检查**
   ```bash
   ss -ltn | grep -c ':18000 '                                    # 0
   ps -u i_yinzida -o args | grep -c '[r]un.sh\|[h]otset.sh'      # 0
   C=yzd-aenv-ct-dev
   docker exec -u 0 $C bash /state/aenv-ct-root-setup.sh
   docker exec $C grep -c -a dump_lazy_hotset /target/release/server   # 1
   docker exec $C ls /src/scripts/bench/hotset/                        # hot.py hotset.sh hotset_report.py
   ```
   （`python:3.12` 镜像已在 V1 预热进 `/state/home/image-cache`。）

2. **冒烟测试（256 MiB，`hot` 模式）**
   ```bash
   docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=256 yzd-aenv-ct-dev \
     bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/week1/V4/smoke hot'
   docker exec -u 0 yzd-aenv-ct-dev python3 /src/scripts/bench/hotset/hotset_report.py /state/bench/week1/V4/smoke
   ```

3. **正式运行 `d20`（1024 MiB，20 ms 延迟，4 种模式）**
   ```bash
   docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=1024 -e HOT_DELAY_MS=20 yzd-aenv-ct-dev \
     bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/week1/V4/d20 "hot stale nohot eager"'
   docker exec -u 0 yzd-aenv-ct-dev python3 /src/scripts/bench/hotset/hotset_report.py /state/bench/week1/V4/d20
   ```

4. **正式运行 `d2`（1024 MiB，2 ms 延迟，3 种模式）**
   ```bash
   docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=1024 -e HOT_DELAY_MS=2 yzd-aenv-ct-dev \
     bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/week1/V4/d2 "hot stale nohot"'
   docker exec -u 0 yzd-aenv-ct-dev python3 /src/scripts/bench/hotset/hotset_report.py /state/bench/week1/V4/d2
   ```

5. **manifest 核对、日志摘录与清理**
   ```bash
   docker exec -u 0 yzd-aenv-ct-dev python3 /state/bench/week1/tools/check_v4_manifests.py
   docker exec -u 0 yzd-aenv-ct-dev rm -rf /state/hotset-iso.g0PF2y /state/hotset-iso.zRlPtc /state/hotset-iso.scBRCL
   ```

## 环境

- **宿主机 / 容器**：`yzd_106`（`sigma106`） / `yzd-aenv-ct-dev`
- **AgentENV-ct HEAD**：`1dbd5cc33ea8a60b2366c39f469e514b00a038bf`
- **CRIU sha256**：`5a2e6745b6c2ad2528cfc71a6dcb3d66367f37f372aa833765b546ca95fc3098`
- **内核版本**：`Linux sigma106 6.8.0-138-generic #138~22.04.1-Ubuntu SMP PREEMPT_DYNAMIC Fri Aug  7 13:43:15 UTC  x86_64 x86_64 x86_64 GNU/Linux`
- **uptime**：
  - 前置检查时：`15:31:14 up 68 days,  6:44, 10 users,  load average: 7.71, 10.44, 11.14`
  - `d20` 开始前：`15:48:12 up 68 days,  7:01, 10 users,  load average: 10.40, 12.13, 11.14`
  - `d2` 开始前：`15:54:11 up 68 days,  7:07, 10 users,  load average: 7.58, 9.88, 10.55`
- **数据目录**：
  - 冒烟：容器 `/state/bench/week1/V4/smoke`（宿主机 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/V4/smoke`）
  - `d20`：容器 `/state/bench/week1/V4/d20`（宿主机 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/V4/d20`）
  - `d2`：容器 `/state/bench/week1/V4/d2`（宿主机 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/V4/d2`）
  - 核对脚本与日志：容器 `/state/bench/week1/tools/{verify_v4.py,check_v4_manifests.py,v4_smoke.log,v4_d20.log,v4_d2.log}`
- **临时目录清理记录**：已完成 manifest 核对后删除三个 `hotset-iso` 目录：`/state/hotset-iso.g0PF2y`（smoke）、`/state/hotset-iso.zRlPtc`（d20）、`/state/hotset-iso.scBRCL`（d2）（另早期失败冒烟产生的 `/state/hotset-iso.pzdXAt` 与 `/state/hotset-iso.5HPrug` 也已删除）。

## 结果

### 1. 冒烟测试（`HOT_MIB=256`，`HOT_DELAY_MS=20`，`hot` 模式）

`hotset_report.py /state/bench/week1/V4/smoke` 原始输出：

| mode | S3 hot set | ready | fetched by ready | step 1 (in box / wall) | step 2 | demand | prefetch | recall | precision |
|---|---|---|---|---|---|---|---|---|---|
| hot | 94 MiB | 5493 ms | 275 MiB | 106.3 / 159 ms | 50.3 ms | 21 MiB | 254 MiB | 47% | 41% |

检查项：10/10 全部 PASS（0 FAIL）。

### 2. 正式运行 `d20`（`HOT_MIB=1024`，`HOT_DELAY_MS=20`，4 种模式）

`hotset_report.py /state/bench/week1/V4/d20` 原始输出：

| mode | S3 hot set | ready | fetched by ready | step 1 (in box / wall) | step 2 | demand | prefetch | recall | precision |
|---|---|---|---|---|---|---|---|---|---|
| hot | 366 MiB | 19811 ms | 1062 MiB | 474.4 / 533 ms | 230.1 ms | 65 MiB | 996 MiB | 46% | 42% |
| stale | 366 MiB | 19729 ms | 1061 MiB | 445.7 / 531 ms | 252.6 ms | 64 MiB | 997 MiB | 37% | 33% |
| nohot | 366 MiB | 1885 ms | 1061 MiB | 407.9 / 480 ms | 200.5 ms | 0 MiB | 1061 MiB | 46% | 41% |
| eager | 366 MiB | 1356 ms | 0 MiB | 53.7 / 157 ms | 40.1 ms | 0 MiB | 0 MiB | 44% | 65% |

检查项：4 种模式共 40/40 全部 PASS（0 FAIL）：
- `hot`：create source (201), holds image, S1 (201), launch L, S2 (201), L reads (`ok 49.3 38010`), S3 (201), node b launches K (`201, 19811 ms`), K first step (`ok 474.4 38010`), S3b (201)
- `stale`：同上 10/10 PASS（L reads `ok 46.6 38010`, node b launches K `201, 19729 ms`, K first step `ok 445.7 38010`）
- `nohot`：同上 10/10 PASS（L reads `ok 47.6 38010`, node b launches K `201, 1885 ms`, K first step `ok 407.9 38010`）
- `eager`：同上 10/10 PASS（L reads `ok 46.1 38010`, node b launches K `201, 1356 ms`, K first step `ok 53.7 38010`）

### 3. 正式运行 `d2`（`HOT_MIB=1024`，`HOT_DELAY_MS=2`，3 种模式）

`hotset_report.py /state/bench/week1/V4/d2` 原始输出：

| mode | S3 hot set | ready | fetched by ready | step 1 (in box / wall) | step 2 | demand | prefetch | recall | precision |
|---|---|---|---|---|---|---|---|---|---|
| hot | 366 MiB | 4937 ms | 1061 MiB | 402.2 / 475 ms | 191.6 ms | 65 MiB | 996 MiB | 46% | 42% |
| stale | 366 MiB | 5259 ms | 1062 MiB | 546.1 / 643 ms | 274.2 ms | 73 MiB | 989 MiB | 37% | 33% |
| nohot | 366 MiB | 1802 ms | 1062 MiB | 440.7 / 533 ms | 217.1 ms | 0 MiB | 1061 MiB | 46% | 41% |

检查项：3 种模式共 30/30 全部 PASS（0 FAIL）：
- `hot`：10/10 PASS（L reads `ok 55.5 38010`, node b launches K `201, 4937 ms`, K first step `ok 402.2 38010`）
- `stale`：10/10 PASS（L reads `ok 50.3 38010`, node b launches K `201, 5259 ms`, K first step `ok 546.1 38010`）
- `nohot`：10/10 PASS（L reads `ok 46.9 38010`, node b launches K `201, 1802 ms`, K first step `ok 440.7 38010`）

### 4. Manifest 来源核对

核对 `results.jsonl` 中的 `s3`、`s3b` 与 `<repository>/repository/snapshots/<id>/firecracker-manifest.json`，全部精确匹配（均未回退到按 mtime 选取）：

- `smoke/hot`: `s3=01a23add-d317-7d50-9b44-28cc909d1b33`, `s3b=01a23add-f828-75c3-b2a7-a763c32fa3bf`（均存在）
- `d20/hot`: `s3=01a23ae0-49ec-7cc2-9790-f12d982b3e0a`, `s3b=01a23ae0-aba7-7733-aa87-0a65b3160b40`（均存在）
- `d20/stale`: `s3=01a23ae0-eda8-72a0-a188-0ae57f9666e9`, `s3b=01a23ae1-4d44-7ca2-b88b-78941ad6daff`（均存在）
- `d20/nohot`: `s3=01a23ae1-9233-70d0-b7e6-5b2eea92b28c`, `s3b=01a23ae1-ab7b-74c1-a1c6-2ab601f11552`（均存在）
- `d20/eager`: `s3=01a23ae1-efd3-78c0-b3cf-d257e2220a49`, `s3b=01a23ae2-050e-7861-9d46-aa68b109bcfc`（均存在）
- `d2/hot`: `s3=01a23ae5-ca2c-7573-82b3-37881114a8d1`, `s3b=01a23ae5-f0f7-7a73-b341-555cea909c3f`（均存在）
- `d2/stale`: `s3=01a23ae6-33d9-7520-baee-3b03585a49ce`, `s3b=01a23ae6-5c3a-7970-a9af-f54d32ea44e7`（均存在）
- `d2/nohot`: `s3=01a23ae6-9ffe-7540-8a9e-8d4517354c6e`, `s3b=01a23ae6-ba0c-7d52-b574-c70a6c2f776c`（均存在）

### 5. 关键日志摘录（`d20` Node B）

- **`d20/hot-b.log`**：
  - `lazy dump level served level=3897aeaf... bytes=15643648` / `32ec9718... bytes=13386752` / `7945f81a... bytes=996352` / `33e09281... bytes=1082643456`（07:48:31.298–07:48:31.431）
  - `lazy dump level fetched level=7945f81a... bytes=996352 demand_bytes=996352 prefetch_bytes=0 elapsed_ms=430`
  - `lazy dump level fetched level=3897aeaf... bytes=15643648 demand_bytes=15643648 prefetch_bytes=0 elapsed_ms=949`
  - `lazy dump level fetched level=32ec9718... bytes=13386752 demand_bytes=13386752 prefetch_bytes=0 elapsed_ms=1178`
  - `lazy dump level fetched level=33e09281... bytes=1082643456 demand_bytes=37748736 prefetch_bytes=1044894720 elapsed_ms=19395`（07:48:50.827）
  - `container ready ... dump_ms=160 dump_cache="miss" spawn_ms=10 restore_ms=19452 envd_ms=7 init_ms=7 lazy_fetched_bytes=1112670208`（07:48:50.944）
  - `hot set recorded ... files=1 runs=4058 pages=84641 elapsed_ms=18`
- **`d20/nohot-b.log`**：
  - `lazy dump level fetched level=eeade682... bytes=15582208 demand_bytes=0 prefetch_bytes=15582208 elapsed_ms=195`
  - `lazy dump level fetched level=82552023... bytes=13448192 demand_bytes=0 prefetch_bytes=13448192 elapsed_ms=151`
  - `lazy dump level fetched level=38419aeb... bytes=1016832 demand_bytes=0 prefetch_bytes=1016832 elapsed_ms=125`
  - `lazy dump level fetched level=fe7f86ae... bytes=1082553344 demand_bytes=0 prefetch_bytes=1082553344 elapsed_ms=1361`
  - `container ready ... dump_ms=159 dump_cache="miss" spawn_ms=9 restore_ms=1520 envd_ms=7 init_ms=8 lazy_fetched_bytes=1112600576`
  - `hot set recorded ... files=1 runs=4500 pages=83316 elapsed_ms=18`
- **`d20/eager-b.log`**：
  - `container ready ... dump_ms=838 dump_cache="miss" spawn_ms=10 restore_ms=241 envd_ms=9 init_ms=7 lazy_fetched_bytes=0`
  - `hot set recorded ... files=1 runs=6056 pages=138064 elapsed_ms=23`

## 发现的问题

1. **`hotset.sh` 传入 `"secure":true` 导致首次冒烟 `snapshot S1` 返回 HTTP 400**：`/src/scripts/bench/hotset/hotset.sh` 第 148、171 行在创建/launch 沙箱时传 `"secure":true`，而当前节点本地 tools 镜像的 `envd` 不包含 `ACCESS_TOKEN_PATCH`（要求 tools 0.1.2+），触发 `/src/src/sandbox/container/mod.rs:1507` 的 `check_capture` 拒绝快照。经用户授权临时改为 `"secure":false`（未 commit/push）后全部通过。
2. **`hot` / `stale` / `nohot` 三种懒加载模式在 `container ready` 之前即已拉完 100% 快照页（约 1061 MiB）**：`d20` 和 `d2` 的日志均显示，全部 4 个层级的 `lazy dump level fetched` 都在 `container ready` 之前结束，`container ready` 的 `lazy_fetched_bytes` 约等于全量 1,112,670,208 字节（1061 MiB），导致 `restore_ms` 拉长至 19,452 ms（`d20/hot`）和 5,052 ms（`d2/stale`）。
3. **`hot` 模式在 `d20` 下 `ready` 反而比 `nohot` 慢约 10.5 倍（19,811 ms vs 1,885 ms），且 `demand` 为 65 MiB vs 0 MiB**：`d2` 下同样如此（`hot` 4,937 ms / `demand` 65 MiB vs `nohot` 1,802 ms / `demand` 0 MiB）。`nohot` 的全量预取仅耗时 1,361 ms（`d20`），而 `hot` / `stale` 耗时约 19,395 ms（`d20`）和 ~5,000 ms（`d2`）。
4. **`hot` 模式的召回与精度显著低于预期**：`smoke`、`d20`、`d2` 三次运行中，`hot` 模式的 `recall` 均为 46%–47%，`precision` 均为 41%–42%（`S3 hot set = 366 MiB`，远大于单阶段 1/8 + 2% ≈ 148 MiB；`eager` 模式下 `S3b` 记录到 138,064 页、`precision = 65%`、`recall = 44%`）。
5. **在 `d20` 与 `d2` 中，`hot` 的第 1 步耗时（474.4 ms / 402.2 ms）并未优于 `nohot`（407.9 ms / 440.7 ms），且比 `eager`（53.7 ms）慢约 7.5–8.8 倍**；同时第 2 步耗时在 `hot`/`stale`/`nohot` 中仍需 191.6–274.2 ms（`eager` 仅 40.1 ms）。

## 结论

**判定：** **不成立。** 召回（46%）和就绪时间都不达标，而且暴露的是机制问题，不只是参数问题。在修好之前，Exp-3 主图不能成立。

1. **现在的懒加载在这个负载上并不"懒"：** 所有模式都在就绪之前拉完了全部约 1,061 MiB；nohot 要 1.9 s，反而比 eager（1.4 s）慢。
   - 原因：FUSE 上的根不做根映射（0004 有意这样做，为了避免覆写时触发读取）。
   - S3 的链上有两层各 1% 的随机写，把根切成平均约 50 页的段，大量段低于 64 页，restore 只能读，于是几乎所有块都被拉了过来。
   - 以前 multinode-chain 只拉了 59 MiB，是因为它的写入是固定步长（每 100 页写一页），切出的段都 ≥ 64 页。
2. **hot 比 nohot 慢 10 倍**（20 ms 延迟下 19.8 s 对 1.9 s）：
   - 热集被拆成很多小区间，每个区间单独发一次范围读取，每次都要加上 `HOT_DELAY_MS`；
   - 而 restore 本来就需要全部数据，先拉热集只是推迟了其余部分。
   - 修法是把相邻的热区间合并成大请求并发拉取（见问题 12b）。但即使修好，只要第 1 点还在，就仍然是全拉。
3. **召回 46%、精度 42% 主要是度量方式的问题**：
   - eager 模式下的热集也只有 44% 和 65%；
   - 热集有 366 MiB，远大于实际工作集（128 MiB 的区域加 2% 随机页，约 148 MiB）。原因是缺页时内核的 fault-around 会把相邻、已在页缓存中的 16 页一起映射，pagemap 把它们也算作 present；S3b 同样被放大了。
   - 应该按拉取的粒度（块）来算，并对照 hot.py 自己记录的真实访问集。
   - stale 比 hot 低大约 10 个百分点（37% 对 46%），方向是对的。

**需要的修复：** 见问题 12a（让恢复不需要先读根）、12b、12c。修完后重跑 V4。
