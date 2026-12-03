# ATC 实验 TODO（配合 atc-plan.md）

> 用法：做完一项就把 `[ ]` 改成 `[x]`。详细结果写进 `results/` 下对应的文档（方法、命令、数据路径、数字、结论），
> 这里的 **结果** 一行只放链接和一句话结论。
> 状态标记：`[ ]` 未做 · `[~]` 进行中 · `[x]` 完成 · `[-]` 放弃（写明原因）

---

## 0. 已完成

- [x] 12/03 的修复：CRIU 守卫改为区间相交、不重叠时直接移动、lazy 链接、scoped key、FC 的 `sandbox_id`
  - 结果：已推送 `container-backend` b354ed1、`bench` fe3af1e、`atc` 5870005
- [x] bench 的数据问题（E4、E13、E14、pyc、analyze 的 FC 比值、`BENCH_POOL_LOW`、E0）
  - 结果：已推送到 `bench`

---

## 1. 第一周验证点（任何一项不成立都要调整叙事）

测试 prompt 在 [prompts/](prompts/README.md)：每项一份，整段复制给 Codex。

- [ ] **V1 mapped_ratio**（yzd_106 可跑）
  - [ ] 合成负载：E5，读取 `nr_mapped`、`nr_overlaid`、`nr_share_read`
  - [ ] 真实负载：Jupyter/pandas 1 GB → snapshot → launch 4 个 → 5 轮 pause/resume
  - 判定：≥ 90% 算通过；偏低就查 Bug 4（有子进程时不共享）
  - 结果：[results/V1-mapped-ratio.md](results/V1-mapped-ratio.md)
- [ ] **V2 守卫下的 RSS 增长**（yzd_106 可跑）
  - [ ] Go：`FreeOSMemory` 循环
  - [ ] jemalloc：`LD_PRELOAD`
  - [ ] glibc Python：对照
  - 对比 CT-share-u 和 CT-runc-u 在第 N 轮的 RSS 与总 PSS
  - 判定：增长 ≤ 工作集的 10% 算通过；更大就考虑放宽守卫
  - 结果：[results/V2-guard-rss.md](results/V2-guard-rss.md)
- [ ] **V3 32 并发以上的串行瓶颈**（yzd_106 只看趋势，正式测量在新机器上）
  - [ ] yzd_106：E3，N = 1、8、32、64、128，`BENCH_POOL_LOW=128`，对比 FC
  - [ ] 新机器：同样扫描，加 `restore_concurrency` 取 8、32、128
  - [ ] 新机器：perf、`perf lock`、PSI 定位
  - 判定：128 并发时仍明显落后 FC，主图 1 就改为比较"内存预算下的容量"
  - 结果：[results/V3-concurrency.md](results/V3-concurrency.md)
- [ ] **V4 热集召回和精度**（yzd_106 可跑，用 `multinode-chain` 环境）
  - [ ] S0→S3 演化，节点 B 冷启动；记录 `demand_bytes` 和 `prefetch_bytes`
  - [ ] 用 S3 与 S3′ 的 `HotRuns` 算召回和精度
  - [ ] 延迟 2 ms 和 20 ms（`AENV_TEST_DUMP_RANGE_DELAY_MS`）
  - 判定：召回 ≥ 80%、精度 ≥ 50% 算通过
  - 结果：[results/V4-hotset.md](results/V4-hotset.md)
- [ ] **V5 CT-uffd 可行性**
  - [x] 特性检查：在 yzd_106 上以 root 运行，`uffd` 和 `uffd-noncoop` 都可用；`unprivileged_userfaultfd=0`；CRIU 不使用 USER_MODE_ONLY
  - [ ] 新机器：实测在 userns 下能否跑通（预计 EPERM）
  - 结果：[results/V5-uffd.md](results/V5-uffd.md) — 预计在我们的部署约束下不可用（待实测）
- [ ] **V6 真实 trace 中的空闲比例**（拿到 trace 后做）
  - 判定：空闲比例低于约 50%，就把 Exp-1 里的停放部分降级
  - 结果：[results/V6-idle.md](results/V6-idle.md)

---

## 2. 开发

- [x] D1 提交 12/03 的修复
- [x] D2 热集开关：`container.dump_lazy_hotset`（nohot）；stale 由 hotset.sh 的工作负载构造，不需要开关
- [x] D3 `--no-share-root-map`（patch 0004）+ `container.shared_pages_root_map`；profile `CT-share-u-naive`、`CT-share-u-rootmap`。naive 需要装新版 CRIU
- [x] D4 `memory_samples` 统一记录 `share_mapped_ratio` 和 `share_coverage`（覆盖率能暴露 Bug 4）
- [ ] D5 trace 格式（加入 think time 和组结构）、转换器、开环回放器 E15（约 3 天）
- [~] D6 负载：E18 已有 Python（glibc）、Python + jemalloc、Go；还缺 Jupyter 和 DBVol
- [ ] D7 跨节点 E16：MinIO 加两节点，`tc netem`（约 1.5 天）
- [ ] D8 CT-uffd，限 2 天，见 atc-plan.md 的 D8 说明
- [x] D9 `scripts/bench/setup/setup.sh`、每次运行的 `manifest.json`、`scripts/benchmark/plots/`（4 张图）
- [-] （可选）`BENCH_RESTORE_CONC` 环境变量：不需要，`--set restore_concurrency=N` 已经可以
- [ ] （视 V1 结果）Bug 4：有子进程时的 VMA 共享

---

## 3. Trace

- [ ] 确定来源：A 训练日志 / B 自己采集 / C 公开轨迹
- [ ] 采集或导出（B：vLLM + SWE-agent 或 OpenHands，任务数 ___，G = 8）
- [ ] 转换为新格式并校验（oracle 回放 100% 一致）
- [ ] Exp-0 刻画：think time 分布、空闲比例、每步脏页、组内公共前缀
  - 结果：[results/Exp0-trace.md](results/Exp0-trace.md)

---

## 4. 新机器

- [ ] `setup.sh` 部署（CRIU、server、FC、E0 镜像预热）
- [ ] smoke：E0、E1、E3、E4、E5 全部通过
- [ ] 记录机器配置和 manifest
  - 结果：[results/machine.md](results/machine.md)

---

## 5. 主实验（每项按 pilot → prod 跑；prod 要 3–5 轮）

- [ ] **Exp-1 真实 trace 驱动的并发密度**（主图 1）
  - [ ] pilot　[ ] prod
  - 结果：[results/Exp1-density.md](results/Exp1-density.md)
- [ ] **Exp-2 树搜索：窄深树、宽树剪枝**（主图 2）
  - [ ] pilot　[ ] prod
  - 结果：[results/Exp2-tree.md](results/Exp2-tree.md)
- [ ] **Exp-3 跨节点热集：Eager、nohot、stale、hot**（主图 3）
  - [ ] pilot　[ ] prod
  - 结果：[results/Exp3-hotset-lazy.md](results/Exp3-hotset-lazy.md)
- [ ] **Exp-4 运行时与正确性小表**（含 DBVol 一致性）
  - [ ] pilot　[ ] prod
  - 结果：[results/Exp4-runtimes.md](results/Exp4-runtimes.md)

## 6. 消融与微基准

- [ ] A1 恢复机制对比：Copy、UFFD、Reread、Ours、FC
  - 结果：[results/A1-restore.md](results/A1-restore.md)
- [ ] A2 60 轮演化，四条递进线
  - 结果：[results/A2-evolution.md](results/A2-evolution.md)
- [ ] A3 脏页比例与交错写入步长
  - 结果：[results/A3-dirty.md](results/A3-dirty.md)
- [ ] A4 `restore_concurrency` 扫描
  - 结果：[results/A4-restore-conc.md](results/A4-restore-conc.md)
- [ ] A5 延迟拆解、守卫开销、userns 开销
  - 结果：[results/A5-breakdown.md](results/A5-breakdown.md)

---

## 7. 里程碑

- [ ] 12/09 第一周验证点给出结论，叙事定稿
- [ ] 12/16 正文图表名单定稿
- [ ] 12/20 代码冻结并打 tag
- [ ] 12/23 prod 第 1 遍完成
- [ ] 12/30 完整初稿（没有 TODO）
- [ ] 01/06 prod 第 3 遍（最终数字）
- [ ] 截稿前：核对数字、匿名化、控制在 12 页

## 8. 写作

- [ ] §2 Motivation　[ ] §3 Overview　[ ] §4 Shared-Page C/R　[ ] §5 Lineage Evolution
- [ ] §6 Hot-Set Lazy　[ ] §7 Implementation　[ ] §8 Evaluation　[ ] §1 Intro
- [ ] §9 Related Work（含 gVisor C/R、TrEnv）　[ ] Abstract
