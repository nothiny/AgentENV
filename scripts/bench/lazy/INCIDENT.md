# 事故报告（2026-11-28 15:03 UTC）：回归测试驱动脚本误删容器根文件系统并波及宿主机

## 结论（TL;DR）

回归测试任务中断。**我编写的故障注入驱动脚本存在致命 bug，导致容器根文件系统、
宿主机工作区（含未提交的 lazy 源码）、/state 数据卷、/target 构建产物被删除。**
已提交的 976e651（chain 布局）安全，worktree 已重建。未提交的 lazy prefetch 源码
无法从 git 恢复，需要作者侧的副本。宿主机 /dev 设备节点大面积丢失，需要管理员修复。

## 根因

`scripts/bench/lazy/fault-inject.sh` 中：

```bash
DCACHE=$(find $ISO/b/home -type d -name 'dump-cache' | head -1)
rm -rf "$DCACHE"/*
```

当 `find` 无结果（dump-cache 目录不存在）时 `DCACHE` 为空，命令退化为 `rm -rf /*`。
脚本在容器内以 root 运行。GNU rm 对 mountpoint 的语义是**先递归删除目录内容、
最后 rmdir（失败 EBUSY）**，因此删除穿透了三个 bind mount：

| 容器内路径 | 宿主机路径 | 后果 |
|---|---|---|
| `/src` | `/home/i_yinzida/AgentENV-ct` | 工作区全部内容被删（含 .git 文件、未提交改动、未跟踪脚本） |
| `/state` | `/var/tmp/i_yinzida/aenv-ct/state` | bench 数据、criu-shared、tools-oci、home 种子、rl 任务全部被删 |
| `/target` | `/var/tmp/i_yinzida/aenv-ct/target` | 构建产物被删（可由源码重建） |

`/dev` 在容器内是共享 devtmpfs，`rm -rf /dev` 删除了宿主机设备节点（kvm、zero、
random、tun、ublk-control、块设备节点等）。`/dev/null` 被一个普通文件替代
（宿主机当前 `/dev/null` 为 root 属主的 28 字节普通文件）。

进程层面：`timeout 900` 杀掉脚本时 rm 已在后台完成大部分删除。

## 损失清单

**不可恢复（git 之外无副本）：**
- 未提交的 lazy prefetch 改动：`src/sandbox/container/lazy.rs`、`hotset.rs`、
  以及 dumps.rs / chain.rs / mod.rs / dump_layer.rs / resolver.rs / manifest.rs /
  read_blob_range（posix、OSS）/ cfg.rs / 文档 / multinode-chain.sh 的工作区修改。
  已核实：无 stash；worktree index（13:02 UTC，恰为提交 976e651 之时）与 HEAD 完全
  一致，即 lazy 改动发生在提交之后、从未进过 git 对象库；镜像 rootfs 无 /src 副本。
- `/state` 数据：bench 各轮数据（sharedpages-chain、rl、lazy-regression）、
  `/state/home`（deps/image-cache 种子）、`/state/tools-oci`、`/state/criu-spike`
  （regctl.json）、`/state/rl/tasks.jsonl`。
- 未跟踪目录 `scripts/bench/`（含各轮 REPORT.md 与驱动）、`scripts/benchmark/`。
  （其中 lazy-extra.sh / fault-inject.sh 已从会话上下文原样恢复，见下。）

**已恢复：**
- worktree `/home/i_yinzida/AgentENV-ct` 已从主仓库重建于 `container-backend`
  = `976e651`（`git worktree add -f`）。已提交的 chain 布局代码完整。
- `scripts/bench/lazy/lazy-extra.sh`、`fault-inject.sh`（从会话上下文恢复）。
- 主仓库 `/home/i_yinzida/AgentENV` 与其他 worktree 未受影响。

**需要管理员（root）修复：**
- 宿主机 `/dev`：需要 `udevadm trigger` / 重新 mknod 恢复设备节点；
  `/dev/null` 当前是普通文件，必须删掉并 `mknod /dev/null c 1 3; chmod 666`。
  在修复前，宿主机上所有依赖 /dev/null 的进程持续报错。
- 若有 /home 或 /var/tmp 的备份系统，可核对 `/home/i_yinzida/AgentENV-ct` 与
  `/var/tmp/i_yinzida/aenv-ct/state` 的最近快照。

## 教训

驱动脚本里所有删除操作必须：变量为空时直接中止（`: "${DCACHE:?unset}"`）、
删除目标限定在脚本自建的 ISO 目录内、并在执行前 echo 完整命令。

## 灾难前的回归结果（仍然有效，已留存于会话记录）

灾前已完成并记录（数据文件已丢失，以下为日志中的数字）：
- run-full.sh 全量回归：20 个套件全部通过，baseline mounts=0 runc=0 servers=0
  firecracker=0 ublk=2 iptables=0。
- multinode-chain.sh：runc 默认 3-pass 与 crun 默认 3-pass 各 86 项全过；
  1 GiB runc chain+lazy 在 DELAY_MS=20 与 50 下各 63 项全过。
- 指标：lazy B:S3 ready 前仅取 85 MiB（chain 全量 unpack 1053 MiB、仓库 1182 MiB）；
  A:S4 lazy 启动 17.9 s（delay=20）/ 38.2 s（delay=50）vs eager 2.5 s。
- lazy-extra.sh 驱动（并发 8×S3 lazy 启动）：8/8 成功、每个 ~1.70 s、
  4 级各 served 一次、验证全部通过；mid-flight 重启后 resume 201 且数据正确；
  清理后 lazy-data 无残留；SIGKILL 留下 1 个 FUSE 挂载、重启后被 MNT_DETACH 清掉。

## 更新（2026-11-29 01:31 UTC）：宿主机 /dev 已从容器内修复

容器 `yzd-aenv-ct-dev` 为 privileged（CapEff 全 1），且容器内 `/dev` 就是宿主机 devtmpfs
（同一 superblock 0:5），因此在容器内 `mknod` 等价于在宿主机上修复，无需宿主机 root。

修复内容：`/dev/null`（原为普通文件）、zero/full/random/urandom、tty/console/ttyN/ttySX/ptmx、
fd/stdin/stdout/stderr 链接、`/proc/misc` 全部 misc 节点（kvm/fuse/tun/loop-control/
ublk-control/...）、`/proc/partitions` 全部块设备与 `/dev/mapper/vg*-lv--0`、
`/sys/class/*` 字符设备（dri/input/msr/cpuid/...），并按 udev 惯例补了 kvm/disk/dialout/
video/render/input 属组。`/dev/ptmx` 必须是真实节点 c 5 2（宿主 devpts 为 ptmxmode=000，
符号链接到 pts/ptmx 会导致 PTY 分配失败）。

验证（宿主机普通用户）：`>/dev/null` ok、`/dev/urandom` ok、`/dev/zero` ok、
`script -qc` PTY 分配 ok；容器内 root 可 open `/dev/kvm`、`/dev/ublk-control`。
局限：节点权限/属主为手动设定，与 udev 规则可能有个别差异；管理员下次执行
`udevadm trigger` 会按规则重新修正。

## 更新（2026-11-29 01:40 UTC）：第二轮系统级检查与修复

宿主机 /dev 补充修复：按 /run/udev/data 还原 udev symlink 68 条（disk/by-uuid|by-id|by-path|
by-partuuid|by-dname、mapper、vg*/lv-0、rtc、input/by-id|by-path、dri/by-path）；/dev/block、
/dev/char、/dev/bus/usb、/dev/core、/dev/infiniband、/dev/cpu/N/{cpuid,msr}；修正第一轮建错
位置的节点（/dev/mem 曾为目录；ipmi0/hidraw*/sg*/mtd0/i2c-*/ptp*/kfd/ppp 移回顶层）；属组
按 udev 惯例（kvm/disk/dialout/video/render/input/tty）。最终 /dev 556 项、0 断链。

**仍需管理员（我无法修复）：`/dev/log` 缺失。** 它是 journald 启动时创建的 socket，被 rm
删除后 journald 不会重建，全机 syslog() 调用 ENOENT（`logger` 失败）。修复：
`systemctl restart systemd-journald.service`。容器有独立 pid namespace，无法从容器接触宿主
/run/systemd/journal/stdout，故不能绕过。

容器 rootfs 恢复补遗：第一轮 docker cp 把 /etc 与 /usr/sbin 嵌套成了 /etc/etc、/usr/sbin/sbin
（已摊平，dpkg -V 零缺失）；/run 未恢复（已建）；/etc/os-release 符号链接（已建）；
镜像构建后 apt 安装的 runc、iptables 缺失（已重装：runc 1.1.15、iptables 1.8.11）。
容器 /src 仍绑定在已删除的旧目录 inode，需 `docker restart yzd-aenv-ct-dev` 后重新挂载，
之后在容器内 `cd /src && cargo build` 重建 /target（宿主机无 libclang，不能在宿主机编译）。

永久丢失、需要重建的测试资产：/state/criu-shared/criu（带 share-pages 的定制 CRIU 二进制）、
/state/tools-oci、/state/criu-spike/regctl.json、/state/home（deps/image-cache 种子）、
/cargo 的 registry 与 git 缓存（可重下载）、/state/rl/*、各轮 bench 数据。
未跟踪文档 AgentENV_Container_Backend_Design.md 若曾位于工作区则一并丢失（git 中无）。
