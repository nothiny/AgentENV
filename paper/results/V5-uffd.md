# V5 CT-uffd 可行性

> 状态：进行中（yzd_106 探针已测，待新机器实测与下结论）　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

在非特权 + userns 下 CRIU lazy-pages 能否运行；不能则按 atc-plan.md D8 的方案测量。

## 方法与命令

（详见下方各机器分节。）

## 环境

（详见下方各机器分节。）

## 结果

2026-12-03，yzd_106，dev 容器（非特权，seccomp unconfined），内核 6.8.0-138：

- 在容器里以 root 运行 `criu check --feature uffd` 和 `--feature uffd-noncoop`：都支持。
- `vm.unprivileged_userfaultfd = 0`。
- 补丁后的 CRIU 源码没有用 `UFFD_USER_MODE_ONLY`（`criu/uffd.c` 和 `criu/kerndat.c` 中都找不到）。
- 在 `unshare -Ur` 里跑 `criu check`：kerndat 初始化时挂载失败（EPERM），没有得出结论。

## yzd_106

### 环境

- **宿主机 / 容器**：`yzd_106`（`sigma106`） / `yzd-aenv-ct-dev`
- **AgentENV-ct HEAD**：`1dbd5cc33ea8a60b2366c39f469e514b00a038bf`
- **CRIU sha256**：`5a2e6745b6c2ad2528cfc71a6dcb3d66367f37f372aa833765b546ca95fc3098`（`/var/tmp/i_yinzida/aenv-ct/state/criu-shared/criu`）
- **内核版本**：`6.8.0-138-generic`
- **uptime**：`16:02:16 up 68 days,  7:15, 10 users,  load average: 8.25, 8.57, 9.59`
- **探针二进制**：容器 `/state/bench/week1/V5/uffdprobe`（宿主机 `/var/tmp/i_yinzida/aenv-ct/state/bench/week1/V5/uffdprobe`）

### 汇总表

| 运行方式 | `plain` | `user-mode-only` | `vm.unprivileged_userfaultfd` |
|---|---|---|---|
| `docker exec -u 0 $C uffdprobe`（容器内 root，无新 userns） | `ok (features 0x1ffff)` | `ok (features 0x1ffff)` | `0` |
| `docker exec -u 0 $C unshare -Ur uffdprobe`（新建 userns） | `Operation not permitted` | `ok (features 0x1ffff)` | `0` |
| `docker exec -u developer $C uffdprobe`（非 root，无新 userns） | `Operation not permitted` | `ok (features 0x1ffff)` | `0` |
| `docker exec -u developer $C unshare -Ur uffdprobe`（非 root + 新建 userns） | `Operation not permitted` | `ok (features 0x1ffff)` | `0` |

### 命令与原始输出

```bash
C=yzd-aenv-ct-dev
docker exec -u 0 $C mkdir -p /state/bench/week1/V5
docker exec -u 0 $C gcc -O2 -Wall -o /state/bench/week1/V5/uffdprobe /src/scripts/bench/uffd/uffdprobe.c
# （编译 0 warning，exit 0）

uname -r
# 6.8.0-138-generic

# 1. 容器内的 root（不新建 user namespace）
docker exec -u 0 $C /state/bench/week1/V5/uffdprobe
# plain           ok (features 0x1ffff)
# user-mode-only  ok (features 0x1ffff)
# vm.unprivileged_userfaultfd = 0

# 2. 新建一个 user namespace，模拟沙箱进程
docker exec -u 0 $C unshare -Ur /state/bench/week1/V5/uffdprobe
# plain           Operation not permitted
# user-mode-only  ok (features 0x1ffff)
# vm.unprivileged_userfaultfd = 0

# 3. 非 root 用户
docker exec -u developer $C /state/bench/week1/V5/uffdprobe
# plain           Operation not permitted
# user-mode-only  ok (features 0x1ffff)
# vm.unprivileged_userfaultfd = 0

docker exec -u developer $C unshare -Ur /state/bench/week1/V5/uffdprobe
# plain           Operation not permitted
# user-mode-only  ok (features 0x1ffff)
# vm.unprivileged_userfaultfd = 0

# 4. CRIU 自己的特性检查
docker exec -u 0 $C /state/criu-shared/criu check --feature uffd
# uffd is supported   (rc=0)

docker exec -u 0 $C /state/criu-shared/criu check --feature uffd-noncoop
# uffd-noncoop is supported   (rc=0)

docker exec -u 0 $C /state/criu-shared/criu check --feature lazy_pages 2>&1 | tail -2
# Error (criu/cr-check.c:1883): Unknown feature lazy_pages

# 5. CRIU 源码里有没有用到 UFFD_USER_MODE_ONLY
grep -rn "USER_MODE_ONLY" /var/tmp/i_yinzida/aenv-ct/state/criu-fix/criu/criu/ | head
# （无输出，无匹配）
```

## 结论

**判定（yzd_106）：** 在我们的部署约束下（沙箱进程在 user namespace 里、不放宽 sysctl、不给特权），**CT-uffd 不可用**。这一点可以直接写进论文。

- 一旦进入新建的 user namespace，或者以非 root 运行，不带标志的 userfaultfd 都会返回 EPERM，只有 `UFFD_USER_MODE_ONLY` 能成功（此时 `vm.unprivileged_userfaultfd=0`）。
- CRIU 的 lazy-pages 必须处理内核态的缺页（比如 `read(2)` 读进一个还没拉来的页），所以不能用 user-mode-only。CRIU 源码里也确实没有用到它。
- `lazy_pages` 不是 `criu check` 认识的特性名，是 prompt 写错了；`uffd` 和 `uffd-noncoop` 都支持。

**建议：** 不做 D8 的定量对比，论文里用 V5 的这组事实做定性论证。新机器上把 sysctl 设为 1 的那项测试，只能作为"放宽安全约束后"的参照，可以不做。
