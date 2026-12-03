# V1 mapped_ratio

> 状态：未开始　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

真实负载上 nr_mapped/(mapped+overlaid+share_read) ≥ 90%。

## 相关工作

没有找到对应的已有工作。映射覆盖率是把快照映射成 `MAP_PRIVATE` 文件页之后才出现的问题，属于我们首先指出的问题，写进 §4 的"语义闭合"一节。最接近的背景是 Catalyzer、REAP、FaaSnap 和 Medes 的映射或共享快照内存，但它们都只针对单代快照，不涉及多代覆写。

## 方法与命令

## 环境

（机器、git sha、CRIU sha、数据目录）

## 结果

## 结论

