# V4 热集召回和精度

> 状态：未开始　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

召回 ≥ 80%，精度 ≥ 50%。

## 相关工作

| 工作 | 做法 | 和我们的区别 |
|---|---|---|
| [REAP](https://infoscience.epfl.ch/record/283308/files/asplos21-reap.pdf)（ASPLOS'21） | 假设工作集在多次调用间稳定，只在第一次调用时记录（guest 侧缺页）；启动时同步加载 | 谱系里工作集随代漂移，Lazy-stale 对照组就是为了证明这一点 |
| [FaaSnap](https://www.sysnet.ucsd.edu/~voelker/pubs/faasnap-eurosys22.pdf)（EuroSys'22） | 在宿主侧用 `mincore` 记录工作集，比 REAP 更完整；并发分页，guest 可以先开始执行 | 我们用 pagemap，在每次 capture 时零开销地重新采集，不需要单独的记录过程 |
| [Picocenter](https://www.cs.umd.edu/~dml/papers/picocenter_eurosys16.pdf)（EuroSys'16） | ActiveSet 预取；镜像在 S3 上时约 250 ms 完成恢复 | 跨节点懒恢复的早期先例 |

召回和精度这两个指标与上述工作的评估口径一致，可以放在同一个框架里比较。

> 以上细节来自搜索摘要，写进论文前要核对原文数字。

## 方法与命令

## 环境

（机器、git sha、CRIU sha、数据目录）

## 结果

## 结论

