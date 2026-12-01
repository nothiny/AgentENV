# Sandbox backend benchmark

The experiments of `AgentENV_Benchmark_Spec.md` (Firecracker vs containers), runnable again and again. Every round runs its own server on fresh, private state. Every sample is checked for correctness, and the data lands in one format.

| File | What it does |
|---|---|
| `run.sh` | Runs rounds of one experiment for one or more profiles. Each round gets a private mount namespace, home, run, tmp and CLI config, and a baseline check afterwards. |
| `matrix.sh` | Runs the whole spec matrix (E1–E14), then `analyze.py`. |
| `bench.py` | Runs one round, inside `run.sh`'s namespace. |
| `analyze.py` | Writes `summary.csv`, `ratios.csv` (against a baseline profile, with a bootstrap CI) and `checks.csv`. |
| `aenvbench/profiles.py` | The configurations: `FC`, `CT-runc`, `CT-crun`, `CT-share`, `CT-share-crun`, `CT-reread`, `CT-nopre`. |
| `aenvbench/experiments.py` | E1–E10 and E14. |
| `aenvbench/rl.py` | E11–E13: recorded agent trajectories replayed as GRPO groups, a search tree and episode resets. |
| `guest/workset.c` | A working set whose every page is checked after a restore, a fork or a pause. It also drives writes (by ratio or stride) and probes `MADV_DONTNEED`. |
| `guest/micro.c` | CPU, syscall, mmap and file I/O microbenchmarks. |
| `rl/convert_swe_agent.py` | Turns SWE-agent or OpenHands trajectories into tasks. |
| `rl/sample-tasks.jsonl` | A small task with no download needed, for smoke runs. |

## Running

Run as root inside `yzd-aenv-ct-dev`.

1. Build the workspace (server, CLI, ublk daemon). For the shared-pages profiles, also build the patched CRIU (`images/criu/README.md`).
2. Make sure no other server is running and port 18000 is free.

```bash
export REGCTL_CONFIG=/state/criu-spike/regctl.json
export BENCH_TOOLS_VERSION=0.1.2-dev.3 BENCH_TOOLS_URL='ocidir:///state/tools-oci:{version}'
out=/state/bench/$(date +%F)

# One experiment, three profiles, three rounds:
bash /src/scripts/benchmark/run.sh $out/E3 E3 FC,CT-runc,CT-share 3 -- --mib 1024 --levels 1,8,32

# An extra server key for the container profiles:
bash /src/scripts/benchmark/run.sh $out/E3-rc32 E3 CT-share 3 -- --set restore_concurrency=32

# Everything (E11–E13 need BENCH_TASKS), then the summary:
BENCH_TASKS=/state/rl/tasks.jsonl bash /src/scripts/benchmark/matrix.sh $out/matrix 3

# Smaller sizes, for a quick check of the tooling:
BENCH_QUICK=1 BENCH_TASKS=/src/scripts/benchmark/rl/sample-tasks.jsonl \
  bash /src/scripts/benchmark/matrix.sh $out/quick 1

python3 /src/scripts/benchmark/analyze.py $out/matrix --baseline CT-runc
```

`run.sh` skips a round whose `samples.jsonl` already exists, so rerunning a command finishes an interrupted run. A round that leaves mounts, OCI containers, network namespaces or ublk devices behind keeps its state directory (`OUT/.work.*`) and stops the run with exit status 125.

**Other environment variables:**

- `BENCH_CRIU`: the patched CRIU (default `/state/criu-shared/criu`);
- `BENCH_COLD_IMAGES=1`: start every round with an empty image cache;
- `BENCH_SERVER`, `BENCH_CLI`: other server and CLI binaries.

## Experiments

| Exp | What it measures | Main options |
|---|---|---|
| **E1** | Cold creates one at a time: `create_ms`, `create_ready_ms` (to the first exec), `delete_ms`. Phases come from `/metrics` stage histograms, and for containers from the `container ready` fields. | `--samples`, `--image` |
| **E2** | Concurrent cold creates: `create_ms` per create, `creates_per_s` per level. | `--levels 1,8,32,64` |
| **E3** | Snapshot launches of a verified working set: `launch_first_ms`, `launch_all_ms`, `restore_ms`, and Pss, private and mapped memory per sandbox. | `--mib`, `--levels 1,8,32` |
| **E4** | Full fork fan-out: `fork_ms`, `fork_all_ms` (until every child verifies), `fork_frozen_ms`, memory. | `--levels 1,4,16,32` |
| **E5** | Pause and resume, repeated, with 1% written in between: `pause_ms`, `pause_capture_ms`, `pause_dump_mib`, `resume_ms`, `resume_ready_ms`. | `--samples` |
| **E6** | Capture cost by write ratio, for snapshot, pause and fork. Records `frozen_ms`, `dump_ms`, `pre_dump_ms`, `dump_top_mib` (the dump itself, without its parent), `archive_mib`, `store_growth_mib`, and `trusted_tasks` from the CRIU log. | `--levels 0,10,100,500,1000` (permille), `--samples` (repeats) |
| **E7** | Density: launches until the memory budget, each reading, and optionally writing, its working set. Records `max_sandboxes` and memory per sandbox. | `--budget-mib`, `--write-permille`, `--batch` |
| **E8** | Interleaved writes (every k-th page), then pause, resume and fork 4. Records the children's mapped and private memory. | `--levels 2,10,100` |
| **E9** | Execution overhead: `exec_ms`, CPU, syscall, mmap, file I/O (rootfs and /tmp), `madvise` on shared and private pages, and the `MADV_DONTNEED` result. The same microbenchmarks run on the host too (`where=host`). | `--samples` |
| **E10** | A Python heap (lists, dicts, gc) through snapshot launch, fork and pause: heap intact, memory. | `--image`, `--mib` |
| **E11** | GRPO groups: G rollouts launched at once from each task's ready snapshot S0. Records `t_first_action_ms`, `group_wall_s`, `rollout_wall_s`, `step_ms` (by kind), `steps_per_s` and memory. Each rollout's fingerprints and reward must equal a linear replay's. | `--tasks`, `--levels 8,16,32`, `--concurrency` (parallel groups) |
| **E12** | A search tree per task: fork into `--branch` children, pause the nodes not chosen and resume some later, snapshot and launch one node per level. Records capture times, store and cache growth, and memory. Leaves are checked against linear replays. | `--branch`, `--depth`, `--max-live`, `--seed` |
| **E13** | Episode resets: launch from S0 or a cold create plus setup, then 10 steps. Records `reset_ms` and `episodes_per_h`. | `--samples` |
| **E14** | Soak: mixed launch, exec, write, fork, pause/resume, snapshot and delete, every result verified. Records `soak_op_ok` and `soak_errors`. | `--duration-s`, `--concurrency` |
| **E15** | Node overhead. Not an experiment of its own: every round samples it into `resources.jsonl` every `--sample-period` seconds. That covers memory, PSI, server and ublk RSS, fds and CPU, mounts, and every 12th sample dump-cache, store and artifact bytes. | |

## Data

Each round's directory, `OUT/<profile>/r<round>/`, holds:

- `env.json`: commit, CRIU patch and binary hashes, kernel, CPU, memory, file system, profile, options and seed;
- `samples.jsonl`: one sample per line, in the spec section 7 schema, with `metric`, `value`, `ok`, `warmup` and parameters such as `n`, `G`, `permille`, `state`, `kind`;
- `checks.jsonl`: every correctness check, and `ok`;
- `resources.jsonl`: the node samples;
- `server.toml` and `server.log` (JSON logs, from which the phase, capture and restore fields come);
- `ublk-before.txt`, `ublk-after.txt`, `exit-status`.

`analyze.py` leaves warm-up samples and samples with `ok=false` out of every statistic. A failed check is listed in `checks.csv` and makes `analyze.py` exit 1.

## RL tasks

`aenvbench/rl.py` documents the task format. Each task has:

- an image and a working directory;
- an environment prefix (for SWE-bench, `source /opt/miniconda3/bin/activate testbed && `);
- setup commands, run before the S0 snapshot;
- an optional eval command, whose exit status is the reward;
- trajectories, which are lists of bash and edit steps.

Edits run through a small Python helper in the sandbox, so the image needs Python, as SWE-bench images have.

To use recorded trajectories (for example `nebius/SWE-agent-trajectories` or `SWE-Gym/OpenHands-SFT-Trajectories`):

1. Export the rows to JSONL.
2. Build an eval map (instance id to test command) from SWE-bench's harness.
3. Convert:

   ```bash
   python3 rl/convert_swe_agent.py rows.jsonl /state/rl/tasks.jsonl --eval-map eval.json --min-trajectories 4
   ```

The converter prints how many actions it could not parse. Check that number before using the tasks.

**Fingerprints:** after every step, the replayer takes the sha256 of `git status --porcelain` plus `git diff` in the working directory. A rollout, a fork or a resume that disagrees with the linear replay of the same actions fails a check. Non-deterministic commands (timestamps, random output written to the repository) make such checks fail: drop those steps from the task.
