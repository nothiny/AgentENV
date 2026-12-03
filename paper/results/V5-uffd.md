# V5 CT-uffd 可行性

> 状态：进行中（特性检查完成，待实测）　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

在非特权 + userns 下 CRIU lazy-pages 能否运行；不能则按 atc-plan.md D8 的方案测量。

## 方法与命令

## 环境

（机器、git sha、CRIU sha、数据目录）

## 结果

2026-12-03，yzd_106，dev 容器（非特权，seccomp unconfined），内核 6.8.0-138：

- 在容器里以 root 运行 `criu check --feature uffd` 和 `--feature uffd-noncoop`：都支持。
- `vm.unprivileged_userfaultfd = 0`。
- 补丁后的 CRIU 源码没有用 `UFFD_USER_MODE_ONLY`（`criu/uffd.c` 和 `criu/kerndat.c` 中都找不到）。
- 在 `unshare -Ur` 里跑 `criu check`：kerndat 初始化时挂载失败（EPERM），没有得出结论。

## 结论

预计在 userns 沙箱里不可用：userfaultfd 由被恢复的进程创建，而它在初始 user namespace 里没有 `CAP_SYS_PTRACE`。还需要在新机器上实测确认。

