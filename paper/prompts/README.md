# 第一周验证点：Codex 测试 prompt

每个文件都是一段完整的 prompt，整段复制给 Codex 即可。只有运行环境（机器）的说明是公共的，已经直接写进每个 prompt 里，不需要另外粘贴。

| 文件 | 验证点 | 机器 | 约需时间 | 依赖 |
|---|---|---|---|---|
| `V1-mapped-ratio.md` | V1 mapped_ratio | yzd_106 | 2–3 小时 | 先跑 E18（与 V2 共用一份数据） |
| `V2-guard-rss.md` | V2 守卫下的 RSS 增长 | yzd_106 | 0.5 小时（复用 V1 的 E18 数据） | V1 |
| `V3-concurrency-yzd106.md` | V3 并发趋势 | yzd_106 | 2–3 小时 | 不要和其他测试同时跑 |
| `V4-hotset.md` | V4 热集召回和精度 | yzd_106 | 2–3 小时 | release server 需包含 `dump_lazy_hotset` |
| `V5-uffd.md` | V5 CT-uffd 可行性 | yzd_106 + 新机器 | 20 分钟 | 无 |
| `M0-new-machine-setup.md` | 新机器部署 | 新机器 | 半天 | 代码已推到 `atc` 分支 |
| `V3-concurrency-newmachine.md` | V3 正式测量与定位 | 新机器 | 3–4 小时 | M0 |
| `R0-V1b-V2b-V4b-rerun.md` | 修复后的回归套件，加 V1/V2/V4 重测 | yzd_106 | 约 4 小时 | 新的 CRIU 和 server（含 debug 版）已安装 |
| `E15-smoke.md` | E15 回放器冒烟（合成 trace），可选公开 R2E 先验小段 | yzd_106 | 约 1 小时 | E15 已同步到 live checkout |

**顺序建议（yzd_106 上同一时间只能有一个 server）：** V5 → V1 → V2 → V4 → V3。新机器上：M0 → V3 → V5 的新机器部分。

**分工：** Codex 只跑测试、记录事实、发现问题，结果写进 `paper/results/` 对应的文档，"结论"一节留空。Codex 跑完后，你把结果文档交给 Claude，由 Claude 给出结论，并更新 `atc-todo.md`。

V6（真实 trace 的空闲比例）要等 D5 的 trace 格式定下来以后再写 prompt。
