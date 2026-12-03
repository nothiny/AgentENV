# W-Trace: collecting timed agentic-RL rollouts

Tools for the ATC paper's real-trace workload (W-Trace). Format:
`paper/trace-format.md` on the `atc` branch.

| file | what |
|---|---|
| `collect_r2e.py` | runs rLLM's rollout engine (the one DeepSWE was trained with) on R2E-Gym tasks against a vLLM server, GRPO-style (sync or async), and logs epoch-ms timestamps for every LLM call and sandbox operation |
| `r2e2trace.py` | collector output, or the public R2E-Gym rollout dumps, -> `NAME.tasks.jsonl` + `NAME.meta.json` (tasks JSONL of `scripts/benchmark/aenvbench/rl.py`, plus `episodes` and per-step timing) |
| `exp0.py` | offline characterization (Exp-0 / V6): think and exec CDFs, idle and parkable fraction per sandbox, resume rate vs. node restore throughput, group spread, common action prefix |

## Why this setup

- **Harness = the RL recipe's own.** DeepSWE (`rllm` v0.2.x, `examples/swe/train_deepswe_32b.sh`):
  Qwen3-32B, R2E-Gym-Subset, `rollout.n=8` (G=8), `train_batch_size=8` (B=8), `max_steps=50`,
  `trajectory_timeout=5400`, temperature 1.0, prompt 4096 / response 32768 tokens,
  8 nodes x 8 GPUs, vLLM TP=8 (8 replicas).
- **Load per replica matches training.** The recipe runs B*G=64 rollouts on 8 replicas, about 8 per
  replica. On one 8-GPU node we run 1 replica (TP=8) with **B=1, G=8**. Think time depends on how
  loaded the server is, so this is the setting that matters; trace-format.md section 5 explains how
  8 consecutive groups are stitched into one logical training step.
- **Two policies:** `agentica-org/DeepSWE-Preview` (after RL: late-training behavior) and
  `Qwen/Qwen3-32B` (the starting point: early-training behavior).

## Machine

8x H100 80G or 8x H200, 64+ cores, 256+ GB RAM, Docker. Disk: model weights (~65 GB per model)
plus R2E images (0.6-1 GB compressed each, one per task; 100 tasks ~ 60-100 GB, layers shared
within a repo, not measured yet) plus output (~3 MB per episode).

## Install (pinned)

The collector only needs the client side. vLLM can run from its own Docker image
(`vllm/vllm-openai`), so the collector's venv does not need CUDA.

```bash
uv venv -p 3.11 ~/wtrace && . ~/wtrace/bin/activate
git clone --depth 1 -b v0.2.1 https://github.com/rllm-org/rllm.git
git clone --depth 1 https://github.com/R2E-Gym/R2E-Gym.git
uv pip install torch --index-url https://download.pytorch.org/whl/cpu
uv pip install "transformers>=4.55,<5" "huggingface_hub>=0.34,<1.0" "datasets>=2.20,<4" \
    openai numpy pandas docker pydantic tqdm PyYAML hydra-core wrapt \
    pylatexenc httpx gym kubernetes fire "swebench==3.0.2"
uv pip install --no-deps -e rllm -e R2E-Gym
python -c "from rllm.environments.swe.swe import SWEEnv; from r2egym.agenthub.environment.env import RepoEnv; print('ok')"
```

The two projects' pins conflict, which is why both are installed with `--no-deps`:
- rLLM wants `datasets>=2.20` and `transformers>=4.55`.
- R2E-Gym pins `datasets==2.19` and `swebench==3.0.2`.
- R2E-Gym's code imports `HfFolder`, which is gone in `huggingface_hub` 1.x.

The list above was found by trial on yzd_106 (2026-12-03). The trial stopped before
`swebench==3.0.2` was installed (`swebench` 3.0.15 lacks `get_eval_type`), so check the last
import line yourself.

Record the two commit shas; `collect_r2e.py` also writes them into `OUT.meta.json`.

## Run

1. Serve the policy, one replica over all 8 GPUs, in its own terminal:

   ```bash
   vllm serve agentica-org/DeepSWE-Preview --tensor-parallel-size 8 --max-model-len 40960 \
       --port 8000 --gpu-memory-utilization 0.9 --enable-prefix-caching
   ```

2. Pre-pull the images. Otherwise the pulls are counted as sandbox start time:

   ```bash
   python collect_r2e.py --tasks 100 --list-images --out x | xargs -P 8 -n 1 docker pull
   ```

3. Pilot: 1 task x 8 rollouts, about 1 hour. Then check the numbers:

   ```bash
   python collect_r2e.py --model agentica-org/DeepSWE-Preview --mode sync --tasks 1 --out runs/pilot
   python r2e2trace.py runs/pilot.raw.jsonl --out runs/pilot --meta runs/pilot.meta.json --r2e-src R2E-Gym
   python exp0.py runs/pilot.tasks.jsonl --outdir runs/pilot-exp0
   ```

4. Full runs, one policy at a time. Each run can be resumed with `--resume`:

   ```bash
   python collect_r2e.py --model agentica-org/DeepSWE-Preview --mode sync  --tasks 100 --out runs/deepswe-sync
   python collect_r2e.py --model agentica-org/DeepSWE-Preview --mode async --tasks 40 --task-seed 1 --out runs/deepswe-async
   # restart vLLM with Qwen/Qwen3-32B, then:
   python collect_r2e.py --model Qwen/Qwen3-32B --mode sync --tasks 100 --out runs/qwen3-sync
   ```

   Pass `--gpus 8xH200-141G` (and `--serving-notes`) so the meta file says what produced the trace.

**Time estimate.** This comes from a 39-episode sample of the public R2E-Gym dumps, not from a
measurement. An episode takes 10-30 minutes with 8 concurrent rollouts per replica. A sync step
waits for its slowest rollout (capped at 5400 s), so expect ~40 min per step: 100 tasks is about
2-3 days per policy. Use `--tasks 50` if that is too long. The pilot gives the real number.

Bring back `runs/*.raw.jsonl`, `*.meta.json` and `*.samples.csv`.

## Notes from testing

- `--model` must be the name vLLM serves (`--served-model-name`, by default the HF id).
  rLLM's OpenAIEngine sends its own `model` field, and the collector passes `--model` to it.
- If one rollout fails (vLLM unreachable after rLLM's 3 retries, the initial prompt longer than 4096
  tokens, ...), it is recorded with `end=error`. Its sandbox is closed and the run goes on; rLLM itself
  would abort the whole batch. Episodes without steps are dropped by `r2e2trace.py` and counted in
  `NAME.meta.json` (`dropped_without_steps`).
- `--resume` reruns only the missing rollouts. A resumed sync step therefore does not have the
  barrier timing of a normal step; leave such steps out of group-spread analysis (their `t_submit`
  is later than the rest of the group's).

## Memory and replay fields

- Memory comes from each sandbox's cgroup v2 (`memory.stat` anon and file, `memory.current`,
  `memory.peak`), read right before and right after every action and every `--mem-every` second.
  anon is what parking frees; file (page cache, writable layer) is reclaimable. `memory.peak` is a
  high-water mark since the container started (kernel 6.8 cannot reset it per step).
- Every step records `out_sha` (sha256 of the observation) for step-by-step replay checks, and
  `r2e2trace.py` flags network-dependent actions (`net`: pip/conda/apt install, git fetch/clone,
  curl, wget). The image digest is recorded per episode (`image_digests`).
- vLLM's time-to-first-token is only available as a histogram (rLLM does not stream), sampled
  in `samples.csv` as `ttft_sum`/`ttft_count`.

## Tests

```bash
# real rLLM v0.2.1 code paths, fake vLLM HTTP server, fake R2E sandbox: no GPU, Docker or network
python test_collect_r2e.py --tokenizer /path/to/any/Qwen3/snapshot     # expect: ALL OK
```

## Dry run (no GPU, no Docker)

```bash
python collect_r2e.py --dry-run --tasks 6 --B 2 --G 4 --out /tmp/dry/sync
python r2e2trace.py /tmp/dry/sync.raw.jsonl --out /tmp/dry/sync --meta /tmp/dry/sync.meta.json
python exp0.py /tmp/dry/sync.tasks.jsonl --outdir /tmp/dry/exp0
```

The dry run exercises only this directory's own code, with fake engine, env and agent classes.
`test_collect_r2e.py` also runs rLLM's real engine, agent and parser. What neither covers is
R2E-Gym's Docker runtime (container start, tools, reward) and a real vLLM; the pilot covers those.
