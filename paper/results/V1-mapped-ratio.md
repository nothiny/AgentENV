# V1 mapped_ratio

> 状态：已测试（待下结论）　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

真实负载上 nr_mapped/(mapped+overlaid+share_read) ≥ 90%。

## 相关工作

没有找到对应的已有工作。映射覆盖率是把快照映射成 `MAP_PRIVATE` 文件页之后才出现的问题，属于我们首先指出的问题，写进 §4 的"语义闭合"一节。最接近的背景是 Catalyzer、REAP、FaaSnap 和 Medes 的映射或共享快照内存，但它们都只针对单代快照，不涉及多代覆写。

## 方法与命令

1. **环境检查与准备**
   ```bash
   ss -ltn | grep -c ':18000 '                                         # 确认 0
   ps -u i_yinzida -o args | grep -c '[r]un.sh'                        # 确认 0
   C=yzd-aenv-ct-dev
   docker exec -u 0 $C bash /state/aenv-ct-root-setup.sh
   docker exec $C grep -c -a dump_lazy_hotset /target/release/server   # 输出 1
   docker exec $C ls /src/scripts/benchmark/aenvbench/zoo.py            # 存在
   docker exec -u 0 $C mkdir -p /state/bench/week1/tools
   ```

2. **镜像预热**
   - `python:3.12`：
     ```bash
     docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv yzd-aenv-ct-dev \
       bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/warm E0 CT-share-u 1 -- --image docker.io/library/python:3.12"
     ```
   - `golang:1.22`（因 `docker.1ms.run` 限速，先在本地用 `skopeo copy --override-os linux --override-arch amd64 docker://docker.io/library/golang:1.22 oci:...` 拉取同 digest `sha256:1f298b0c9fecdf504389a0329236f948cc04a566a2bb32337207cbaaa2f8177c` 传至 `/state/bench/week1/tools/golang-1.22-oci`，在容器内启动临时只读 OCI HTTP 服务 `127.0.0.1:18500` 并通过 `/state/bench/week1/tools/regctl-local.json` 执行 `E0` 预热进 `/state/home/image-cache`，随后停止临时服务并删除临时镜像目录）：
     ```bash
     docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/bench/week1/tools/regctl-local.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv yzd-aenv-ct-dev \
       bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/warm E0 CT-share-u 1 -- --image docker.io/library/golang:1.22"
     ```

3. **A. 合成负载 E5（3 轮，1024 MiB）**
   ```bash
   docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv yzd-aenv-ct-dev \
     bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/V1/E5 E5 CT-share-u 3 -- --mib 1024"
   ```

4. **B. 真实运行时 E18 冒烟测试（1 轮，128 MiB，2 samples）**
   ```bash
   docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv yzd-aenv-ct-dev \
     bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E18-smoke E18 CT-share-u 1 -- --mib 128 --samples 2"
   ```

5. **B. 真实运行时 E18 完整版（`CT-share-u,CT-runc-u` 各 2 轮，1024 MiB，6 samples）**
   ```bash
   docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv yzd-aenv-ct-dev \
     bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E18 E18 CT-share-u,CT-runc-u 2 -- --mib 1024 --samples 6"
   ```

6. **数据分析与日志检查**
   ```bash
   docker exec -u 0 yzd-aenv-ct-dev python3 /state/bench/week1/tools/analyze_v1.py
   docker exec -u 0 yzd-aenv-ct-dev python3 /state/bench/week1/tools/gen_tables.py
   ```

## 环境

- **宿主机 / 容器**：`yzd_106`（`sigma106`） / `yzd-aenv-ct-dev`
- **AgentENV-ct HEAD**：`1dbd5cc33ea8a60b2366c39f469e514b00a038bf`
- **CRIU sha256**：`5a2e6745b6c2ad2528cfc71a6dcb3d66367f37f372aa833765b546ca95fc3098`（`/var/tmp/i_yinzida/aenv-ct/state/criu-shared/criu`）
- **内核版本**：`Linux sigma106 6.8.0-138-generic #138~22.04.1-Ubuntu SMP PREEMPT_DYNAMIC Fri Aug  7 13:43:15 UTC  x86_64 x86_64 x86_64 GNU/Linux`
- **uptime（开始前）**：`11:40:24 up 68 days,  2:54, 10 users,  load average: 12.29, 16.80, 22.47`
- **数据目录**：
  - E5：容器 `/state/bench/week1/V1/E5`（宿主机 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/V1/E5`）
  - E18 冒烟：容器 `/state/bench/week1/E18-smoke`（宿主机 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/E18-smoke`）
  - E18 完整版：容器 `/state/bench/week1/E18`（宿主机 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/E18`，含 `CT-share-u` 与 `CT-runc-u` 各 2 轮，供 V2 复用）
  - 分析脚本：容器 `/state/bench/week1/tools/{analyze_v1.py,gen_tables.py}`

## 结果

新版 bench 已在 `samples.jsonl` 中直接记录 `share_mapped_pages`、`share_overlaid_pages`、`share_read_pages`、`share_mapped_ratio`、`share_coverage` 五项指标，下表直接使用记录值汇总。

### A. 合成负载：E5（`CT-share-u`，3 轮，`--mib 1024`）

- 原始数据路径：`/state/bench/week1/V1/E5/CT-share-u/r{1,2,3}/samples.jsonl`（3 轮均 `0 failed checks`）。
- 轮次字段为 `iteration`（0–1 标记为 `warmup: true`，2–21 为 20 轮正式测量 `warmup: false`）。
- 下表各列为 3 轮的 **中位数 / 最小值**：

| iteration | mapped (med / min) | overlaid (med / min) | read (med / min) | mapped_ratio (med / min) | coverage (med / min) |
|---|---:|---:|---:|---:|---:|
| 0 (warmup) | 262208 / 262208 | 2722 / 2722 | 13 / 13 | 98.97% / 98.97% | 98.60% / 98.59% |
| 1 (warmup) | 262208 / 262208 | 5370 / 5370 | 13 / 13 | 97.99% / 97.99% | 97.54% / 97.54% |
| 2 (measured) | 262208 / 262208 | 7969 / 7969 | 13 / 13 | 97.05% / 97.05% | 96.60% / 96.60% |
| 3 (measured) | 262208 / 262208 | 10519 / 10519 | 13 / 13 | 96.14% / 96.14% | 95.69% / 95.69% |
| 4 (measured) | 262208 / 262208 | 5276 / 5276 | 13 / 13 | 98.02% / 98.02% | 97.55% / 97.54% |
| 5 (measured) | 262208 / 262208 | 7879 / 7879 | 13 / 13 | 97.08% / 97.08% | 96.60% / 96.59% |
| 6 (measured) | 262208 / 262208 | 10400 / 10400 | 13 / 13 | 96.18% / 96.18% | 95.70% / 95.69% |
| 7 (measured) | 262208 / 262208 | 12946 / 12946 | 13 / 13 | 95.29% / 95.29% | 94.79% / 94.79% |
| 8 (measured) | 262208 / 262208 | 5350 / 5350 | 13 / 13 | 98.00% / 98.00% | 97.40% / 97.40% |
| 9 (measured) | 262208 / 262208 | 7954 / 7954 | 14 / 14 | 97.05% / 97.05% | 96.46% / 96.45% |
| 10 (measured) | 262208 / 262208 | 10490 / 10490 | 14 / 14 | 96.15% / 96.15% | 95.56% / 95.55% |
| 11 (measured) | 262208 / 262208 | 13077 / 13077 | 14 / 14 | 95.24% / 95.24% | 94.66% / 94.66% |
| 12 (measured) | 262208 / 262208 | 5316 / 5316 | 14 / 14 | 98.01% / 98.01% | 97.39% / 97.38% |
| 13 (measured) | 262208 / 262208 | 7884 / 7884 | 14 / 14 | 97.08% / 97.08% | 96.47% / 96.46% |
| 14 (measured) | 262208 / 262208 | 10459 / 10459 | 14 / 14 | 96.16% / 96.16% | 95.55% / 95.54% |
| 15 (measured) | 262208 / 262208 | 12908 / 12908 | 14 / 14 | 95.30% / 95.30% | 94.68% / 94.68% |
| 16 (measured) | 262208 / 262208 | 5238 / 5238 | 14 / 14 | 98.04% / 98.04% | 97.38% / 97.38% |
| 17 (measured) | 262208 / 262208 | 7846 / 7846 | 14 / 14 | 97.09% / 97.09% | 96.44% / 96.44% |
| 18 (measured) | 262208 / 262208 | 10403 / 10403 | 14 / 14 | 96.18% / 96.18% | 95.54% / 95.54% |
| 19 (measured) | 262208 / 262208 | 12943 / 12943 | 14 / 14 | 95.29% / 95.29% | 94.67% / 94.67% |
| 20 (measured) | 262208 / 262208 | 5349 / 5349 | 14 / 14 | 98.00% / 98.00% | 97.33% / 97.33% |
| 21 (measured) | 262208 / 262208 | 7978 / 7978 | 14 / 14 | 97.04% / 97.04% | 96.36% / 96.36% |

- **ratio 随轮次变化事实**：`mapped_ratio` 并非持续单调下降，而是以 4 轮为周期呈锯齿波动：每 4 轮内随着 `overlaid` 累积（约 +2,600 页/轮），`mapped_ratio` 从约 98.0% 逐轮降至 95.24%–95.30%，在第 4、8、12、16、20 轮发生回弹（`overlaid` 降回 ~5,300 页，`mapped_ratio` 回到 ~98.0%），全部 20 个正式轮次均保持在 95.24%–98.04%（`coverage` 在 94.66%–97.55%）。

### B. 真实运行时：E18（`CT-share-u`，2 轮，`--mib 1024 --samples 6`）

- 原始数据路径：`/state/bench/week1/E18/CT-share-u/r{1,2}/samples.jsonl`（另 `CT-runc-u/r{1,2}/` 已同步采集完成，无 `share_*` 指标）。
- **`checks.jsonl` 核对**：
  - E18 冒烟（`CT-share-u` r1）：17/17 项全部 `ok: true`（0 失败）。
  - E18 完整版：`CT-share-u` r1（29/29）、r2（29/29）、`CT-runc-u` r1（29/29）、r2（29/29）全部 `ok: true`（0 失败），包括所有 `heap built`、`launches`、`launches keep the heap`、`cycle ends in the same heap everywhere` 以及 `pyjemalloc setup`、`go setup`。
- 下表仅统计 `phase in ("launch", "resume")` 的记录（排除 `phase=None` 的重复采样行，见“发现的问题”），各列为 **中位数 / 最小值**（`launch` 为 2 轮 × 4 实例 = 8 样本；`resume` 为 2 轮 × 1 实例 = 2 样本；第 6 轮为 `shrink` 不执行 pause/resume）：

| lang | phase | cycle | n | mapped (med / min) | overlaid (med / min) | read (med / min) | mapped_ratio (med / min) | coverage (med / min) |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| py | launch | - | 8 | 289736 / 289715 | 12 / 11 | 355 / 334 | 99.87% / 99.87% | 99.57% / 99.56% |
| py | resume | 1 | 2 | 290852 / 290831 | 112057 / 112040 | 355 / 334 | 72.12% / 72.12% | 71.90% / 71.90% |
| py | resume | 2 | 2 | 291669 / 291648 | 133510 / 133492 | 500 / 479 | 68.52% / 68.52% | 68.31% / 68.31% |
| py | resume | 3 | 2 | 291920 / 291894 | 147920 / 147901 | 670 / 644 | 66.27% / 66.27% | 66.07% / 66.06% |
| py | resume | 4 | 2 | 292457 / 292454 | 113897 / 113883 | 544 / 541 | 71.87% / 71.87% | 71.63% / 71.63% |
| py | resume | 5 | 2 | 292858 / 292827 | 135561 / 135550 | 548 / 517 | 68.27% / 68.27% | 68.05% / 68.04% |
| pyjemalloc | launch | - | 8 | 133922 / 133841 | 10 / 10 | 167530 / 167448 | 44.42% / 44.40% | 44.21% / 44.18% |
| pyjemalloc | resume | 1 | 2 | 135504 / 135423 | 104160 / 104109 | 167494 / 167401 | 33.28% / 33.26% | 33.16% / 33.14% |
| pyjemalloc | resume | 2 | 2 | 136118 / 135791 | 117859 / 117788 | 167564 / 167453 | 32.29% / 32.23% | 32.17% / 32.11% |
| pyjemalloc | resume | 3 | 2 | 136546 / 136494 | 124935 / 124856 | 167780 / 167688 | 31.81% / 31.80% | 31.69% / 31.67% |
| pyjemalloc | resume | 4 | 2 | 137144 / 137090 | 106013 / 105939 | 167564 / 167469 | 33.39% / 33.38% | 33.26% / 33.24% |
| pyjemalloc | resume | 5 | 2 | 137434 / 137307 | 120228 / 119980 | 167708 / 167624 | 32.31% / 32.30% | 32.18% / 32.17% |
| go | launch | - | 8 | 263255 / 263178 | 8 / 8 | 892 / 832 | 99.66% / 99.64% | 99.19% / 99.18% |
| go | resume | 1 | 2 | 259764 / 259697 | 1247 / 1234 | 4392 / 4324 | 97.88% / 97.85% | 97.37% / 97.35% |
| go | resume | 2 | 2 | 243107 / 242982 | 3910 / 3861 | 21082 / 20952 | 90.68% / 90.65% | 90.21% / 90.18% |
| go | resume | 3 | 2 | 232232 / 232173 | 9440 / 9418 | 31960 / 31903 | 84.87% / 84.86% | 84.43% / 84.42% |
| go | resume | 4 | 2 | 214948 / 214940 | 1410 / 1407 | 49250 / 49247 | 80.93% / 80.93% | 80.48% / 80.48% |
| go | resume | 5 | 2 | 210117 / 210029 | 6766 / 6755 | 54078 / 53987 | 77.54% / 77.51% | 77.13% / 77.10% |

### C. 低 `mapped_ratio` 补充事实（`E18/CT-share-u/r1/criu-logs/`）

三个运行时均存在 `< 90%` 的阶段，检查 `r1/criu-logs/restore-*.log` 中的进程树与 `share-pages` / `nr_*` 行：

1. **进程树（均无 Bug 4 信号）**：
   - `py`：`1 -> 10 -> 301 -> 19`（主进程 PID 19，单线程，**无子进程**）；PID 1（14 页）与 PID 10（855–1,228 页）有子进程，`nr_mapped = 0`。
   - `pyjemalloc`：`1 -> 10 -> 301 -> 84`（主进程 PID 84，单线程，**无子进程**）；PID 1（14 页）与 PID 10（1,414–1,448 页）`nr_mapped = 0`。
   - `go`：`1 -> 10 -> 301 -> 1406`（主进程 PID 1406，17 线程，**无子进程**）；PID 1（14 页）与 PID 10（1,229–1,456 页）`nr_mapped = 0`。
   - 所有行中 `coverage` 与 `mapped_ratio` 差值均 ≤ 0.5%。

2. **CRIU restore 日志关键行摘录（`r1`）**：
   - `restore-py-resume-1.log`：
     - `22995: 19: nr_restored_pages: 112436` / `nr_mapped: 290831` / `nr_overlaid: 112040` / `nr_share_read: 376`
     - `25536: pie: 19: share-pages: guarding 360 ranges against MADV_DONTNEED (7015 private pages covered by merging)`
   - `restore-pyjemalloc-launch-0.log`：
     - `42485: 84: nr_restored_pages: 167478` / `nr_mapped: 134003` / `nr_overlaid: 10` / `nr_share_read: 167448`
     - `43288: pie: 84: share-pages: guarding 24 ranges against MADV_DONTNEED (0 private pages covered by merging)`
     - 日志总计 43,579 行（2.1 MB），含大量 1–20 页不等的细碎 `premap` 记录。
   - `restore-pyjemalloc-resume-1.log`：
     - `88272: 84: nr_restored_pages: 271633` / `nr_mapped: 135585` / `nr_overlaid: 104212` / `nr_share_read: 167401`
     - `89114: pie: 84: share-pages: guarding 28 ranges against MADV_DONTNEED (0 private pages covered by merging)`
   - `restore-go-launch-0.log`：
     - `2060: 1406: nr_restored_pages: 844` / `nr_mapped: 263332` / `nr_overlaid: 8` / `nr_share_read: 832`
     - `2737: pie: 1406: share-pages: guarding 19 ranges against MADV_DONTNEED (0 private pages covered by merging)`
   - `restore-go-resume-5.log`：
     - `29917: 1406: nr_restored_pages: 60768` / `nr_mapped: 210205` / `nr_overlaid: 6777` / `nr_share_read: 53987`
     - `37732: pie: 1406: share-pages: guarding 360 ranges against MADV_DONTNEED (32846535977 private pages covered by merging)`

## 发现的问题

1. **`pyjemalloc` 在初始 `launch` 即出现高 `nr_share_read`**：初始快照 launch 时 `nr_share_read = 167,448`（约 654 MiB），`nr_mapped = 134,003`，`mapped_ratio` 仅 44.42%；`restore-pyjemalloc-launch-0.log` 中出现大量细粒度 `premap` 片段（文件达 2.1 MB）。后续 `resume` 叠加 `nr_overlaid`（104k–125k 页）后降至 31.81%–33.39%。
2. **`py`（glibc）在 `resume` 阶段 `nr_overlaid` 偏高**：虽然每轮仅释放重分配 5% 堆并改写 2%，但第 1 轮 resume 的 `nr_overlaid` 即达 112,040–112,074 页（约 438 MiB），第 3 轮达 147,901–147,939 页，`mapped_ratio` 为 66.27%–72.12%（同样在第 4 轮回落一次）。
3. **`go` 在多轮 `resume` 中 `nr_share_read` 持续上升**：从 launch 的 832–952 页逐轮升至第 5 轮的 53,987–54,169 页，同时 `nr_mapped` 从 263k 降至 210k，`mapped_ratio` 从 99.66%（launch）降至 77.54%（cycle 5）。
4. **`go` restore 日志中的 `MADV_DONTNEED` 守卫合并页数异常大**：`restore-go-resume-1.log`（行 12310）和 `restore-go-resume-5.log`（行 37732）打印 `guarding 360 ranges against MADV_DONTNEED (32846535977 private pages covered by merging)`（约 328 亿页）。
5. **E18 `samples.jsonl` 重复记录 `share_*` 指标**：`zoo.py` 在 `phase="launch"`/`"resume"` 写入一次 `share_*` 指标后，在内存状态采样点（`phase` 字段缺失，带 `state="launched"|"step"|"shrink"`）又写入一次相同数值，其中 `cycle=6`（`shrink`，无 pause/resume）复用了 `resume` 第 5 轮的日志数值。分析时需按 `phase in ("launch", "resume")` 过滤，否则会重复计数。
6. **容器镜像拉取限速**：`yzd_106` 通过 `docker.1ms.run` 拉取 `python:3.12` 时速率约 1–5 MB/min，前两次 `E0` `warm_create_ms` 均触达 3600s 超时（`attempt=0, 1` 失败，`attempt=2` 复用已转换层 110.9s 成功）；`golang:1.22` 改由本地拉取同 digest 后通过临时本地 OCI registry 完成预热。

## 结论

**判定：** 合成负载通过；真实运行时**未通过** 90% 线。三种运行时偏低的原因各不相同，都不是 Bug 4：三个主进程都没有子进程，coverage 与 mapped_ratio 的差距都在 0.5% 以内。

1. **合成负载（E5）：** 20 轮的 mapped_ratio 在 95.2%–98.0% 之间，coverage 在 94.7%–97.6%。数值以 4 轮为周期呈锯齿：overlaid 每轮累积约 2,600 页，到第 4 轮链被合并后回落。这正是 0004（根映射）加 0005（合并）的设计行为。
2. **pyjemalloc：launch 时就只有 44%。原因是 jemalloc 的尺寸类在镜像里留下空洞。**
   - 64 KiB 的 bytearray 落进 80 KiB 尺寸类，即 20 页的 extent；只有 17 页被写过，另外 3 页从未触碰，dump 里不存在。
   - 于是镜像中每段连续页只有 17 页，低于 64 页的映射门槛，只能读入。restore 日志里有 19,473 次恰好 17 页的读取，证实了这一点。
   - 这是一个机制缺口，凡是有尺寸类取整的分配器都会碰到（jemalloc、Rust、Redis、clangd）。
   - **修复：** dump 时把同一个 VMA 内的小空洞（≤ 8 页）当作零页写进镜像，使相邻的段连成一段；见问题 4。
3. **go：从 launch 时的 99.7% 一路降到第 5 轮的 77.5%。原因是 Go 对 EINVAL 有回退。**
   - 守卫让 `MADV_DONTNEED` 返回 EINVAL 后，Go 运行时（`runtime/mem_linux.go` 的 `sysUnusedOS`）会永久切换到用 `mmap(MAP_ANON|MAP_FIXED)` 覆盖被释放的 span。
   - 堆因此被切成大量匿名小 VMA：restore 日志里的 VMA 行数从 launch 时的 80 增长到第 5 轮的 4,214。新的匿名区域里从未触碰的页又形成空洞，所以读取越来越多。
   - **修复：** 空洞填充；dump 时再合并相邻且属性相同的匿名化 VMA。见问题 6。
4. **py（glibc）：resume 时只有 66%–72%。这不是映射失败，而是真实写过的页（overlaid）多。** read 只有 355–670 页，可以映射的部分都映射了。overlaid 约 438 MiB，来自工作负载本身：
   - 每一步随机改写 2% 的小 dict。一页大约放 17 个 dict，所以按页算放大了约 17 倍；
   - 计算摘要时遍历 `small[::31]` 会改动引用计数，又写脏了大约一半的小对象页。

   CPython 的"读也会写"（引用计数）是真实现象，会侵蚀共享，论文里要讨论；但这里的量被工作负载的摘要方式放大了，需要修正负载后重测。
5. **口径：** mapped_ratio 把两类页混在一起：必要的 overlaid（真实脏页），和可以避免的 read（碎片化）。论文里应该把"碎片化损失 = read / (mapped + read)"单独报告：
   - py：约 0.2%；
   - go：从约 0.3% 升到约 20%；
   - pyjemalloc：约 55%。

**后续：** 修复问题 4、6 和工作负载后重跑 V1，见 atc-todo 的 V1b。
