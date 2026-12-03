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

- [x] **V1 mapped_ratio**（yzd_106）
  - [x] 合成负载 E5：95.2%–98.0%，通过
  - [x] 真实负载 E18：未通过。pyjemalloc 44%（尺寸类空洞），go 降到 77.5%（EINVAL 后回退到 mmap，导致碎片化），py 66%–72%（真实脏页，并非映射失败）；都不是 Bug 4
  - [ ] V1b：修复问题 4、6 并修正工作负载后重跑
  - 结果：[results/V1-mapped-ratio.md](results/V1-mapped-ratio.md)：机制缺口在空洞和碎片化，修复后重测
- [~] **V2 守卫下的 RSS 增长**（yzd_106）
  - [x] Go：RSS 没有增长（EINVAL 后回退到 mmap，内存照样归还），代价转移到 VMA 碎片化
  - [ ] V2b：jemalloc 和 glibc 这两组在 runc 下也不归还内存，测不出守卫的影响；改工作负载后重测（`malloc_trim`、jemalloc 用 background_thread）
  - 结果：[results/V2-guard-rss.md](results/V2-guard-rss.md)：ΔRSS ≤ 0.2%，达标；但密度会随写入和合并流失（问题 10）
- [ ] **V3 32 并发以上的串行瓶颈**
  - [x] yzd_106：恢复吞吐固定在每秒 14–15 次，约有 70 ms 是串行的；调大并发上限没有用，`spawn_ms` 膨胀最明显
  - [ ] 新机器：同样扫描，加 `restore_concurrency` 取 8、32、128
  - [ ] 新机器：perf、`perf lock`、PSI 定位（**第一优先级**：停放方案的上限取决于它）
  - 结果：[results/V3-concurrency.md](results/V3-concurrency.md)
- [x] **V4 热集召回和精度**（yzd_106）：不成立
  - 懒加载在就绪前就把全部数据拉完了（FUSE 根不做根映射，随机写把段切碎）；hot 比 nohot 慢 10 倍（小区间串行发请求）；召回 46% 和精度 42% 被 fault-around 放大了
  - [ ] V4b：修复问题 12a、12b、12c 后重跑
  - 结果：[results/V4-hotset.md](results/V4-hotset.md)
- [x] **V5 CT-uffd 可行性**（yzd_106）：在 userns 下不可用
  - 不带标志的 userfaultfd 返回 EPERM，只有 user-mode-only 能用，而 CRIU lazy-pages 不能用 user-mode-only
  - [-] 新机器把 sysctl 设为 1 的那项：不做，论文里定性论证
  - 结果：[results/V5-uffd.md](results/V5-uffd.md)
- [~] **V6 真实 trace 中的空闲比例**（先验已测；自采 trace 后定稿）
  - 判定：空闲比例低于约 50%，就把 Exp-1 里的停放部分降级
  - [x] 先验：公开 R2E-Gym 样本 39 条（DeepSWE-32B、GLM-4.7、Qwen3-Coder-480B），空闲比例都在 0.95 以上
  - [ ] 自采 trace 重算
  - 结果：[results/V6-idle.md](results/V6-idle.md)：先验支持停放主线（think p50 4–14 s，exec p50 约 0.3 s）

---

## 2. 开发

- [x] D1 提交 12/03 的修复
- [x] D2 热集开关：`container.dump_lazy_hotset`（nohot）；stale 由 hotset.sh 的工作负载构造，不需要开关
- [x] D3 `--no-share-root-map`（patch 0004）+ `container.shared_pages_root_map`；profile `CT-share-u-naive`、`CT-share-u-rootmap`。naive 需要装新版 CRIU
- [x] D4 `memory_samples` 统一记录 `share_mapped_ratio` 和 `share_coverage`（覆盖率能暴露 Bug 4）
- [~] D5 trace 格式（加入 think time 和组结构）、转换器、开环回放器 E15（约 3 天）
  - [x] 格式 [trace-format.md](trace-format.md)；`traces` 分支 `scripts/trace/`：采集器、转换器、Exp-0 脚本（dry-run 通过）
  - [ ] E15 设计文档　[ ] E15 实现（等主 session 的修复合入）
- [~] D6 负载：E18 已有 Python（glibc）、Python + jemalloc、Go；还缺 Jupyter 和 DBVol
- [ ] D7 跨节点 E16：MinIO 加两节点，`tc netem`（约 1.5 天）
- [-] D8 CT-uffd：不做，V5 已证明在 userns 下不可用，改为定性对比
- [x] D9 `scripts/bench/setup/setup.sh`、每次运行的 `manifest.json`、`scripts/benchmark/plots/`（4 张图）
- [-] （可选）`BENCH_RESTORE_CONC` 环境变量：不需要，`--set restore_concurrency=N` 已经可以
- [ ] （视 V1 结果）Bug 4：有子进程时的 VMA 共享

---

## 3. Trace

- [x] 确定来源：**B 自采**（rLLM v0.2.1 + R2E-Gym，DeepSWE 配方），公开 R2E-Gym 计时样本作先验，C 只补动作
  - 结果：[results/Exp0-trace.md](results/Exp0-trace.md) 第 1 节
- [ ] 采集（换服务器，8×H100/H200：DeepSWE-Preview 和 Qwen3-32B，同步 100 个任务 × G=8，加异步一组；步骤见 `traces` 分支 `scripts/trace/README.md`）
  - [-] yzd_106 GPU 2、3 上的 smoke 测试：要拉 R2E 镜像，按要求不跑，改为在采集服务器上跑 pilot
- [ ] 转换为新格式并校验（oracle 回放 100% 一致）
- [~] Exp-0 刻画：think time 分布、空闲比例、每步脏页、组内公共前缀（脚本已就绪，先验已测；组和脏页等自采 trace）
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
