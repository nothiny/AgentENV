你在 yzd_106 上为一篇 ATC 论文跑**修复后的回归和重测**：R0 回归套件、V1b 和 V2b（运行时）、V4b（热集）。你的任务是跑测试、记录事实、发现问题；**不要下结论**。

## 环境与规矩（必须遵守）

- yzd_106 是共享宿主机，别人的任务也在上面跑。
  - 没有 sudo。不要用 `--privileged`，不要碰宿主机 `/dev`，不要动 `yzd-aenv-ct-dev-privileged` 容器。
- dev 容器 `yzd-aenv-ct-dev`：宿主机 `/home/i_yinzida/AgentENV-ct` = 容器 `/src`；宿主机 `/var/tmp/i_yinzida/aenv-ct/state` = 容器 `/state`。
- 需要 root 的测试用 `docker exec -u 0`。cargo 只能用 `docker exec -u developer` 跑。
- **同一时间只能有一个 server（端口 18000）。** 下面各部分按顺序一个一个跑。开始每个部分之前确认以下两条命令都输出 0：
  - `ss -ltn | grep -c ':18000 '`
  - `ps -u i_yinzida -o args | grep -c '[r]un.sh\|[h]otset.sh\|[r]un-full.sh'`
- 禁止 `pkill`、`killall`、`docker * prune`，只能 kill 你自己记录下来的 PID。只删除你自己创建的目录。
- 不改 `/src` 下的代码，不 commit，不 push。发现的问题写进"发现的问题"，不要自己修。临时脚本放在 `/state/bench/week1/tools/`。
- 长时间的命令用 `nohup … > LOG 2>&1 &` 放到后台，记下 PID，再轮询。

## 前提：新代码已安装（不满足就停下来报告）

```bash
C=yzd-aenv-ct-dev
docker exec -u 0 $C bash /state/aenv-ct-root-setup.sh
git -C /home/i_yinzida/AgentENV-ct log --oneline -1                 # 记下 sha
docker exec $C /state/criu-shared/criu --share-fill-holes 8 --no-share-lazy-root-map --version   # 必须成功（patch 0007、0009）
docker exec $C grep -c -a dump_flatten_keep_root_max_pct /target/release/server                 # ≥ 1
docker exec $C grep -c -a dump_flatten_keep_root_max_pct /target/debug/server                   # ≥ 1（回归套件用 debug 版）
```

## 结果文档

本轮用一个新的工作树，基于**本地**的 `atc` 分支。它包含 V1–V5 的结论（提交 46d2fd8），而远端 `private/atc` 还没有这个提交。不要再用旧的 `/home/i_yinzida/atc-paper`。

```bash
cd /home/i_yinzida/AgentENV-ct && git log --oneline -1 atc          # 应包含 "V1-V5 results (Codex) and conclusions"
[ -d /home/i_yinzida/atc-paper-r2 ] || git worktree add --detach /home/i_yinzida/atc-paper-r2 atc
```

下面写入的结果文档都在 `/home/i_yinzida/atc-paper-r2/paper/` 下。

- R0 写进 `paper/results/R0-regression.md`（新建，格式照其他结果文档）。
- V1b 在 `V1-mapped-ratio.md` 末尾新增一节"V1b（修复后）"；V2b 和 V4b 同理，分别写进 V2、V4 的文档。
- 每节都要写方法、命令、环境（git sha、CRIU sha256）、结果、发现的问题。**"结论"留空。**

## R0：回归套件（userns，约 30 分钟）

```bash
cd /var/tmp/i_yinzida/aenv-ct/state
RUN_FULL_ENV="AENV_CONTAINER_USER_NAMESPACE=true AENV_CONTAINER_CRIU_PATH=/state/criu-shared/criu" RUN_FULL_TAG=-fix1204 \
  bash run-full.sh sharedpages-runc snapshot-runc fork-runc pause-runc multinode-chain-runc 2>&1 | grep -v "^mounts" | tee /state/bench/week1/R0.log
```

**记录：**

- 每个套件的结果：退出码，以及通过和失败的项数；所有 FAIL 行原样贴上。
- 从 `full-*-fix1204.out` 和 server 日志里摘出以下几项出现的次数，并各附一两行样例：
  - `share-pages: can't move a piece`
  - `share-pages: can't punch`
  - `nr_share_punched`
  - `pages of small holes dumped as zeros`
  - `joined .* adjacent anonymous VMAs`
  - `guarding .* ranges`（看括号里覆盖的页数）
  - `merged .* kind`（看合并的类型）

## V1b 和 V2b：运行时重测（约 2 小时）

1. 冒烟（必须 0 个失败检查）：

   ```bash
   docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
     bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E18b-smoke E18 CT-share-u 1 -- --mib 128 --samples 2'
   ```

2. 正式运行：

   ```bash
   docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
     bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E18b E18 CT-share-u,CT-runc-u 2 -- --mib 1024 --samples 6'
   docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
     bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/V1b/E5 E5 CT-share-u 2 -- --mib 1024'
   ```

3. CPython 的"读也会写"对照（只跑 py，用全量遍历的摘要方式，1 轮）：

   ```bash
   docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv \
     -e BENCH_ZOO_DIGEST=full $C \
     bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/E18b-full E18 CT-share-u 1 -- --mib 1024 --samples 6 --levels py'
   ```

**整理（格式与 V1、V2 原来的表相同，便于对比）：**

- **V1b：** E18b 中 CT-share-u 的 `lang × phase × cycle` 表。列为 mapped、overlaid、read、`share_mapped_ratio`、`share_coverage`，另加一列"碎片化损失 = read ÷ (mapped + read)"。
  - 这次每次恢复只记录一次，不需要再按 phase 过滤；
  - 另外列出 restore 日志里 `nr_share_punched`、`joined`、`small holes` 的计数。
  - 再加 E5 两轮的表，以及 E18b-full（py）的 resume 表，与 E18b 的 py 对照。
- **V2b：**
  - 原来的表 1、2、3（RSS、PSS、memcg、image_mapped；shrink 回收量；4 个实例的总 PSS）；
  - 特别注明 py（`malloc_trim`）和 pyjemalloc（`background_thread`）在 shrink 后，CT-share-u 和 CT-runc-u 各回收了多少；
  - 第 4 轮合并之后 inst0 的 PSS，并在 server 日志里找 `dump chain merged` 那一行，记下 `kind`（Upper 或 Full）。
- **检查：** `checks.jsonl` 中所有 `cycle ends in the same heap everywhere` 的通过数和失败数。

## V4b：热集重测（约 1.5 小时）

```bash
docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=256 $C \
  bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/week1/V4b/smoke hot'
docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=1024 -e HOT_DELAY_MS=20 $C \
  bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/week1/V4b/d20 "hot stale nohot eager"'
docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=1024 -e HOT_DELAY_MS=2 $C \
  bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/week1/V4b/d2 "hot stale nohot"'
for d in d20 d2; do docker exec -u 0 $C python3 /src/scripts/bench/hotset/hotset_report.py /state/bench/week1/V4b/$d; done
```

**先跑 `hotset_report.py` 再删除 `/state/hotset-iso.*`**：report 要读里面的 repository 才能算召回和精度，结果会写进 `report.json`。

**整理：**

- report 的表格原样贴上，新增的列有：放大倍数，以及按页和按 1 MiB 块分别计算的召回和精度。
- 与 V4 原来的表逐列对比：就绪时间、就绪前拉取的字节数、第 1 步耗时、demand 字节数。
- 在节点 B 的日志里看 `nr_share_punched`，以及 `lazy dump level fetched` 是否在 `container ready` 之后才出现，记录各层的时间先后。

## 交付

1. 填好 R0、V1b、V2b、V4b 各节，"结论"留空。
2. 在 `atc-todo.md` 里把 V1b、V2b、V4b 标成 `[~]`。
3. 在对话里给出各表、失败的检查、发现的问题和数据目录。
