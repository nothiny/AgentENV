# V3 32 并发以上的串行瓶颈

> 状态：未开始　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

N=1..128 恢复总时间与 FC 的交叉点；定位串行资源。

## 相关工作

| 工作 | 发现 | 对我们的用处 |
|---|---|---|
| [SOCK](https://usenix.org/conference/atc18/presentation/oakes)（ATC'18） | 高并发下 network namespace 和 mount namespace 有扩展性瓶颈；绕开后比 Docker 快 18 倍 | mount namespace 是我们的候选瓶颈。netns 由 warm pool 预建，可以用 `BENCH_POOL_LOW` 的对照来排除 |
| [RunD](https://www.usenix.org/system/files/atc22-li-zijun-rund.pdf)（ATC'22） | 高并发启动时 cgroup 创建是串行的；改用"预建 cgroup + rename"的池 | 对应候选瓶颈"cgroup 创建"，如果定位到这里，可以借鉴它的修法 |
| [Liu 等，安全容器网络启动](https://bohrium.dp.tech/paper/arxiv/59a02e68b161e8ad1a7b6df6) | RTNL mutex 和 spinlock 竞争；按阶段限流后，端到端启动时间缩短 18.8% | 与"调大 `restore_concurrency` 后单次变慢、总时间不变"一致：后面有共享锁 |
| [SEUSS](https://arxiv.org/pdf/1910.01558) | 每多一个并发创建，最短创建时间增加约 60 ms | 并发启动线性变慢的先例 |
| [σCRIU](https://dspace.mit.edu/handle/1721.1/164651)（MIT，2025） | 为突发并行改造 CRIU：按需分页、压缩元数据 | 最接近"大量并发 CRIU 恢复"，只读过摘要 |

**定位清单：** cgroup 创建（RunD）、mount namespace（SOCK）、RTNL 和 netns（Liu 等）、runc 自身。perf 和 `perf lock` 重点看 `cgroup_mutex`、`namespace_sem`、`rtnl_mutex`。

**论文写法：** "与 SOCK 和 RunD 观察到的一致，我们定位到 X；采用 Y 后……"

> 以上细节来自搜索摘要，写进论文前要核对原文数字。

## 方法与命令

## 环境

（机器、git sha、CRIU sha、数据目录）

## 结果

## 结论

