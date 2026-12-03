你在 yzd_106 上为一篇 ATC 论文跑验证实验 **V1 mapped_ratio**。你的任务是跑测试、记录事实、发现问题；**不要下结论**。

## 环境与规矩（必须遵守）

- yzd_106 是共享宿主机，别人的任务（vLLM、编译）也在上面跑。
  - 没有 sudo。不要用 `--privileged`，不要碰宿主机 `/dev`，不要动 `yzd-aenv-ct-dev-privileged` 容器。
- dev 容器是 `yzd-aenv-ct-dev`，路径对应关系：
  - 宿主机 `/home/i_yinzida/AgentENV-ct` = 容器 `/src`；
  - 宿主机 `/var/tmp/i_yinzida/aenv-ct/state` = 容器 `/state`。
- 需要 root 的测试用 `docker exec -u 0`。cargo 只能用 `docker exec -u developer` 跑，绝不能用 root。
- **同一时间只能有一个 server（端口 18000）。** 开始前确认以下两条命令都输出 0：
  - `ss -ltn | grep -c ':18000 '`
  - `ps -u i_yinzida -o args | grep -c '[r]un.sh'`
- 禁止 `pkill`、`killall`、`docker * prune`，只能 kill 你自己记录下来的 PID。
- 只删除你自己创建的目录，不要写 `rm -rf "$X"/*` 这种命令。
- 运行 bench 时已带 `ulimit -c 0`，不要去掉，否则 CRIU 崩溃时 core 会落进 `/src`。
- 不改 `/src` 下的代码，不 commit，不 push。发现代码或脚本的问题，写进结果文档的"发现的问题"，不要自己修。你自己写的临时分析脚本放在 `/state/bench/week1/tools/` 里。
- 长时间的命令用 `nohup … > LOG 2>&1 &` 放到后台，记下 PID，再轮询 LOG。

## 结果文档

结果写进 `atc` 分支的工作树，只建一次；已经存在就直接用，不要重置，因为别的 prompt 可能已经写了内容：

```bash
cd /home/i_yinzida/AgentENV-ct && git fetch -q private atc
[ -d /home/i_yinzida/atc-paper ] || git worktree add --detach /home/i_yinzida/atc-paper private/atc
```

本项写入 `/home/i_yinzida/atc-paper/paper/results/V1-mapped-ratio.md`，保持模板里的各节：

- **方法与命令**：实际执行的每条命令；
- **环境**：
  - `git -C /home/i_yinzida/AgentENV-ct rev-parse HEAD`；
  - CRIU 的 sha256（`sha256sum /var/tmp/i_yinzida/aenv-ct/state/criu-shared/criu`）；
  - 内核版本、`uptime`；
  - 数据目录；
- **结果**：表格加原始数据路径；
- **发现的问题**：新增这一节；
- **结论**：留空。

另外，在 `paper/atc-todo.md` 里把 V1 的状态改成 `[~]`。不要改成 `[x]`，由 Claude 来改。

## 准备（每次开始前）

```bash
C=yzd-aenv-ct-dev
docker exec -u 0 $C bash /state/aenv-ct-root-setup.sh
docker exec $C grep -c -a dump_lazy_hotset /target/release/server   # 必须 ≥ 1，否则 release server 太旧，停下来报告
docker exec $C ls /src/scripts/benchmark/aenvbench/zoo.py           # E18 必须存在
mkdir -p /var/tmp/i_yinzida/aenv-ct/state/bench/week1/tools
```

**镜像预热（只做一次；`/state/bench/week1/warm` 下已有对应镜像的 `exit-status` 为 0 就跳过）：**

```bash
for img in docker.io/library/python:3.12 docker.io/library/golang:1.22; do
  docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
    bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/warm E0 CT-share-u 1 -- --image $img"
done
```

## 要测什么

**mapped_ratio = nr_mapped / (nr_mapped + nr_overlaid + nr_share_read)**，即恢复时直接从快照文件映射的页，占所有需要的页的比例。

CRIU 在每次 restore 的日志里打印这三个数。bench 已经把它们收集进 `samples.jsonl`，指标名为：

- `share_mapped_pages`
- `share_overlaid_pages`
- `share_read_pages`

判定标准（供 Claude 用）：真实负载上 ≥ 90%。

**另外算覆盖率（coverage）：** `nr_mapped / (nr_mapped + nr_restored_pages)`，即所有私有内存里被映射的比例。

- `nr_restored_pages` 也在 restore 日志里：每个进程一行，要求和。
- CRIU 对有子进程的进程整体不做映射（Bug 4），这部分只会计入 restored。所以 mapped_ratio 高、coverage 低，就是 Bug 4 的信号。
- 数据里如果已经有 `share_coverage` 和 `share_mapped_ratio` 指标（新版 bench 会记录），直接用；没有的话，从 round 目录下的 `criu-logs/restore-*.log` 里自己算。

### A. 合成负载：E5（20 轮 pause/resume，每轮写 1%）

```bash
docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
  bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/V1/E5 E5 CT-share-u 3 -- --mib 1024'
```

**输出**（容器内路径）在 `/state/bench/week1/V1/E5/CT-share-u/r{1,2,3}/` 下，包括：

- `samples.jsonl`、`checks.jsonl`；
- `criu-logs/restore-*.log`；
- `server.log`。

**要整理的表：** 每一轮 pause/resume（`samples.jsonl` 里这三个指标带有轮次字段，具体用哪个字段先自己查清楚）的 mapped、overlaid、read 页数和 mapped_ratio，列出 3 轮的中位数和最小值。另外，ratio 随轮次是否下降，要单独写一句事实。

### B. 真实运行时：E18（V2 也用这份数据）

E18 对三种运行时各做一遍：

- `py`：Python，glibc malloc；
- `pyjemalloc`：Python 加 `LD_PRELOAD` jemalloc；
- `go`：Go，每轮调 `FreeOSMemory`。

每种的流程：

1. 守护进程建好 1 GiB 的堆，然后打快照；
2. 从快照 launch 4 个实例；
3. 跑 6 轮。每一轮：每个实例释放并重新分配 5% 的堆、改写 2%；然后第 1 个实例做一次 pause/resume。
4. 最后一轮把堆砍掉一半（shrink）。

每轮结束时检查 4 个实例的堆摘要是否一致。

**先做冒烟测试**（必须 0 个失败检查，才能跑完整版）：

```bash
docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
  bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E18-smoke E18 CT-share-u 1 -- --mib 128 --samples 2'
```

**再跑完整版**，两种配置各 2 轮，大约 1.5–2 小时：

```bash
docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
  bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E18 E18 CT-share-u,CT-runc-u 2 -- --mib 1024 --samples 6'
```

**`samples.jsonl` 里的字段：**

- `lang`：运行时；
- `phase`：`launch`（4 个实例从快照 launch）或 `resume`（第 1 个实例每轮 resume）；
- `cycle`：轮次。

**要整理的表：** 只看 CT-share-u。按 `lang` × `phase`（resume 时再按 `cycle`）列出 mapped、overlaid、read 的页数和 mapped_ratio。CT-runc-u 没有这些数字，属于正常情况。

**`checks.jsonl` 要逐条核对：**

- `heap built`
- `launches keep the heap`
- `cycle ends in the same heap everywhere`

失败的话写明是哪个 `lang` 和哪一轮。`pyjemalloc` 的 setup 需要沙箱里 `apt-get` 能联网；如果 setup 失败，记录 stderr 就行，不用自己想办法修。

**如果某个 `lang` 的 mapped_ratio 明显偏低（比如低于 90%）**，补充收集以下事实：

- 该 round 目录下 `criu-logs/` 里对应的 restore 日志中，和 share-pages 相关的行（`grep -n "share-pages\|nr_" …`）；
- 这个运行时的守护进程有没有子进程：可以单独起一个同样的沙箱，看 `ps -ef --forest`。CRIU 目前对有子进程的进程整体不共享，即 Bug 4。

## 交付

1. 填好 `V1-mapped-ratio.md`，"结论"一节留空。
2. 在 `atc-todo.md` 里把 V1 标成 `[~]`。
3. 最后在对话里给一个摘要，包括：两张表、失败的检查、发现的问题、数据目录。
