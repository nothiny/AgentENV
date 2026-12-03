# Exp-0 Trace 刻画

> 状态：**来源已定，工具已就绪，先验已测；自采 trace 待采**　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

刻画四样东西：think time 分布、空闲比例、每步脏页、组内公共前缀。它们决定 Exp-1 怎么回放：停放策略 τ、每个节点能轮转多少沙箱、组内 fork 能省多少。

## 1. trace 来源调研（12/03）

| 来源 | 有 think time 吗 | 有组结构吗 | 规模和许可证 | 结论 |
|---|---|---|---|---|
| A 真实 RL 训练的沙箱日志 | 没找到公开的。只有汇总数字，例如 LMSYS 的 Miles 博客说 LLM 调用约占 SWE 轨迹时间的 77%（没有核实原文） | — | — | 只能引用 |
| A′ [YWZBrandon/r2e-gym-train-trajectories](https://huggingface.co/datasets/YWZBrandon/r2e-gym-train-trajectories) | **有**，每步的 `llm_exec_time` 和 `env_exec_time` | 没有 | 3 个文件共 16 GB，**没有许可证** | 用作先验和交叉验证（见 [V6](V6-idle.md)） |
| B 自采：rLLM + R2E-Gym | 有，是真实时间戳 | 有 | 自己定 | **主 trace** |
| C nebius SWE-agent-trajectories（CC-BY-4.0，8 万条）、nvidia Open-SWE-Traces（CC-BY-4.0，约 49 万条）、SWE-smith-trajectories（MIT）、SWE-Gym OpenHands-Sampled（6k 条，同一实例有多次 run） | 都没有（schema 已用 HF datasets-server 核对） | 部分有 | — | 只用来扩充动作，think time 从 B 的分布里采样 |

**B 的设计依据：DeepSWE 配方。** 来源是 rLLM v0.2.0 的 `examples/swe/train_deepswe_32b.sh`，已读过原文：

- Qwen3-32B，R2E-Gym-Subset（4578 个任务）；
- `rollout.n=8`（G=8），`train_batch_size=8`（B=8）；
- `max_steps=50`，`trajectory_timeout=5400`，temperature 1.0；
- 8 节点 × 8 卡，vLLM TP=8，所以是 8 个副本、每个副本约 8 个并发 rollout。

我们的采集：1 个 TP=8 副本，B=1、G=8，每个副本的负载和原配方相同。如何拼成训练步，以及背后的假设，见 [trace-format.md](../trace-format.md) 第 5 节。

## 2. 格式与工具

- 格式：[trace-format.md](../trace-format.md)。它只在现有 tasks JSONL 上加字段，E11–E13 不用改。
- 工具：`traces` 分支的 `scripts/trace/` 下有三个脚本：
  - `collect_r2e.py`：采集；
  - `r2e2trace.py`：转换成 trace 格式；
  - `exp0.py`：刻画。
- 回放语义：每步的 `cmd` 是 R2E `Action.to_bashcmd()` 的原样输出。setup 会装好 R2E 的 4 个工具，并复现 R2E 的 `setup_env`，所以回放和采集时逐字节一致。
- **验证情况：**
  - collect、convert、exp0 用 `--dry-run`（假 LLM、假沙箱）跑通了同步和异步两种模式；
  - convert 和 exp0 在公开样本上也跑通了；
  - 真实的 rLLM/R2E 钩子还**没有实际跑过**。在 yzd_106 GPU 2、3 上的 smoke 测试，因为要拉 R2E 任务镜像（每个 0.6–1 GB），按用户要求取消；改在采集服务器上用 pilot（1 个任务 × 8 个 rollout）验证；
  - 动作能否回放（fingerprint oracle）是 TODO 第 3 节的第 3 项，等 trace 采回来再做。

## 3. 先验结果（公开样本，39 条）

![think/exec CDF](exp0/public-peek/cdf_think_exec.png)

| 模型（去掉 `llm_error`） | episode 数 | 步数 p50 | 生命周期 p50 | think p50 / p90 | exec p50 / p90 | 每个输出 token 的 ms |
|---|---|---|---|---|---|---|
| DeepSWE-32B | 11 | 30 | 706 s | 9.9 / 52 s | 0.24 / 1.0 s | 22 |
| GLM-4.7 | 9 | 47 | 472 s | 3.7 / 25 s | 0.34 / 0.71 s | 58 |
| Qwen3-Coder-480B | 5 | 30 | 514 s | 13.8 / 32 s | 0.37 / 0.62 s | 89 |

**各工具的执行时间**（DeepSWE，全部 20 条）：
- 编辑和查看（`file_editor` 的 view、str_replace、create）以及 search：p50 约 0.2 s，p90 小于 1 s；
- `execute_bash`：p50 0.43 s，p90 2.1 s，p99 3.1 s。主要是跑测试的步骤。

**恢复吞吐约束**：节点恢复能力取 V3 的约 14.5 次/s。

| 模型 | 每个沙箱每秒要恢复几次（τ=0 / 10 s） | 只看恢复吞吐时单节点能轮转的沙箱数（τ=0 / 10 s） |
|---|---|---|
| DeepSWE-32B | 0.046 / 0.023 | 约 320 / 640 |
| GLM-4.7 | 0.10 / 0.023 | 约 150 / 620 |
| Qwen3-Coder-480B | 0.060 / 0.040 | 约 240 / 370 |

这里的 N_max 只考虑恢复吞吐，没有算 dump 的开销、恢复带来的额外延迟和内存预算，是上限。结论：在 N ≤ 128 的范围里，恢复吞吐不是瓶颈；真正的约束是 Exp-1 里的 p99 附加延迟和内存。

**还测不了的**（需要自采 trace）：
- 组内时长差异：同步模式下等最慢 rollout 的长尾；
- 组内公共动作前缀：公开样本没有组；
- 到达模式和并发剖面；
- 每步脏页：需要回放时测。

## 结论

- 来源定为 B，用 A′ 做先验，C 只补动作。
- 先验数据支持停放主线：空闲比例在 0.95 以上，think 和 exec 差一到两个数量级。
- 剩下的项目，包括组结构相关指标和正式数字，等自采 trace。
