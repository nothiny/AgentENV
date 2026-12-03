# 容器后端复测记录

本轮原始数据位于 `/state/bench/8h-2026-12-02-r1614/`。以下相对路径均从此处起算。宿主机对应 `yzd_106:/var/tmp/i_yinzida/aenv-ct/state/bench/8h-2026-12-02-r1614/`。时间为 UTC+8。

## 环境与进度

- 2026-12-02 16:14:26，上一轮最后一个在途套件退出，外部基线为零。原始数据保留在 `/state/bench/8h-2026-12-02/`，其报告已另存于本轮的 `previous/`。
- 16:14:47 记录环境。分支为 `container-backend`，HEAD 为 `1363145ac8fcded17523912e2b1f6aad77cd2d46`，未跟踪目录为 `scripts/bench/` 和 `scripts/benchmark/`。可用磁盘 4.3 TiB，load average 为 15.09 / 24.67 / 44.78。内核、编译产物时间与 CRIU 的 SHA-256 见 `host-start.txt` 及各轮环境记录。新旧 CRIU 都报告 4.1.1。
- 阶段 A 于 16:14:48 开始。工作区与目标目录已有编译缓存。阶段 B 于 16:16:33 开始。本文随实测更新。
- 套件副本在私有挂载命名空间运行，工作目录及 CLI 凭据独立。C2b 的原始测试会覆盖并打开开发容器的设备节点，跳过该场景。review 副本跳过链接穿越复现，保留普通目录挂载和其他功能检查。上游测试文件逐次读取。

## A　构建与单元测试

| 检查 | 退出码 | 原始记录 |
| --- | ---: | --- |
| cargo build --workspace | 0 | A/workspace-build.log |
| cargo fmt --all --check | 0 | A/rustfmt.log，0 项差异 |
| cargo clippy --workspace --all-targets -- -D warnings | 0 | A/clippy.log，Cargo 另提示 proc-macro-error2 的未来兼容性 |
| agentenv lib，8 线程 | 0 | A/agentenv-lib.log，1180 通过，0 失败，7 忽略，6.22 s |
| uvm-ublk-daemon lib，8 线程 | 0 | A/ublk-lib.log，63 通过，0 失败，2.01 s |
| services 的 make fmt-check vet test | 0 / 0 | A/go.log、A/go-root.log，先后以 developer 和 root 执行 |
| debug bins 与 release server、CLI、ublk daemon | 0 / 0 | A/debug-bins.log、A/release-bins.log |

每项起止时间、负载和退出码见 `A/*.start`、`A/*.end`。启动和结束两次记录均为挂载 0、runc/crun 空、server 空、ublk 空、FUSE 0、匹配的 iptables 规则 0。见 `A/baseline-before.txt`、`A/baseline-after.txt`。此前列出的两个 volume lib 测试在这次完整运行中均通过。

## B　功能回归（已取得的记录）

新 CRIU + userns 的 isolation 完成 39/39 项。runc 的 snapshot、fork、pause、sharedpages 首次均退出 0。multinode-chain-runc 首次退出 0，内部 86 项通过，其中 lazy 路径出现一次去重后的合并失败告警，见 P2-001。C2 外部 HTTP 项首轮失败、三次重跑通过，见 P3-001。各套件和重试的退出码持续写入 `B/status.tsv`。
