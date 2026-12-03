你在 yzd_106 上为一篇 ATC 论文跑验证实验 **V2 守卫下的 RSS 增长**。你的任务是跑测试、记录事实、发现问题；**不要下结论**。

## 环境与规矩（必须遵守）

- yzd_106 是共享宿主机，别人的任务也在上面跑。
  - 没有 sudo。不要用 `--privileged`，不要碰宿主机 `/dev`，不要动 `yzd-aenv-ct-dev-privileged` 容器。
- dev 容器是 `yzd-aenv-ct-dev`，路径对应关系：
  - 宿主机 `/home/i_yinzida/AgentENV-ct` = 容器 `/src`；
  - 宿主机 `/var/tmp/i_yinzida/aenv-ct/state` = 容器 `/state`。
- 需要 root 的测试用 `docker exec -u 0`。cargo 只能用 `docker exec -u developer` 跑。
- **同一时间只能有一个 server（端口 18000）。** 开始前确认以下两条命令都输出 0：
  - `ss -ltn | grep -c ':18000 '`
  - `ps -u i_yinzida -o args | grep -c '[r]un.sh'`
- 禁止 `pkill`、`killall`、`docker * prune`，只能 kill 你自己记录下来的 PID。
- 只删除你自己创建的目录，不要写 `rm -rf "$X"/*` 这种命令。
- 不改 `/src` 下的代码，不 commit，不 push。发现代码或脚本的问题，写进"发现的问题"，不要自己修。临时脚本放在 `/state/bench/week1/tools/`。
- 长时间的命令用 `nohup … > LOG 2>&1 &` 放到后台，记下 PID，再轮询 LOG。

## 结果文档

```bash
cd /home/i_yinzida/AgentENV-ct && git fetch -q private atc
[ -d /home/i_yinzida/atc-paper ] || git worktree add --detach /home/i_yinzida/atc-paper private/atc
```

本项写入 `/home/i_yinzida/atc-paper/paper/results/V2-guard-rss.md`，各节的要求：

- **方法与命令**：实际执行的每条命令；
- **环境**：git sha、CRIU sha256、内核版本、`uptime`、数据目录；
- **结果**：表格加原始数据路径；
- **发现的问题**：新增这一节；
- **结论**：留空。

在 `paper/atc-todo.md` 里把 V2 标成 `[~]`。

## 背景（帮助你理解数据，不要据此下结论）

CT-share-u 恢复时，把快照页按 `MAP_PRIVATE` 文件映射进进程，并装了一个 seccomp 守卫：对这些映射区调用 `madvise(MADV_DONTNEED)` 会返回 EINVAL。这是为了防止重新读出快照里的旧数据。

副作用：分配器想把空闲内存还给内核时会失败，这部分内存就留在进程里。

CT-runc-u 是普通 CRIU 恢复：没有文件映射，也没有守卫，`madvise` 正常生效。

所以同一负载下，两者 RSS 和 PSS 的差别，就是守卫的代价。判定标准（供 Claude 用）：增长不超过工作集（1 GiB）的 10%。

## 数据来源：E18

V1 的 prompt 已经跑过 `/state/bench/week1/E18`（CT-share-u 和 CT-runc-u 各 2 轮，`--mib 1024 --samples 6`）。

**如果这份数据已存在**：每个 round 目录的 `exit-status` 都是 0，且 `checks.jsonl` 都通过，就直接用。

**如果不存在**，按下面的命令跑：

```bash
C=yzd-aenv-ct-dev
docker exec -u 0 $C bash /state/aenv-ct-root-setup.sh
docker exec $C ls /src/scripts/benchmark/aenvbench/zoo.py
# 镜像预热：/state/bench/week1/warm 下没有对应镜像的成功记录时才做
for img in docker.io/library/python:3.12 docker.io/library/golang:1.22; do
  docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
    bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/warm E0 CT-share-u 1 -- --image $img"
done
# 冒烟测试（必须全部通过），然后跑完整版
docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
  bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E18-smoke E18 CT-share-u 1 -- --mib 128 --samples 2'
docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
  bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E18 E18 CT-share-u,CT-runc-u 2 -- --mib 1024 --samples 6'
```

## 要整理什么

数据在 `/state/bench/week1/E18/{CT-share-u,CT-runc-u}/r{1,2}/samples.jsonl`。

**`samples.jsonl` 里的内存指标（单位 MiB，每个实例一条）：**

- 通用：`rss_mib`、`pss_mib`、`anon_mib`、`private_mib`；
- 只有 CT-share-u 有：`image_mapped_mib`，即映射自快照文件、当前驻留的部分；
- `memcg_current_mib`、`memcg_anon_mib`、`memcg_file_mib`，即该沙箱 cgroup 的内存。

**字段：**

- `lang`：`py`、`pyjemalloc` 或 `go`；
- `state`：`source`（快照前的源沙箱）、`launched`（`cycle` 为 0）、`step`（`cycle` 为 1–5）、`shrink`（`cycle` 为 6，释放一半堆后）；
- `sandbox`：实例 id。

**表 1：每个 lang 一张小表。**

- 行：`state` 和 `cycle`（launched、step 1…5、shrink）。
- 列：CT-share-u 与 CT-runc-u 的 `rss_mib`、`pss_mib` 和 `memcg_current_mib`，取 4 个实例的平均值，再取 2 轮的中位数；CT-share-u 另加 `image_mapped_mib`。
- 再加两列：两者的差（share − runc），以及这个差占 1024 MiB 的百分比。

**表 2：shrink 前后的回收量。**

- 每个 lang、每个配置：`rss(step 5) − rss(shrink)`，即释放一半堆以后实际还给内核的 MiB 数。
- 预期 runc 能还回约 512 MiB，CT-share-u 可能还得更少。**只记录数字，不要评价。**

**表 3：4 个实例的总 PSS。** 每个 lang、每个配置，在 launched、step 5 和 shrink 时的总 PSS。这一项衡量共享带来的密度。

**正确性：** 列出 `checks.jsonl` 里每个 lang 的 `cycle ends in the same heap everywhere`：通过了几条、失败了几条。失败时写明 lang、cycle 和 digests。如果 pyjemalloc 的 setup 失败（`apt-get` 无法联网），只记录 stderr。

## 交付

1. 填好 `V2-guard-rss.md`，"结论"留空。
2. 在 `atc-todo.md` 里把 V2 标成 `[~]`。
3. 在对话里给出三张表、失败的检查、发现的问题和数据目录。
