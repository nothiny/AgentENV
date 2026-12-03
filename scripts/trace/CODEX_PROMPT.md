# Codex prompt: collect W-Trace on an 8-GPU server

Copy everything below the line into Codex on the collection machine.

---

你在一台 8 卡服务器（H100 80G 或 H200）上为一篇 USENIX ATC 论文采集"真实 agentic RL rollout trace"。目标是记录 RL 训练里每个沙箱的时间结构：每一步 LLM 生成要等多久（think time）、工具执行多久、每个 GRPO 组的 G 个 rollout 怎样并行和结束。**你不训练模型，只按 RL 训练的方式跑 rollout，并记录时间戳。**

## 背景（先读）
- 代码：`https://github.com/nothiny/agentenv-fork.git` 的 `traces` 分支，目录 `scripts/trace/`。先读其中的 `README.md`，再读三个脚本的文件头 docstring：
  - `collect_r2e.py`：采集器，用 rLLM v0.2.1 的 rollout 引擎，加 R2E-Gym 环境；
  - `r2e2trace.py`：转换成 trace 格式；
  - `exp0.py`：离线刻画。
- 采集设置照搬 DeepSWE 的 RL 配方（rLLM `examples/swe/train_deepswe_32b.sh`）：
  - R2E-Gym-Subset 任务，G=8，max_steps=50，trajectory_timeout 5400 s，temperature 1.0，prompt 4096 和 response 32768 token；
  - 原配方用 64 卡（8 个 TP=8 的 vLLM 副本，每个副本约 8 个并发 rollout）。我们只有 1 个副本，所以每个"训练步"跑 **B=1 个任务 × G=8**，保证每个副本的负载和训练时一样。**不要擅自提高并发**：think time 取决于 vLLM 负载，提高并发会让数据失真。
- 这些参数都是 `collect_r2e.py` 的默认值，除下文明确写到的以外不要改。

## 规矩
- 不用 sudo，不用 `--privileged`。只删除你自己创建的容器和文件，**不要用 `docker system prune`、`docker rm $(docker ps -aq)`、`pkill`、`killall`**。要停进程，就停你记下 PID 的那个。
- 开始前用 `nvidia-smi` 确认 8 张卡空闲，用 `df -h` 确认磁盘够：模型约 65 GB × 2，R2E 镜像约 60–100 GB，输出几 GB。不够就停下来报告，不要删别人的东西。
- 不要 push 到 `main` 或 `container-backend`。只往 `traces` 分支提交报告文件（见最后一节）。原始数据不进 git。

## 步骤

### 0. 环境（照 README 的 Install 节）
- venv（Python 3.11），装 rLLM v0.2.1 和 R2E-Gym。两者的依赖版本冲突，都用 `--no-deps` 装，具体依赖列表见 README。
- vLLM 用官方 Docker 镜像 `vllm/vllm-openai`（版本 ≥ 0.8.5，要支持 Qwen3），或者 pip 安装。
- 记录下列版本：rLLM 和 R2E-Gym 的 commit、vLLM 版本、驱动和 CUDA 版本、GPU 型号、CPU 核数、内存、Docker 版本。

### 1. 离线自测（不需要 GPU）
```bash
python scripts/trace/test_collect_r2e.py --tokenizer <任意 Qwen3 tokenizer 的本地目录>
```
必须输出 `ALL OK`。失败就修环境（不要改断言），修不好就停下报告。

### 2. 起 vLLM（1 个副本，8 卡 TP=8）
```bash
vllm serve agentica-org/DeepSWE-Preview --tensor-parallel-size 8 --max-model-len 40960 \
    --port 8000 --gpu-memory-utilization 0.9 --enable-prefix-caching
```
- 用 Docker 跑的话，把 HF cache 挂进去，`--gpus all`，端口映射到 8000。
- 记下容器名或 PID。
- 等 `curl localhost:8000/v1/models` 返回模型名之后再继续。

### 3. 预拉镜像
镜像如果在采集时才拉，拉取时间会被算进沙箱启动时间，所以要先拉：
```bash
for spec in "64 0" "32 1" "16 2"; do set -- $spec
  python scripts/trace/collect_r2e.py --tasks $1 --task-seed $2 --list-images --out x
done | sort -u | xargs -P 8 -n 1 docker pull      # 覆盖 R1/R3（seed 0）、R2（seed 1）、R4（seed 2）
```

### 4. Pilot（R0，约 1 小时）
```bash
python scripts/trace/collect_r2e.py --model agentica-org/DeepSWE-Preview --mode sync --tasks 1 \
    --gpus "8xH100-80G" --out runs/R0-pilot          # gpus 按实际填，例如 8xH200-141G
python scripts/trace/r2e2trace.py runs/R0-pilot.raw.jsonl --out runs/R0-pilot --meta runs/R0-pilot.meta.json --r2e-src <R2E-Gym 目录>
python scripts/trace/exp0.py runs/R0-pilot.tasks.jsonl --outdir runs/R0-pilot-exp0
```
检查以下几项，有任何一项不满足就停下来排查，并在报告里写明：
- 8 条 episode 都有步骤；
- **内存采样有效**：raw 记录里每步都有 `mem_before` 和 `mem_after`（来自沙箱 cgroup 的 anon、file、peak），`samples.csv` 里有 `mem_anon` 行，`collect` 块里有 `cgroup` 和 `image_digests`。如果是 null，先检查 cgroup v2 是否可读：`cat /proc/<容器 pid>/cgroup`，再看 `/sys/fs/cgroup/...` 下的 `memory.stat`；
- `end` 大多是 `finish` 或 `max_steps`，不能大量是 `error`；
- `samples.csv` 里有 vLLM 指标和容器内存；
- 每步 think time 是秒级（DeepSWE 预期中位数约 5–20 s），exec 是亚秒级；
- 结束后 `docker ps` 里没有残留的 R2E 容器。

然后用 pilot 的 episode 时长估算下面各轮要多久。同步模式下，每个训练步的时长约等于组内最长 rollout 的时长。

**pilot 后先停下来报告（决策点）：** `exp0.py` 会打印一行 `idle anon p50/p90`。把它和耗时估算一起报告给用户，等用户确认后再开始 R1。

R2E 的沙箱里没有常驻进程，命令都是用 `docker exec` 跑的，所以空闲时的 anon 可能只有几十 MB。如果真是这样，用户可能会决定另采一小批带常驻进程的 trace（例如常驻 IPython kernel 的 scaffold）。那需要另写采集器，不在本 prompt 的范围内，你不要自己去做。

### 5. 正式采集（每轮可以用 `--resume` 续跑）
| 轮 | 命令要点 | 用途 | 机器 |
|---|---|---|---|
| **R1**（最先） | DeepSWE-Preview，`--mode sync --tasks 50 --task-seed 0` | 主 trace：同步 GRPO、组结构、think time、内存。约 1–1.5 天，完成后尽快交付，Exp-0 和 E15 要用 | 本机 |
| **R2** | DeepSWE-Preview，`--mode async --tasks 32 --task-seed 1`（并发仍是 B×G=8） | 异步到达模式 | 有第二台 8 卡机就并行，否则排在 R1 之后 |
| **R3** | `Qwen/Qwen3-32B`，`--mode sync --tasks 32 --task-seed 0` | 训练早期的策略；和 R1 的前 32 个任务相同，可以直接对比 | 有第三台就并行，否则排在 R2 之后 |
| R4（可选） | DeepSWE-Preview，`--mode sync --B 2 --tasks 16 --task-seed 2`（每副本 16 并发） | think time 随负载怎么变，给"think time 缩放"实验做依据 | 有余量时 |

- 每台机器只起一个 vLLM 副本（TP=8），不同轮靠 `--task-seed` 区分任务集。
- 多台机器时，报告里写明每轮在哪台机器上跑、用的什么 GPU：think time 和硬件有关。
- 时间预算一共不超过约 4 天。按 pilot 估算会超出的话，按比例减少 R2 和 R3 的 `--tasks`，R1 不少于 32，并在报告里写明。
- 每轮结束都执行一次 `r2e2trace.py` 和 `exp0.py`。R1 结束后先单独打包交付，不用等其余几轮。

### 6. 报告和交付
- 原始数据：`runs/` 下每一轮的 `*.raw.jsonl`、`*.meta.json`、`*.samples.csv`、`*.tasks.jsonl`，打包成 `wtrace-<日期>.tar.zst`，在报告里写明路径、大小和 sha256。**不要上传到任何外部服务**，等用户自己来取。
- 在 `traces` 分支新建 `scripts/trace/reports/collect-<日期>.md` 并提交、push（只提交这个报告和各轮 exp0 输出里的 `summary.json` 与 PNG，放在 `scripts/trace/reports/<日期>/` 下）。报告写：
  - 环境和版本、实际执行的命令、每轮的任务数、episode 数和耗时；
  - 每轮 `exp0.py` 打印的表格；
  - `end` 的分布，error 的原因；
  - 遇到的问题和你做的偏离（例如减少了任务数）。
  - **只写测到的数字，不要推测或编造。**
- 收尾：停掉 vLLM（只停你记下的容器或 PID），确认没有残留容器。镜像先不删，用户可能要复跑。
