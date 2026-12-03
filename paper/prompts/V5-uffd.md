你在为一篇 ATC 论文跑验证实验 **V5 CT-uffd 可行性**：CRIU 的 lazy-pages（基于 userfaultfd）能不能在我们的部署条件下工作。我们的部署条件是：沙箱在 user namespace 里，宿主机不放宽 sysctl。你的任务是跑测试、记录事实；**不要下结论**。

这个 prompt 分两部分：A 在 yzd_106 上跑，B 在新机器上跑（新机器部署好以后）。

## 背景

`criu restore --lazy-pages` 的做法是：由被恢复的进程自己创建 userfaultfd，再交给 lazy-pages 守护进程。我们的沙箱进程在自己的 user namespace 里，在宿主机初始 user namespace 中没有 `CAP_SYS_PTRACE`。这种情况下能不能建 userfaultfd，取决于两点：

- `vm.unprivileged_userfaultfd` 的取值；
- 是否带 `UFFD_USER_MODE_ONLY`（5.11 之后的内核才有）。

CRIU 不带这个标志，因为它还要处理内核态的缺页，比如 `read(2)` 读进一个懒加载页的情况。

探针 `scripts/bench/uffd/uffdprobe.c` 会尝试两种方式（不带标志、带 user-mode-only），并打印 sysctl 的值。

## A. yzd_106

**规矩：**

- 共享宿主机，没有 sudo，**不能改 sysctl**。不要用 `--privileged`，不要碰宿主机 `/dev`。
- dev 容器是 `yzd-aenv-ct-dev`，路径对应：宿主机 `/home/i_yinzida/AgentENV-ct` = 容器 `/src`，宿主机 `/var/tmp/i_yinzida/aenv-ct/state` = 容器 `/state`。
- 不改 `/src`，不 commit，不 push。
- 这部分不起 server，可以和别的测试并行。

**结果文档：**

```bash
cd /home/i_yinzida/AgentENV-ct && git fetch -q private atc
[ -d /home/i_yinzida/atc-paper ] || git worktree add --detach /home/i_yinzida/atc-paper private/atc
```

写入 `/home/i_yinzida/atc-paper/paper/results/V5-uffd.md`，新增一节"yzd_106"。"结论"留空。在 `atc-todo.md` 里把 V5 标成 `[~]`。

**命令：**

```bash
C=yzd-aenv-ct-dev
mkdir -p /var/tmp/i_yinzida/aenv-ct/state/bench/week1/V5
docker exec -u 0 $C gcc -O2 -Wall -o /state/bench/week1/V5/uffdprobe /src/scripts/bench/uffd/uffdprobe.c
uname -r
# 1. 容器内的 root（不新建 user namespace）
docker exec -u 0 $C /state/bench/week1/V5/uffdprobe
# 2. 新建一个 user namespace，模拟沙箱进程
docker exec -u 0 $C unshare -Ur /state/bench/week1/V5/uffdprobe
# 3. 非 root 用户
docker exec -u developer $C /state/bench/week1/V5/uffdprobe
docker exec -u developer $C unshare -Ur /state/bench/week1/V5/uffdprobe
# 4. CRIU 自己的特性检查
docker exec -u 0 $C /state/criu-shared/criu check --feature uffd
docker exec -u 0 $C /state/criu-shared/criu check --feature uffd-noncoop
docker exec -u 0 $C /state/criu-shared/criu check --feature lazy_pages 2>&1 | tail -2
# 5. CRIU 源码里有没有用到 UFFD_USER_MODE_ONLY
grep -rn "USER_MODE_ONLY" /var/tmp/i_yinzida/aenv-ct/state/criu-fix/criu/criu/ | head
```

**要整理的：** 一张表，行是上面每种运行方式，列是 `plain` 的结果、`user-mode-only` 的结果，以及 sysctl 的值。每条命令的原始输出都要贴上。`check --feature` 认不出的特性名，如实记录即可。

## B. 新机器（M0 部署完成后）

新机器上有 root，可以临时改 sysctl。**改完必须恢复原值**，并在文档里记录原值和恢复动作。

```bash
# 在新机器的 dev 容器里编译探针（容器名、路径按 M0 的实际情况替换）
docker exec -u 0 $C gcc -O2 -Wall -o /state/bench/week1/V5/uffdprobe /src/scripts/bench/uffd/uffdprobe.c
ORIG=$(cat /proc/sys/vm/unprivileged_userfaultfd); echo "original=$ORIG"
docker exec -u 0 $C /state/bench/week1/V5/uffdprobe
docker exec -u 0 $C unshare -Ur /state/bench/week1/V5/uffdprobe
# 临时打开非特权 userfaultfd，再测一次
sudo sysctl -w vm.unprivileged_userfaultfd=1
docker exec -u 0 $C unshare -Ur /state/bench/week1/V5/uffdprobe
sudo sysctl -w vm.unprivileged_userfaultfd=$ORIG     # 恢复原值
cat /proc/sys/vm/unprivileged_userfaultfd
```

在文档里新增一节"新机器"，写同样格式的表，外加内核版本和 sysctl 的原值。

**不要**自己尝试把 lazy-pages 接进 server（那是开发任务 D8）。

## 交付

1. 填好 `V5-uffd.md` 对应的一节，"结论"留空。
2. 在 `atc-todo.md` 里把 V5 标成 `[~]`。
3. 在对话里贴出表格和原始输出。
