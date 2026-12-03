你在 yzd_106 上为一篇 ATC 论文做 **E15 trace 回放器的冒烟测试**：用合成 trace 确认回放、停放和统计都正确。你的任务是跑测试、记录事实、发现问题；**不要下结论**。

## 环境与规矩（必须遵守）

- yzd_106 是共享宿主机，别人的任务也在上面跑。
  - 没有 sudo。不要用 `--privileged`，不要碰宿主机 `/dev`，不要动 `yzd-aenv-ct-dev-privileged` 容器。
- dev 容器是 `yzd-aenv-ct-dev`，路径对应关系：
  - 宿主机 `/home/i_yinzida/AgentENV-ct` = 容器 `/src`；
  - 宿主机 `/var/tmp/i_yinzida/aenv-ct/state` = 容器 `/state`。
- 需要 root 的测试用 `docker exec -u 0`。
- **同一时间只能有一个 server（端口 18000）。** 每一步开始前确认以下两条命令都输出 0：
  - `ss -ltn | grep -c ':18000 '`
  - `ps -u i_yinzida -o args | grep -c '[r]un.sh\|[h]otset.sh\|[r]un-full.sh'`
- 禁止 `pkill`、`killall`、`docker * prune`，只能 kill 你自己记录下来的 PID。只删除你自己创建的目录。
- 不改 `/src` 下的代码，不 commit，不 push。发现的问题写进"发现的问题"，不要自己修。
- 长时间的命令用 `nohup … > LOG 2>&1 &` 放到后台，记下 PID，再轮询。

## 前提

```bash
C=yzd-aenv-ct-dev
docker exec -u 0 $C bash /state/aenv-ct-root-setup.sh
docker exec $C ls /src/scripts/benchmark/aenvbench/replay.py /src/scripts/bench/replay/synth_trace.py   # 必须存在
cd /home/i_yinzida/AgentENV-ct/scripts/benchmark && python3 -B -m aenvbench.test_replay               # 离线单测，必须 ALL OK
```

## 结果文档

```bash
cd /home/i_yinzida/AgentENV-ct
[ -d /home/i_yinzida/atc-paper-r2 ] || git worktree add --detach /home/i_yinzida/atc-paper-r2 atc
```

在 `/home/i_yinzida/atc-paper-r2/paper/results/Exp1-density.md` 末尾新增一节"E15 冒烟（合成 trace）"，写方法、命令、环境（git sha、CRIU sha256）、结果和发现的问题。**"结论"留空。**

## 1. 生成合成 trace

4 个组 × G=4，think time 中位数 2 s：

```bash
B="docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C bash -c"
docker exec -u 0 $C python3 /src/scripts/bench/replay/synth_trace.py /state/bench/week1/E15/syn --groups 4 --G 4 --think-median-s 2
```

## 2. 冒烟运行（每组约 5–10 分钟）

`--groups-per-step 2`：每个逻辑步 2 个组，即 8 个 episode。

```bash
T="--tasks /state/bench/week1/E15/syn.tasks.jsonl --groups-per-step 2 --oracle-every 4"
$B "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E15/keep  E15 CT-share-u 1 -- $T --park-tau -1"
$B "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E15/park2 E15 CT-share-u 1 -- $T --park-tau 2"
$B "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E15/park0 E15 CT-share-u 1 -- $T --park-tau 0"
$B "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E15/park2-K4 E15 CT-share-u 1 -- $T --park-tau 2 --trainers 4"
$B "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E15/runc-park2 E15 CT-runc-u 1 -- $T --park-tau 2"
```

## 3. 整理

每次运行一行。数据在 `<OUT>/<profile>/r1/samples.jsonl`；所有样本都带 `park_tau`、`K`、`think_scale`、`mode` 字段。

| 列 | 来源 |
|---|---|
| episodes、steps | 样本 `episodes_per_h` 和 `steps_per_s` 里的 `episodes`、`steps` 字段 |
| `step_extra_ms` 的 p50、p99 | 每步动作等环境的时间 |
| `pause_ms`、`resume_ms` 的 p50、p90 和次数 | |
| `ready_ms` 的 p50 | |
| `train_step_inflation` 的中位数 | 以及各个 `train_step_s` |
| `peak_node_mem_mib` | 以及 `node_mem_mib` 时间序列的最大值和最小值 |
| `replay_wall_s` | |

**检查：** `checks.jsonl` 里的 `replay launched`、`episode ends as its oracle`、`parked sandbox resumes`，各写通过数和失败数；失败的贴出详情。

**合理性核对**（只记录事实，不评价）：

- **keep 这一行：** `step_extra_ms` 应全部为 0，`pause_ms` 不应出现。
- **park0 和 park2 两行：**
  - pause 次数等于"think 时间大于 τ 的步数"。用 trace 里的 `think_ms` 自己数出这个步数，和样本里的 pause 次数对照；
  - 打开 `server.log`，看同一个沙箱是否出现"pause 之后还没 resume 就执行了动作"的情况。

**画图（宿主机上运行）：**

```bash
cd /home/i_yinzida/AgentENV-ct/scripts/benchmark/plots && python3 fig_density.py keep=/state/bench/week1/E15/keep park2=/state/bench/week1/E15/park2 park2K4=/state/bench/week1/E15/park2-K4 -o /var/tmp/i_yinzida/aenv-ct/state/bench/week1/E15/fig
```

## 4. （可选）公开 R2E 先验，小段预跑

只在 R2E 镜像能在一小时内拉下来时做，否则跳过并写明原因：yzd_106 拉镜像限速严重。

```bash
ls /home/i_yinzida/trace-data/wtrace/*.tasks.jsonl
$B "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E15/r2e-pilot E15 CT-share-u 1 -- --tasks <容器里可见的 public-deepswe 路径> --task-limit 1 --max-steps 10 --replay-mode sync --groups-per-step 1 --park-tau 2"
```

trace 文件要先复制到 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/E15/` 下，容器里才看得到。

**记录：**

- `exit_match`：回放时动作的退出码与 trace 记录一致的比例；
- `out_match`：输出哈希一致的比例。注意 R2E 的 observation 可能和原始 stdout 格式不同，导致哈希系统性不一致，如实记录；
- `exec_slowdown` 的中位数；
- 准备 S0 的耗时（`prepare_ms`）。

## 交付

1. 填好"E15 冒烟"一节，"结论"留空。
2. 在对话里给出表格、检查结果、发现的问题和数据目录。
