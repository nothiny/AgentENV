你在一台新的专用实验机上，为一篇 ATC 论文部署 AgentENV 容器后端的实验环境。这台机器上有 sudo。目标是让 yzd_106 上的所有 bench 和测试脚本在这里原样能跑，并且**容器内的路径和名字与 yzd_106 完全一致**，这样其他 prompt 不用改。你的任务是按步骤部署、记录每一步的事实和遇到的问题；**不要下结论**。

**捷径：** 第 1、3–8 步已经写成脚本 `scripts/bench/setup/setup.sh`（子命令 `check | container | deps | criu | build | smoke | manifest | all`，参数见脚本头部）。可以用它执行；但每一步的输出仍按下面的要求记录。若脚本和下面的步骤不一致，以下面为准，并把差异写进"问题"。

## 需要你（人）先准备的

| 项 | 说明 |
|---|---|
| 机器 | Linux 内核 ≥ 6.1（yzd_106 是 6.8），cgroup v2，x86_64，有 `/dev/kvm`（Firecracker 对照组需要）；建议 ≥ 64 核、≥ 256 GB 内存、本地 NVMe ≥ 1 TB |
| 独占 | 实验期间不跑别的负载 |
| GitHub | 能读私有仓库 `nothiny/agentenv-fork`（token 或 SSH key） |
| yzd_106 → 新机器 | 能 scp 或 rsync，或者经过你的笔记本中转 |

## 变量（按实际情况改）

```bash
SRC=$HOME/AgentENV-ct            # 代码
DATA=/data/aenv-ct               # 大数据目录，放在 NVMe 上
C=yzd-aenv-ct-dev                # 容器名，与 yzd_106 相同
```

## 1. 检查宿主机并记录

```bash
uname -a; lsb_release -a 2>/dev/null; lscpu | head -20; free -g; df -h $DATA 2>/dev/null || df -h /
stat -fc %T /sys/fs/cgroup                      # 必须是 cgroup2fs
ls -l /dev/kvm /dev/fuse /dev/net/tun
sudo modprobe ublk_drv fuse tun; lsmod | grep -E 'ublk|fuse|kvm'
grep -E 'ublk|blkext' /proc/devices             # 记下 ublk-char 的主设备号，第 3 步要用
cat /proc/sys/vm/unprivileged_userfaultfd
cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null
docker version --format '{{.Server.Version}}'
which perf || sudo apt-get install -y linux-tools-$(uname -r) linux-tools-common   # V3 定位要用
```

把输出整理进结果文档 `paper/results/machine.md`。

**可选：** 把 CPU 频率策略设成 `performance`（`sudo cpupower frequency-set -g performance`）。记录原值。

## 2. 代码

```bash
git clone https://github.com/nothiny/agentenv-fork.git $SRC
cd $SRC && git checkout atc && git log --oneline -3
ls scripts/benchmark/aenvbench/zoo.py scripts/bench/hotset/hotset.sh scripts/bench/uffd/uffdprobe.c
```

`atc` 分支包含：

- 代码，与 `container-backend` 相同；
- bench 脚本（`scripts/benchmark`、`scripts/bench`）；
- 论文文档（`paper/`）。

## 3. dev 镜像和容器

**镜像：从 yzd_106 导出。** 它的基础镜像 `agentenv-dev:local` 不在仓库里，没法在新机器上重新构建。

```bash
# 在 yzd_106 上（普通用户就能做）：
docker save yzd-aenv-ct-dev:np | zstd -T0 > /var/tmp/i_yinzida/yzd-aenv-ct-dev-np.tar.zst
# 拷到新机器以后：
zstd -dc yzd-aenv-ct-dev-np.tar.zst | docker load
```

镜像里的 developer 用户是 uid 1052、gid 1058，所以数据目录要归这个 uid 所有：

```bash
sudo mkdir -p $DATA/{target,cargo,state}
sudo chown -R 1052:1058 $SRC $DATA
```

**启动容器**，参数和 yzd_106 一样：非特权，只放行需要的设备。`c 503:*` 要换成第 1 步查到的 ublk-char 主设备号。

```bash
UBLK_MAJOR=503   # 改成 /proc/devices 里 ublk-char 的主设备号
docker run -d --name $C --init --user 1052:1058 --cgroupns private \
  --cap-add SYS_ADMIN --cap-add NET_ADMIN --cap-add SYS_PTRACE \
  --cap-add CHECKPOINT_RESTORE --cap-add SYS_RESOURCE --cap-add IPC_LOCK \
  --cap-add SYS_NICE --cap-add DAC_READ_SEARCH \
  --security-opt seccomp=unconfined --security-opt apparmor=unconfined \
  --security-opt systempaths=unconfined --security-opt label=disable \
  --device-cgroup-rule 'c 10:262 rwm' --device-cgroup-rule "c $UBLK_MAJOR:* rwm" \
  --device-cgroup-rule 'b 259:* rwm' --device-cgroup-rule 'c 10:229 rwm' \
  --device-cgroup-rule 'c 10:232 rwm' --device-cgroup-rule 'c 10:200 rwm' \
  --device-cgroup-rule 'c 10:257 rwm' \
  -v /dev:/dev:ro --tmpfs /dev/shm:rw,nosuid,nodev,size=64m \
  -v $SRC:/src -v $DATA/target:/target -v $DATA/cargo:/cargo -v $DATA/state:/state \
  -e HOME=/home/developer -e AENV_HOME_PATH=/state/home -e AENV_RUNTIME_PATH=/run/yzd-aenv-ct \
  yzd-aenv-ct-dev:np sleep infinity
```

## 4. 从 yzd_106 拷贝依赖（约 250 MB）

需要拷的东西：

- `state/home/deps`：firecracker、kernel、overlaybd、regctl、tools；
- `state/criu-spike/regctl.json`：镜像仓库镜像站的配置，里面可能有凭据字段，**不要贴进任何文档**；
- 两个脚本：`aenv-ct-root-setup.sh`、`run-full.sh`。

```bash
Y=yzd_106:/var/tmp/i_yinzida/aenv-ct/state
mkdir -p $DATA/state/home $DATA/state/criu-spike
rsync -a $Y/home/deps/ $DATA/state/home/deps/
rsync -a $Y/criu-spike/regctl.json $DATA/state/criu-spike/
rsync -a $Y/aenv-ct-root-setup.sh $Y/run-full.sh $DATA/state/
sudo chown -R 1052:1058 $DATA/state
```

`run-full.sh` 里写死了 yzd_106 的宿主机路径（`/var/tmp/i_yinzida/...`）。如果要在新机器上跑回归套件，复制一份，把路径改成 `$DATA`。**不要修改仓库里的文件。**

## 5. 编译 CRIU（带 patch 0001–0005）

```bash
cd $SRC && bash images/criu/build.sh $DATA/state/criu-shared      # 在一次性的 Debian 容器里编译
ls -l $DATA/state/criu-shared/criu && sha256sum $DATA/state/criu-shared/criu
```

## 6. 编译 server 和 CLI（以 developer 身份，不能用 root）

```bash
docker exec -u 0 $C bash /state/aenv-ct-root-setup.sh
docker exec -u developer $C bash -c 'cd /src && cargo build --release -p agentenv --bin server --bin aenv'
docker exec $C ls -l /target/release/server /target/release/aenv
docker exec $C grep -c -a dump_lazy_hotset /target/release/server     # 必须 ≥ 1
```

如果 `--bin aenv` 不属于 `agentenv` 这个包，用 `cargo build --release --bin aenv` 单独编，并记下实际用的命令。

## 7. 冒烟测试

每一步都必须 0 个失败检查，所有 round 的 `exit-status` 都是 0：

```bash
B="docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv $C bash -c"
for img in docker.io/library/ubuntu:22.04 docker.io/library/python:3.12 docker.io/library/golang:1.22; do
  $B "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/warm E0 CT-share-u 1 -- --image $img"
done
$B 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/m0/E1 E1 CT-share-u,CT-runc-u,FC 1 -- --samples 10'
$B 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/m0/E3 E3 CT-share-u,CT-runc-u,FC 1 -- --mib 256 --levels 1,8'
$B 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/m0/E4 E4 CT-share-u,FC 1 -- --mib 256 --levels 1,4'
$B 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/m0/E5 E5 CT-share-u 1 -- --mib 256 --samples 5'
$B 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/m0/E18 E18 CT-share-u 1 -- --mib 128 --samples 2'
docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=256 $C \
  bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/m0/hotset hot'
```

**FC 失败时：** 先看 round 目录下的 `server.log`，常见原因是 `/dev/kvm` 权限，或者 ublk 主设备号不对。修宿主机或容器的配置，不要改代码。

**hotset 结束时**会打印 `state in /state/hotset-iso.XXXXXX`，确认没问题后删除这个目录。

## 8. 记录 manifest

在 `$SRC/paper/results/machine.md` 里填：

- 第 1 步的宿主机信息；
- `git -C $SRC rev-parse HEAD`；
- CRIU 的 sha256；
- `sha256sum` 输出的 `/target/release/server` 和 `/target/release/aenv` 的哈希；
- 镜像 id（`docker image inspect yzd-aenv-ct-dev:np --format '{{.Id}}'`）；
- 第 7 步每项的通过情况和数据目录；
- 遇到的问题和你做过的宿主机侧修改（每一条都要写，便于复现）。

"结论"留空。在 `paper/atc-todo.md` 第 4 节，把"setup.sh 部署"和"smoke"标成 `[~]`。

## 规矩

- 不要修改仓库里的代码和脚本；需要改的，写进"问题"。
- 宿主机配置改动（sysctl、模块、频率策略）必须记录**原值**。
- 不 commit，不 push。
- 只 kill 你自己启动的进程的 PID，不用 `pkill` 或 `killall`。
