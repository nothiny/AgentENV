你在 yzd_106 上为一篇 ATC 论文跑验证实验 **V3 并发恢复的趋势**（yzd_106 部分）。你的任务是跑测试、记录事实、发现问题；**不要下结论**。

yzd_106 负载很重，时延会受干扰，所以这里只看趋势。正式测量和定位在新机器上做（另一份 prompt）。

## 环境与规矩（必须遵守）

- yzd_106 是共享宿主机，别人的任务也在上面跑。
  - 没有 sudo。不要用 `--privileged`，不要碰宿主机 `/dev`，不要动 `yzd-aenv-ct-dev-privileged` 容器。
- dev 容器是 `yzd-aenv-ct-dev`，路径对应关系：
  - 宿主机 `/home/i_yinzida/AgentENV-ct` = 容器 `/src`；
  - 宿主机 `/var/tmp/i_yinzida/aenv-ct/state` = 容器 `/state`。
- 需要 root 的测试用 `docker exec -u 0`；cargo 只能用 `docker exec -u developer` 跑。
- **同一时间只能有一个 server（端口 18000），这项测试期间不要跑任何别的测试。** 开始前确认以下两条命令都输出 0：
  - `ss -ltn | grep -c ':18000 '`
  - `ps -u i_yinzida -o args | grep -c '[r]un.sh'`
- 禁止 `pkill`、`killall`、`docker * prune`，只能 kill 你自己记录下来的 PID。
- 只删除你自己创建的目录。
- 不改 `/src` 下的代码，不 commit，不 push。发现的问题写进"发现的问题"，不要自己修。临时脚本放在 `/state/bench/week1/tools/`。
- 长时间的命令用 `nohup … > LOG 2>&1 &` 放到后台，记下 PID，再轮询。
- **每组开始前先查内存：** `free -g` 的 available 必须 ≥ 200 GB，否则停下来报告。128 个 FC 实例可能各自占用约 1 GiB 的客户机内存。

## 结果文档

```bash
cd /home/i_yinzida/AgentENV-ct && git fetch -q private atc
[ -d /home/i_yinzida/atc-paper ] || git worktree add --detach /home/i_yinzida/atc-paper private/atc
```

写入 `/home/i_yinzida/atc-paper/paper/results/V3-concurrency.md`。新增一节 **"yzd_106（趋势）"**，在里面写：

- 方法与命令、环境（git sha、CRIU sha256、内核版本）；
- **每组开始时的 `uptime`**：宿主机负载必须记录；
- 结果表、数据目录、发现的问题。

"结论"一节留空。在 `atc-todo.md` 里把 V3 的 yzd_106 子项标成 `[~]`。

## 背景

E3 先打一个 1 GiB 工作集的快照 S0，再同时 launch N 个实例，每个实例都逐页校验内存。之前测到的情况：32 并发时我们比 Firecracker 慢（2.63 s 对 1.51 s）；把 `restore_concurrency` 从 8 调到 32 以后，总时间不变，单次恢复反而从 392 ms 涨到 734 ms。这说明有某个串行资源。

这次要看 N 继续增大时，总时间和单次恢复延迟怎么变化。

`BENCH_POOL_LOW=128` 会预先建好 128 个网络槽和 FC 进程，排除"网络槽现建"的干扰。FC 用同一个池，所以对比是公平的。

## 命令

```bash
C=yzd-aenv-ct-dev
docker exec -u 0 $C bash /state/aenv-ct-root-setup.sh
```

**组 1：扫描 N，CT-share-u 对比 FC，各 2 轮，约 1.5 小时。**

```bash
docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv \
  -e BENCH_POOL_LOW=128 $C \
  bash -c 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/V3/E3 E3 CT-share-u,FC 2 -- --mib 1024 --levels 1,8,32,64,128'
```

**组 2：扫描 `restore_concurrency`，只跑 CT-share-u，每个取值 1 轮。**

```bash
for rc in 8 32 128; do
  docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv \
    -e BENCH_POOL_LOW=128 $C \
    bash -c "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/V3/E3-rc$rc E3 CT-share-u 1 -- --mib 1024 --levels 32,64,128 --set restore_concurrency=$rc"
done
```

开始前先用 `grep -n "set" /src/scripts/benchmark/bench.py` 确认 `--set` 这个参数会被传进 server 的 `[container]` 配置。跑完之后，再核对每轮目录下的 `server.toml` 里确实有对应的 `restore_concurrency`。

## 要整理什么

**`samples.jsonl` 里的指标**（`n` 字段就是并发数 N）：

- `launch_all_ms`：N 个实例全部校验完；
- `launch_first_ms`：第一个实例校验完；
- `launch_http_ms`：每个实例的 launch 请求耗时；
- `restore_ms`：只有容器有；
- `pss_mib`：`state=after-verify` 时每个实例的值；
- `node_cgroup_mib`。

**表 1（组 1）：** 行是 N。列是 CT-share-u 和 FC 的：

- `launch_all_ms` 的中位数；
- `launch_http_ms` 的 p50 和 p90；
- CT-share-u 的 `restore_ms` 的 p50 和 p90；
- 每实例 PSS 的中位数。

最后加一列：两者 `launch_all_ms` 的比值（CT ÷ FC）。

**表 2（组 2）：** 行是 N，列是 `restore_concurrency` 取 8、32、128 时的 `launch_all_ms` 和 `restore_ms` 的 p50 和 p90。

**表 3：阶段拆解。** 从 CT-share-u、N=128 那一轮的 `server.log` 里，找出每个沙箱的 `container ready` 事件，列出它带的分阶段耗时字段，给出各字段的 p50 和 p90。可以参考 `/src/scripts/bench/8h/data.py` 是怎么生成 `launch-phases.csv` 的。目的是看 N 变大时，哪一段变长了。

**表 4：同时刻的宿主机状态（可选）。** N=128 组运行期间，每 2 秒采一次 `/proc/pressure/{cpu,io,memory}`，以及 `uptime` 的负载。

**检查：** `checks.jsonl` 里 `launch verifies` 有没有失败；如果有，写明是哪个配置、哪个 N、HTTP 状态码多少。

## 交付

1. 填好 `V3-concurrency.md` 的 yzd_106 一节，"结论"留空。
2. 在 `atc-todo.md` 里把 V3 的 yzd_106 子项标成 `[~]`。
3. 在对话里给出表格、宿主机负载、失败的检查、发现的问题和数据目录。
