# W-Trace 格式（带 think time 与组结构的 RL rollout trace）

> 对应 atc-plan.md 第 2 节 D5、第 3.2 节 W-Trace。工具在 `scripts/trace/`（`traces` 分支）。
> 设计目标：**在现有 tasks JSONL（`scripts/benchmark/aenvbench/rl.py` 文件头）上只做加法**——
> 现有 E11–E13 读到新文件照常工作（它们只看 `task_id/image/workdir/env/setup/eval/trajectories`
> 和每步的 `kind/cmd/timeout/op...`，多出的键被忽略）。

## 1. 一份 trace 由三个文件组成

| 文件 | 内容 | 必需 |
|---|---|---|
| `NAME.tasks.jsonl` | 每行一个任务（实例），`trajectories` 与新增的 `episodes` 一一对应 | 是 |
| `NAME.meta.json` | 采集配置：来源、模型、推理部署、到达模式、B/G/并发、上限、t0 | 是 |
| `NAME.samples.csv` | 时间序列（可选）：vLLM 负载、每个容器的内存 | 否 |

## 2. `NAME.tasks.jsonl`

```jsonc
{
  // ---- 现有字段（不变） ----
  "task_id": "r2e:pandas:c400bd31",
  "image": "namanjain12/pandas_final:c400bd31...",
  "workdir": "/testbed",
  "env": "export PATH=/root/.venv/bin:/root/.local/bin:...; ",   // 与 R2E 的 DOCKER_PATH 一致
  "setup": ["...安装 R2E 的 4 个工具到 /usr/local/bin，复现 R2E setup_env..."],
  "eval": {"cmd": "bash /root/run_tests.sh ...", "timeout": 300},  // 可选
  "trajectories": [[step, ...], ...],                             // 第 i 条 = episodes[i] 的动作

  // ---- 新增字段 ----
  "source": "r2e-collect | r2e-public",
  "repo": "pandas",
  "episodes": [episode, ...]                                      // 与 trajectories 等长、同序
}
```

### 2.1 step（在现有 step 上加可选键）

| 键 | 类型 | 含义 |
|---|---|---|
| `kind`, `cmd`, `timeout` | 现有 | R2E 动作一律转成 `kind: "bash"`，`cmd` 是 R2E `Action.to_bashcmd()` 的**原样**结果加 `timeout 90` 前缀（例：`file_editor str_replace --path ... --old_str ... --new_str ...`），配合 setup 里装好的 R2E 工具脚本，回放语义与采集时逐字节一致 |
| `tool` | str | `execute_bash / file_editor:view / file_editor:str_replace / search / finish ...`，分析用 |
| `think_ms` | float | 本步动作之前那次 LLM 调用的墙钟时长（含 vLLM 排队、prefill、decode）。**回放时按它睡眠代替 LLM** |
| `exec_ms_rec` | float | 采集时该动作在沙箱里的执行时长（R2E `env.step` 的墙钟） |
| `t_think_ms`, `t_exec_ms` | float | 两段的开始时刻，相对 episode 的 `arrive_ms`。只有 `timing="abs"` 的 trace 有 |
| `tok_in`, `tok_out` | int | 这次 LLM 调用的 prompt / completion token 数（可用来按负载重新缩放 think time） |
| `out_len` | int | 观测（工具输出）字节数 |
| `exit` | int/null | 工具退出码（能拿到时） |
| `mutates` | bool | 粗分类：该动作是否可能改仓库状态（`view/search/finish` 为 false；`execute_bash` 一律 true）。供"组内公共前缀"和停放分析用，**不用于正确性** |
| `out_sha` | str | 观测（工具输出全文）的 sha256 前 16 位。E15 回放时逐步比对，与 fingerprint 互补 |
| `net` | bool | 动作是否依赖网络（pip/conda/apt install、git fetch/clone、curl、wget）。回放结果可能和采集时不同，校验时单独统计 |
| `mem_anon_idle`, `mem_file_idle` | int | 沙箱 cgroup 的 anon 和 file（字节），在本步动作执行**之前**读取，也就是 think 段结束时：停放能释放的是 anon，file（page cache、可写层）是可回收的 |
| `mem_anon_after`, `mem_file_after` | int | 本步动作执行**之后**立刻读取 |
| `mem_peak` | int | cgroup 的 `memory.peak`：容器启动以来的高水位，不是每步单独的峰值（6.8 内核不能按步重置） |

### 2.2 episode

| 键 | 类型 | 含义 |
|---|---|---|
| `traj` | int | 对应 `trajectories` 的下标 |
| `episode_id` | str | 全局唯一 |
| `group_id` | str | 同一任务、同一训练步的 G 个 rollout 共享（GRPO 组） |
| `group_kind` | str | `real`（采集时就是一组同时发出）/ `pseudo`（公开数据：同一实例的多条轨迹凑成一组，时间上不同时） |
| `rollout_idx` | int | 组内序号 0..G-1 |
| `train_step` | int/null | 同步模式下的训练步；异步模式为 null |
| `arrive_ms` | float/null | 沙箱开始创建的时刻，相对 trace 的 t0（`meta.t0_epoch_ms`）。`timing="dur"` 时为 null |
| `ready_ms` | float | 沙箱就绪（R2E `reset` 结束）相对 `arrive_ms` |
| `reward_ms` | float/null | 末尾跑测试算 reward 的时长（这段沙箱是忙的） |
| `end_ms` | float | 沙箱释放（`close` 结束）相对 `arrive_ms` |
| `end` | str | `finish / max_steps / timeout / truncation / env_timeout / llm_error / unknown` |
| `reward_rec` | float/null | 采集时的 reward |
| `timing` | str | `abs`（自己采的，所有时刻都是真实时间戳）/ `dur`（公开数据，只有每步时长，没有到达时间） |
| `container_mem_peak` | int/null | 容器内存峰值（字节，取 cgroup `memory.peak`） |
| `mem_ready` | obj/null | 沙箱就绪时 cgroup 的 {anon, file, shmem, cur, peak} |
| `image_digests` | list | 镜像的 RepoDigests（`repo@sha256:…`）。E0 按 digest 预转换镜像，回放时用同一个 |

**沙箱生命周期**（`timing="abs"`）：

```
arrive ──reset── ready ─[think₁][exec₁][think₂][exec₂]…[thinkₙ][execₙ]─ reward ─ close ─ end
```

- **忙**：reset、每个 exec、reward、close。**闲**：每段 think（加上 step 之间的少量框架开销）。
- `timing="dur"` 时，生命周期按 `Σthink + Σexec` 近似（没有 reset/reward），在结果里单独标出。

## 3. `NAME.meta.json`

```jsonc
{
  "format": "wtrace/1",
  "source": "r2e-collect",
  "t0_epoch_ms": 1765000000000,
  "model": "agentica-org/DeepSWE-Preview",
  "serving": {"engine": "vllm", "version": "...", "tp": 8, "replicas": 1, "gpus": "8xH100-80G",
              "max_model_len": 40960, "gpu_memory_utilization": 0.9, "prefix_caching": true},
  "harness": {"rllm": "v0.2.1 <sha>", "r2egym": "<sha>", "scaffold": "r2egym",
              "max_steps": 50, "trajectory_timeout_s": 5400, "step_timeout_s": 90, "reward_timeout_s": 300,
              "max_prompt_length": 4096, "max_response_length": 32768, "temperature": 1.0},
  "mode": "sync | async",
  "B": 1, "G": 8, "concurrency": 8,
  "tasks_from": "R2E-Gym/R2E-Gym-Subset", "task_seed": 0, "n_tasks": 100,
  "host": {"cpus": 192, "mem_gb": 2048, "docker": "..."},
  "notes": "..."
}
```

## 4. `NAME.samples.csv`（可选）

```
t_ms,kind,key,value
1520.3,vllm,num_requests_running,8
1520.3,vllm,num_requests_waiting,0
1520.3,vllm,kv_cache_usage,0.31
1520.3,vllm,ttft_sum,812.4          # 累积直方图：窗口内平均 TTFT = Δsum/Δcount（rLLM 不走流式，拿不到单请求 TTFT）
1520.3,vllm,ttft_count,301
3011.0,mem_anon,<episode_id>,73400320   # 每 1 s 读一次沙箱 cgroup：mem_anon / mem_file / mem_cur
```

## 5. 与回放器（E15，待实现）的约定

- 每步：`sleep(think_ms × think_scale)` → 执行 `cmd` → fingerprint 校验（oracle 仍是"从 S0 线性回放同一动作序列"）。
- 同步模式：按 `train_step` 分批，一批全部结束再开下一批；异步模式：按 `arrive_ms` 到达。
- 只有组结构、没有真实到达时间的 trace（`timing="dur"`）只能用同步模式回放，到达时间由回放器生成。
- **单副本采集如何组成训练步**：DeepSWE 原配方是 8 节点 × 8 卡、TP=8，也就是 8 个 vLLM 副本，每步 B=8 个任务 × G=8 = 64 个 rollout，平均每个副本 8 个并发。我们只有 8 卡 = 1 个副本，所以采集时每步跑 B=1 × G=8（每副本负载与原配方相同），
  回放时把连续 8 个组拼成一个逻辑训练步（`train_step_logical = train_step // 8`），组内时间相对各自起点对齐。
  假设：各副本之间相互独立、请求按负载均分。这一点写进论文的 threats。

## 6. 兼容性检查

- `rl.load_tasks()` 读新文件：`trajectories` 不为空的任务都保留，`episodes` 被忽略。
- `rl.Replayer.step()`：所有步都是 `kind: "bash"`，不依赖 `/root/bench/edit.py`（R2E 镜像里没有 `/opt/miniconda3`）。
- 已知差异：Replayer 会 `export PYTHONDONTWRITEBYTECODE=1`，R2E 采集时没有设。`__pycache__` 在这些仓库里通常被 `.gitignore` 忽略，不影响 fingerprint；第 4 步抽样校验时确认。
