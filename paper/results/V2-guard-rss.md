# V2 守卫下的 RSS 增长

> 状态：未开始　·　对应 TODO：[atc-todo.md](../atc-todo.md)

## 目的与判定标准

Go、jemalloc、glibc 在 CT-share-u 与 CT-runc-u 上第 N 轮的 RSS 与 PSS 差；≤ 工作集 10%。

## 相关工作

没有找到对应的已有工作。"守卫拒绝 `MADV_DONTNEED` 后 RSS 增长多少"是我们的设计引入的代价，需要自己量化，并写进 §4 和局限部分。

## 方法与命令

## 环境

（机器、git sha、CRIU sha、数据目录）

## 结果

## 结论

