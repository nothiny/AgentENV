# RL 轨迹回放 · sample-calc

CPU，release build，非特权 `yzd-aenv-ct-dev`，每个 profile 一轮。E11 采用禁用 Python 字节码后的同次复跑结果。内存在 E11 全组结束时、E12 每层结束时采样，表内取中位数。E13 launch 的 reset 统计排除前两次 warmup，cold 的统计纳入全部 3 次。E12 用 depth 3、branch 3、seed 5，完成的两个 profile 各在第三层回溯一次。表中 — 表示未触发或缺测。

| 指标 | FC | CT-runc-u | CT-share-u |
| --- | ---: | ---: | ---: |
| E11 G=8 首个动作 / 全组已开始（ms） | 188.9 / 320.6 | 527.7 / 911.0 | 576.5 / 1007.9 |
| E11 G=8 整组耗时（s）/ steps/s | 1.13 / 38.9 | 1.65 / 26.6 | 1.73 / 25.5 |
| E11 G=8 每个 rollout 的 PSS / private（MiB） | 45.2 / 38.1 | 5.8 / 4.9 | 5.8 / 4.8 |
| E11 G=16 首个动作 / 全组已开始（ms） | 143.8 / 209.2 | 578.9 / 1193.4 | 613.1 / 1181.2 |
| E11 G=16 整组耗时（s）/ steps/s | 1.24 / 70.8 | 2.05 / 42.9 | 2.08 / 42.4 |
| E11 G=16 每个 rollout 的 PSS / private（MiB） | 43.2 / 39.7 | 5.4 / 4.9 | 5.3 / 4.8 |
| E13 launch reset（中位数 / p90，ms） | 69.7 / 72.4 | 292.0 / 324.1 | 335.1 / 400.6 |
| E13 launch episodes/h | 5331.1 | 4339.5 | 3451.7 |
| E13 cold reset（中位数 / p90，ms） | 537.0 / 5460.7 | 281.5 / 2511.7 | 303.2 / 2752.3 |
| E13 cold episodes/h | 1164.4 | 2107.3 | 1921.6 |
| E12 第 1 层 pause / fork / snapshot（ms） | — / 144.8 / 222.7 | — / 863.0 / 303.5 | — |
| E12 第 1 层 store（MiB） | 1791.8 | 1648.3 | — |
| E12 第 1 层 活跃节点 PSS / private（MiB） | — | 6.9 / 5.0 | — |
| E12 第 2 层 pause / fork / snapshot（ms） | 134.9 / 124.0 / 202.7 | 436.2 / 774.7 / 316.6 | — |
| E12 第 2 层 store（MiB） | 1832.3 | 1648.3 | — |
| E12 第 2 层 活跃节点 PSS / private（MiB） | — | 7.0 / 5.5 | — |
| E12 第 3 层 pause / fork / snapshot（ms） | 145.4 / 119.0 / 189.7 | 430.4 / 786.0 / 422.6 | — |
| E12 第 3 层 store（MiB） | 1858.4 | 1648.4 | — |
| E12 第 3 层 活跃节点 PSS / private（MiB） | — | 6.3 / 5.6 | — |
| E12 第 3 层 resume（ms） | 94.8 | 394.4 | — |
| E11 checks | 24/24 | 24/24 | 24/24 |
| E13 checks | 0/0 | 0/0 | 0/0 |
| E12 checks | 7/7 | 7/7 | 0/1 |

## 校验与偏差

- **E11** 原始冒烟中，CT-share-u 第 2 条轨迹一次 reward 不一致，原样复跑后 4/4 通过。正式首跑 FC 24/24，两个容器 profile 各 18/24，失败均为第 2 条轨迹的 reward，逐步指纹一致。该轨迹先运行测试，再在同一秒内做等长源码改写，随后 Python 可能复用旧字节码。固定 mtime 的最小复现证实了这个行为。唯一的 RL 小修复是在 `sample-tasks.jsonl` 的 `sample-calc` 环境中设置 `PYTHONDONTWRITEBYTECODE=1`。三组同参数复跑各 24/24，G=16 整组约 1–2 秒，无需缩减。原始任务、修正任务、首跑 checks 和服务日志均保留。首跑为断言失败，未产生 Python 回溯。
- **E13** 每个 profile 的 20 次 launch 和 3 次 cold 全部采到，episode 回放的是小样第一条轨迹的 6 步。当前 E13 没有 oracle check，表中为 0/0。CT 的 cold 中位数略低于 launch，本轮 cold 只有 3 次，首次冷启动拉高了 p90。CT-share-u 冒烟的 round exit-status 为 0、21 个样本齐全。运行中更新驱动脚本导致外层 shell 在该轮完成后额外报了一次 `--tasks: command not found`，随后用原子替换更新驱动。
- **E12** FC 的 fork 子节点在现有内存探针中常缺少 sandbox ID 到 Firecracker work dir 的对应，三层分别只有 1/4、1/5、2/10 个节点读到非零 RSS。表内 FC 树内存标为缺测，原始 CSV 保留探针返回值。E11 FC 的 24 个 rollout 均读到非零 RSS。E12 表列的是 pause、fork、snapshot 的 API 耗时，CRIU 的冻结、dump 和 capture 样本也在 CSV 内。
- **下载** 仅使用 `docker.io/library/python:3.12` 的 Linux amd64 镜像，经现有 regctl 镜像源在实验私有缓存拉取。镜像 manifest 为 `sha256:44085b551578963fb7c40f6ed85800e374e9841ba873dfc7855ed2e7ba62fbff`，7 个压缩层合计 412,095,170 B（393.0 MiB），实际网络传输量未计量。按快速结果的要求搁置真实 SWE-bench 数据与镜像，没有等待确认的下载。

容器内 CSV 为 `/state/bench/rl-2026-12-02/rl.csv`，包含冒烟、首跑及复跑，`run` 和 `round_exit_status` 可区分各次结果。

CT-share-u 的正式 E12 在首次创建 sandbox 时停留在 OCI 镜像复制约 5 分 27 秒，尚未进入树回放。为优先交付快结果，记录 benchmark PID 后发送 SIGTERM，round exit-status 为 130，保留了 `server.log`、`checks.jsonl` 和停止记录。该轮没有回溯异常或性能样本，未再拉镜像重试。CT-share-u 的小树冒烟已完成，5/5 checks。

收尾时 server 已退出，宿主机和容器的 18000 均空闲，ublk 均回到 0，实验私有运行目录已清理。
