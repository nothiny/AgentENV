# E5 · 50 次 pause/resume

CT-share-u，1 GiB 工作集，每轮写 1%，同一 release server，新旧 CRIU 各一轮。两版 exit-status 均为 0，各 52/52 次恢复通过校验并保留了 restore 日志。统计和图排除 iteration 0–1 的 warmup。宿主机与容器收尾时 18000 均空闲，ublk 均为 0。

| CRIU | Resume 中位数 / p90（ms） | 首 10 / 末 10 均值（ms） | 链深范围 | 最后一次 store_mib |
| --- | ---: | ---: | ---: | ---: |
| 新 | 379.2 / 427.3 | 374.6 / 386.3 | 1–4 | 2,076.6 |
| 旧 | 941.3 / 1,330.0 | 898.4 / 914.1 | 1–8 | 3,148.6 |

- **旧 CRIU** 在链深每增 1 的 43 个相邻测量轮之间，resume 平均增加 **140.5 ms**，中位增量 147.9 ms，高于预期的约 110 ms。首次全量 dump 在第 **8** 次 pause（从 0 编号的 iteration 7），耗时 **2.487 s**、约 1,031 MiB。之后每隔 8 轮复现（iteration 15、23、31、39、47），全量 pause 峰值 2.487–3.147 s，后续部分峰值超过预期的 2.5 s。
- **新 CRIU** 无全量 dump，pause dump 11.8–14.2 MiB，最长 pause 1.028 s。日志记录 13 次后台合并，链深在 1–4 间循环。iteration 24 有一次 801 ms 的 resume，链深为 2。旧版也有一次额外 resume 峰值，iteration 37 为 2.466 s。按 restore 中各进程页计数汇总，新版 mapped / (mapped + read) 从 99.9950% 到 99.9947%，首末各 10 轮均约 99.99%。旧 CRIU 日志缺少 read 计数。
- **20 轮参考**（`/state/bench/perf-1201-final`）的新/旧 resume 中位数分别为 347–359 / 933–1,014 ms。本次旧版中位数在该范围内，p90 高于参考的 1,162–1,201 ms。新版中位数略高，p90 接近参考的 404–423 ms，dump 大小与参考接近。旧版首次 2.487 s 的全量 pause 与参考相符，后续尾延迟和部分尖峰更高。
- `store_mib` 是 pause 后该 sandbox artifacts 加整个实验私有 dump cache 的 apparent size，合用一次 `du -sb -c` 去重硬链接，未跟随符号链接。Release 构建以 developer 身份完成，Cargo 重新链接了 server，并复用了已是最新构建状态的 aenv 和 ublk daemon。保留冒烟和正式数据。

容器内产物为 `/state/bench/evo-2026-12-02/evolution.csv` 和 `/state/bench/evo-2026-12-02/evolution.png`。
