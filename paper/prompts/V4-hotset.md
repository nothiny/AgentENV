你在 yzd_106 上为一篇 ATC 论文跑验证实验 **V4 热集召回和精度**。你的任务是跑测试、记录事实、发现问题；**不要下结论**。

## 环境与规矩（必须遵守）

- yzd_106 是共享宿主机，别人的任务也在上面跑。
  - 没有 sudo。不要用 `--privileged`，不要碰宿主机 `/dev`，不要动 `yzd-aenv-ct-dev-privileged` 容器。
  - 不能用 `tc netem`（需要宿主机 root）。网络延迟用 `HOT_DELAY_MS` 模拟。
- dev 容器是 `yzd-aenv-ct-dev`，路径对应关系：
  - 宿主机 `/home/i_yinzida/AgentENV-ct` = 容器 `/src`；
  - 宿主机 `/var/tmp/i_yinzida/aenv-ct/state` = 容器 `/state`。
- 需要 root 的测试用 `docker exec -u 0`；cargo 只能用 `docker exec -u developer` 跑。
- **同一时间只能有一个 server（端口 18000）。** 脚本自己会依次起两个节点，同一时刻只有一个在跑。开始前确认以下两条命令都输出 0：
  - `ss -ltn | grep -c ':18000 '`
  - `ps -u i_yinzida -o args | grep -c '[r]un.sh\|[h]otset.sh'`
- 禁止 `pkill`、`killall`、`docker * prune`，只能 kill 你自己记录下来的 PID。
- 只删除你自己创建的目录：脚本结束时会打印 `state in /state/hotset-iso.XXXXXX`，数据整理完后，只删这些目录。
- 不改 `/src` 下的代码，不 commit，不 push。发现的问题写进"发现的问题"，不要自己修。临时脚本放在 `/state/bench/week1/tools/`。
- 长时间的命令用 `nohup … > LOG 2>&1 &` 放到后台，记下 PID，再轮询。

## 结果文档

```bash
cd /home/i_yinzida/AgentENV-ct && git fetch -q private atc
[ -d /home/i_yinzida/atc-paper ] || git worktree add --detach /home/i_yinzida/atc-paper private/atc
```

写入 `/home/i_yinzida/atc-paper/paper/results/V4-hotset.md`，各节的要求：

- **方法与命令**；
- **环境**：git sha、CRIU sha256、内核版本、`uptime`；
- **结果**；
- **发现的问题**：新增这一节；
- **结论**：留空。

在 `atc-todo.md` 里把 V4 标成 `[~]`。

## 背景

捕获快照时，server 会扫描沙箱进程的 pagemap。被映射的快照页中，"已驻留、并且仍然是文件页"的那些，就是这个分支实际读过的页（热集），记录在快照 manifest 的 `container.hot` 里。

另一个节点用懒加载（`dump_lazy_fetch`）恢复这个快照时，后台拉取的顺序是：

1. 热集；
2. 本层；
3. 其余部分。

要回答的问题：热集能不能预测新节点上第一步要读的页？

`scripts/bench/hotset/hotset.sh` 做以下事情：

- **节点 A：** 源沙箱运行 `hot.py`，它持有 `HOT_MIB` 大小的内存，每一步读"某个阶段的区域（1/8 的页）+ 2% 的随机页"。依次得到：
  - S1：源沙箱的快照；
  - S2：从 S1 launch 出 L，写 1% 后的快照；
  - S3：L 再写 1%、读一遍工作集之后的快照。
- **节点 B：** 缓存为空。launch S3 得到 K，跑两步读取阶段 1 的工作集；等后台拉取全部完成，再对 K 打快照 S3b，S3b 的热集就是 K 实际读过的页。
- **4 种模式：**
  - `hot`：L 在 S3 前读的是阶段 1，热集是新的；
  - `stale`：L 读的是阶段 0，热集过时了。这模拟"只在模板上记录一次工作集"的做法；
  - `nohot`：节点 B 上设 `dump_lazy_hotset = false`；
  - `eager`：不用懒加载，节点 B 先把整条链解包。

`hotset_report.py` 会输出表格：

- **召回** = S3 的热集里有、K 也读了的页 ÷ K 读过的页；
- **精度** = 同样的交集 ÷ S3 热集的页。

判定标准（供 Claude 用）：hot 模式下召回 ≥ 80%、精度 ≥ 50%。另外看 hot 和 stale、nohot 在第一步耗时和 demand 字节上的差距。

## 命令

```bash
C=yzd-aenv-ct-dev
docker exec -u 0 $C bash /state/aenv-ct-root-setup.sh
docker exec $C grep -c -a dump_lazy_hotset /target/release/server     # 必须 ≥ 1
docker exec $C ls /src/scripts/bench/hotset/                           # hot.py hotset.sh hotset_report.py
```

python:3.12 镜像必须已经预热。如果 `/state/bench/week1/warm` 下没有它的成功记录，先跑：

```bash
docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C \
  bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/warm E0 CT-share-u 1 -- --image docker.io/library/python:3.12'
```

**1. 冒烟测试**（256 MiB，只跑 hot 模式；必须没有 FAIL）：

```bash
docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=256 $C \
  bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/week1/V4/smoke hot'
docker exec -u 0 $C python3 /src/scripts/bench/hotset/hotset_report.py /state/bench/week1/V4/smoke
```

**2. 正式运行：** 1 GiB，4 种模式，延迟 20 ms，约 1 小时：

```bash
docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=1024 -e HOT_DELAY_MS=20 $C \
  bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/week1/V4/d20 "hot stale nohot eager"'
docker exec -u 0 $C python3 /src/scripts/bench/hotset/hotset_report.py /state/bench/week1/V4/d20
```

**3. 延迟改成 2 ms 再跑一遍。** eager 模式和延迟无关，可以不跑：

```bash
docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=1024 -e HOT_DELAY_MS=2 $C \
  bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/week1/V4/d2 "hot stale nohot"'
docker exec -u 0 $C python3 /src/scripts/bench/hotset/hotset_report.py /state/bench/week1/V4/d2
```

**4.（可选）重复第 2 步一次**，输出到 `/state/bench/week1/V4/d20-r2`，用来看波动。

## 要整理什么

- **表格：** 每次运行 `hotset_report.py` 的输出，原样贴进文档。各列含义：
  - S3 热集大小；
  - launch 到就绪的时间；
  - 就绪前拉取的字节数；
  - 第 1 步耗时：盒内读取用时，和包含 exec 在内的墙钟时间；
  - 第 2 步耗时；
  - demand 和 prefetch 的字节数；
  - 召回和精度。
- **检查：** 脚本输出里的每一行 PASS 和 FAIL，失败要写明模式和是哪一步。
- **核对 report 的数据来源。** report 是按快照 id，到 repository 里去找 manifest 的；找不到时，会按修改时间取最新的两个。打开 `/state/hotset-iso.*/<mode>/repository`，确认它实际用到的是 S3 和 S3b 的 manifest：快照 id 记在 `results.jsonl` 的 `s3` 和 `s3b` 字段里。如果对不上，写进"发现的问题"。
- **原始日志：** 节点 A 和 B 的 server.log 已经复制到输出目录下的 `<mode>-a.log` 和 `<mode>-b.log`。另外摘出以下几行：
  - `hot set recorded`
  - `lazy dump level served`
  - `lazy dump level fetched`（带 `demand_bytes`、`prefetch_bytes`、`elapsed_ms`）
  - `container ready`（带 `lazy_fetched_bytes`）
- **清理：** 数据整理完后，删除脚本打印出来的 `/state/hotset-iso.XXXXXX` 目录，并在文档里记一笔。

## 交付

1. 填好 `V4-hotset.md`，"结论"留空。
2. 在 `atc-todo.md` 里把 V4 标成 `[~]`。
3. 在对话里给出各次运行的表格、失败的检查、发现的问题和数据目录。
