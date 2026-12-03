你在新实验机上为一篇 ATC 论文跑验证实验 **V3 并发恢复瓶颈（正式测量与定位）**。机器已经按 `M0-new-machine-setup.md` 部署好。你的任务是跑测试、记录事实、定位时间花在哪里；**不要下结论**。

## 环境与规矩

- dev 容器 `yzd-aenv-ct-dev`，容器内路径和 yzd_106 相同（`/src`、`/state`、`/target`）。宿主机路径看 `paper/results/machine.md`。
- 实验期间机器上不能跑别的负载。每组开始前记录 `uptime` 和 `free -g`。
- 同一时间只能有一个 server（端口 18000）。
- 只 kill 你自己记录下来的 PID。
- 不改代码，不 commit，不 push。
- 这台机器上有 sudo。perf 和 `perf lock` 在宿主机上运行。任何宿主机配置的改动都要记录原值，用完恢复。

结果写进 `$SRC/paper/results/V3-concurrency.md`，新增一节"新机器（正式）"。"结论"留空。在 `atc-todo.md` 里把 V3 的两个新机器子项标成 `[~]`。

## 背景

E3 先打一个 1 GiB 工作集的快照，再同时 launch N 个实例，每个实例都逐页校验内存。

在 yzd_106 上：

- 32 并发时我们比 Firecracker 慢；
- 把 `restore_concurrency` 调大以后，总时间不变，单次恢复反而变长。

这说明有某个串行资源。候选：

- cgroup 的创建和删除；
- mount namespace 锁（`namespace_sem`）；
- runc 本身；
- CRIU 中某段全局路径；
- 网络槽。

`BENCH_POOL_LOW=128` 会预先建好网络槽和 FC 进程。

## 命令

```bash
C=yzd-aenv-ct-dev
B="docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv -e BENCH_POOL_LOW=128 $C bash -c"
docker exec -u 0 $C bash /state/aenv-ct-root-setup.sh
```

**组 1：扫描 N。** 三个配置各 3 轮：

```bash
$B 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/V3n/E3 E3 CT-share-u,CT-runc-u,FC 3 -- --mib 1024 --levels 1,8,32,64,128,256'
```

内存不够 256 并发就去掉 256，并记录原因。

**组 2：扫描 `restore_concurrency`。** 只跑 CT-share-u，每个取值 3 轮：

```bash
for rc in 8 32 128; do
  $B "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/V3n/E3-rc$rc E3 CT-share-u 3 -- --mib 1024 --levels 32,64,128 --set restore_concurrency=$rc"
done
```

每轮跑完核对 `server.toml` 里确实有 `restore_concurrency`。

**组 3：定位。** 单独跑 CT-share-u 的 N=128，`restore_concurrency=128`，1 轮。在 launch 期间于**宿主机**上采集：

```bash
$B 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/V3n/prof E3 CT-share-u 1 -- --mib 1024 --levels 128 --set restore_concurrency=128' &
# 等日志里出现开始 launch 128 个实例的迹象：观察 server.log 里 launch 相关的行开始密集出现，或者 tail 跟着看
sudo perf record -a -g -o /tmp/v3-perf.data -- sleep 20
sudo perf lock record -a -o /tmp/v3-lock.data -- sleep 20   # 和上一条分开，各跑一次（每次都重新跑组 3）
for i in $(seq 10); do date +%T; cat /proc/pressure/{cpu,io,memory}; sleep 2; done > /tmp/v3-psi.txt
sudo perf report -i /tmp/v3-perf.data --no-children --sort comm,sym --stdio | head -80 > /tmp/v3-perf.txt
sudo perf lock report -i /tmp/v3-lock.data | head -60 > /tmp/v3-lock.txt
```

`perf lock` 不可用时（内核没开 lockdep 或 lock 追踪点），改用：

```bash
sudo perf trace -s -a -- sleep 10
```

或者用 `offcputime`（bcc-tools）：

```bash
sudo offcputime -K 20
```

并记录实际用的是哪种方法。采集的文件拷进 `/state/bench/V3n/prof/`。

## 要整理什么

- **表 1：** 行是 N。列是三个配置的 `launch_all_ms` 中位数（3 轮）；`launch_http_ms` 的 p50 和 p90；CT 两个配置的 `restore_ms` 的 p50 和 p90；每实例 PSS 的中位数；最后是 CT-share-u 与 FC 的比值。
- **表 2：** 行是 N，列是 `restore_concurrency` 的各个取值，内容是 `launch_all_ms` 和 `restore_ms` 的 p50 和 p90。
- **表 3：** 拿 N=1、32、128 三档，从 `server.log` 的 `container ready` 事件里取出分阶段耗时字段，给出每个字段的 p50 和 p90。可以参考 `/src/scripts/bench/8h/data.py` 生成 `launch-phases.csv` 的方式。目标是看出哪一段随 N 增长。
- **定位：**
  - perf 里占比最高的 30 个符号，按 comm 分组（runc、criu、server、kworker 等）；
  - 等待时间最长的锁；
  - PSI 的数值。
  - **只列事实**，比如"`criu` 进程有 X% 的样本在 `down_write` / `namespace_sem`"，不要推断原因。
- **检查：** `checks.jsonl` 里所有失败的项。

## 交付

1. 填好 `V3-concurrency.md` 的新机器一节，"结论"留空。
2. 在对话里给出表格、定位数据的摘要、发现的问题和数据目录。
