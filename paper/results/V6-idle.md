# V6 真实 trace 中的空闲比例

> 状态：**先验已测（公开样本 39 条），自采 trace 待采**　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

空闲比例 ≥ 约 50% 时，停放主线成立。

- 空闲比例 = Σthink / 沙箱生命周期。步与步之间的框架开销算作"忙"，所以这是空闲比例的**下界**。
- 定义和实现见 [Exp0-trace.md](Exp0-trace.md) 与 `scripts/trace/exp0.py`（`traces` 分支）。

## 方法与命令

1. **数据**：唯一带每步计时的公开 rollout 数据是 [YWZBrandon/r2e-gym-train-trajectories](https://huggingface.co/datasets/YWZBrandon/r2e-gym-train-trajectories)。
   - 采集方式：R2E-Gym 的 agent 加本地 vLLM；每步有 `llm_exec_time` 和 `env_exec_time`。
   - 数据集没有声明许可证，上传者是第三方。
   - 只用 HTTP range 读了 3 个文件各自开头的 40 MB，**没有下载全量**（全量 3.3 + 4.4 + 8.6 GB）。
2. 转换和刻画（yzd_106，数据放在 `/home/i_yinzida/trace-data/`）：

   ```bash
   T=/home/i_yinzida/AgentENV-ct-traces/scripts/trace
   python3 $T/r2e2trace.py r2e-public-peek/deepswe-t100-w16.head --out wtrace/public-deepswe-t100-w16 --r2e-src R2E-Gym
   # glm-t100 和 qmax-t100 同理
   python3 $T/exp0.py wtrace/public-*.tasks.jsonl --label ... --outdir exp0-public-peek/all
   python3 $T/exp0.py ... --drop-end llm_error --outdir exp0-public-peek/ok
   ```

## 环境

- yzd_106，离线分析，没有启动 server。
- 代码在 `traces` 分支；R2E-Gym 的 commit 是 0d94c4e（只用来取工具脚本）。
- 输出：[exp0/public-peek/](exp0/public-peek/)，包括 `summary.json` 和三张图。

## 结果

表中的数字是"全部 episode / 去掉 `llm_error` 之后"。`llm_error` 指 LLM 调用超时或出错，这种 episode 的 think time 被拉长了。

| 模型 | episode 数 | 每步 think p50 | 每步 exec p50 | **空闲比例（按时间加权）** | 单个 episode 空闲比例 p10 |
|---|---|---|---|---|---|
| DeepSWE-Preview 32B | 20 / 11 | 12.9 / 9.9 s | 0.24 s | **0.985 / 0.978** | 0.955 / 0.917 |
| GLM-4.7 | 9 / 9 | 3.7 s | 0.34 s | **0.952** | 0.928 |
| Qwen3-Coder-480B | 10 / 5 | 13.1 / 13.8 s | 0.37 s | **0.955 / 0.954** | 0.914 / 0.927 |

可停放时间占比：空闲超过 τ 秒后再 pause，被 pause 的时间占生命周期的比例。

| 模型（去掉 `llm_error`） | τ=0 | τ=2 s | τ=10 s |
|---|---|---|---|
| DeepSWE-32B | 0.978 | 0.887 | 0.622 |
| GLM-4.7 | 0.952 | 0.750 | 0.422 |
| Qwen3-Coder-480B | 0.954 | 0.835 | 0.453 |

## 结论

- **先验结论：停放主线成立，而且余量很大。** 39 条样本里，每一条的空闲比例都在 0.91 以上。
- 沙箱每步实际执行约 0.2–0.4 s，等 LLM 约 4–14 s（中位数），差一到两个数量级。
- τ 的影响主要在 τ ≥ 10 s 的区间：think time 的中位数就在 10 s 附近。
- **局限**（所以这还不是论文数据）：
  - 只有 39 条，而且是每个文件的开头部分，不是随机抽样；
  - 没有组结构，没有到达时间，也不含沙箱创建时间（`timing="dur"`）；
  - LLM 负载未知（文件名里的 w16 推测是 16 个并发 worker，没有核实）；
  - 数据集没有许可证。
- 正式结论等自采 trace（rLLM + R2E-Gym，DeepSWE 配方，见 `scripts/trace/README.md`）出来后，用同一个脚本重算。
