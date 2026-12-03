# 容器后端复测问题清单

原始证据根目录为 `/state/bench/8h-2026-12-02-r1614/`。每项列出运行入口、复现次数和证据。P1-002 仅有源码依据。

## P1-001　dump 解包首次失败后仍保留未初始化的内存缓存表项

- 组件为 DumpCache。对 HEAD 现有单测 `a_failed_unpack_is_retried`，在故意缺失的本地 archive 第一次返回错误后，单测看到已初始化 key 列表为空。GDB 读取同一时刻底层 HashMap，实际表项数为 1。随后同一 key 的有效归档重试成功，单测通过。已执行 1 次带观测的单测。
- 复现使用阶段 A 已编译的 debug 单测二进制、既有测试夹具和 `scripts/bench/8h/retest-1614/repro/cache-count.gdb`。断点在 `src/sandbox/container/dumps.rs:850`，输出为 `after_missing_archive_raw_entries=1`。证据在 `G/cache-metadata-debug.txt`。
- `src/sandbox/container/dumps.rs:517–547` 先登记 key 再初始化，失败时 Hold 的 Drop 递减引用数。第 795–797 行的淘汰扫描跳过未初始化项。P1 按残留的内存元数据暂列。单次实测未量化许多不同失败 key 的 RSS 增幅或运行时限。任务书未列此项。

## P1-002　lazy 层范围读取失败时，已创建的 staging 目录缺少对应清理路径（未复现、推断）

- 组件为 `DumpCache::fetch_lazy`。在 `src/sandbox/container/dumps.rs:443–448` 创建带唯一后缀的 staging 目录，476–485 行的范围读取错误或长度不符会提前返回，494 行的 rename 只在读取成功后执行。这些提前返回路径上未见移除该目录的操作。调用方 `lease` 的 Hold 只管理内存引用计数。
- 暂按可能的临时目录残留列 P1。这次实机测试未在该范围读取位置注入存储故障，运行复现 0 次；残留字节数、驻留时间均未测。启动清理整个 dump-cache 的路径在 `src/sandbox/container/mod.rs:267–279`。
- 核对步骤为在 `G/subject.diff` 中沿 fetch_lazy 的创建、范围读取与 rename 三处对照错误返回，再对照相邻 unpack 的显式清理分支。普通 lazy 合并报 raw image fd 的观测单列为 P2-001。任务书未列此静态发现。

## P2-001　lazy 链合并退出 1，同一 cache 中 12 个上层 pages 链接无法解析

- 组件为 container dump cache 和 CRIU merge-images。此项已知。本轮新增了失败链的目录名、12 个链接的解析结果，以及同一时刻对应镜像在实际缓存目录中的存在记录。
- 运行带 userns、新 CRIU、runc 的 multinode-chain 套件，在节点 B 执行 lazy 路径。首次完整运行 86 个检查通过，进程退出 0。合并在链深 4 时退出 1，记录 `criu/pagemap.c:367: Failed getting raw image fd`。拼接后的日志包含两份时间戳相同的告警，计为一次事件。
- 16:30:33 的目录采样中，失败链 `01a235e076f97bb0ac2bc935e2f32a9f` 下有 12 个无法解析的 pages 链接。按当时目录位置展开相对路径后，目标位于节点的 `home/dump-cache/lazy/`。这 12 个同摘要同文件名的镜像均出现在 `home/container/dump-cache/lazy/`。之后套件报告节点 B 的 resume 与工作集检查通过。
- 证据为 `B/userns/multinode-chain-runc/r1/multinode-chain-server.log`、同目录的 `suite.log` 和 `lazy-file-inventory.txt`，逐链接对照在 `H/lazy-link-resolution.tsv`。相关代码为 `src/sandbox/container/chain.rs:185` 的 `link_tree_in` 和 `src/sandbox/container/dumps.rs:607`。前者按复制时目标目录计算相对链接，后者通过 rename 移入 cache。该套件未在 rename 前对同一个链接采样。
- 另用当前 checkout 的 `chain::materialize_parent` 做了单字节最小复现。按实际目录深度，在临时 capture 形成 parent 树，将 capture 目录按 adopt 的方式更名到 dump-cache。3/3 次搬移前都可通过链接读到字节 13，搬移后通过同一相对链接读取均返回 ENOENT，直接读取原目标仍为 13。该夹具无须启动 server、CRIU 或 FUSE。驱动为 `scripts/bench/8h/retest-1614/repro/materialize-parent.rs`，证据在 `G/lazy-source-repro.log`。

- F 在当前 debug server 和新 CRIU 上分别用 256、64 MiB 工作集再跑一次。两次均在同一 PID、同一源链的 start_flatten 调用中观测到 has_lazy_levels() 返回 false，距合并告警各为 76.9、73.9 ms。无法解析的 pages 链接分别为 12、9 个，全部在实际缓存目录中找到对应普通文件。旧 CRIU 的 256 MiB 对照通过 32/32 项，未记录合并尝试或 raw image fd 告警。详见 `H/lazy-gate.csv`、`H/lazy-paths.csv`、`F/lazy-old/suite.log`。

## P2-002　FC 同一 fork 的两个子实例在 pause 时找不到内存快照配置

- 组件为 FC 对照后端。256 MiB、seed=1、最多 16 个活跃实例的混合负载中，一次 fork 创建两个子实例，随后两个子实例各有一次 pause 返回 HTTP 500。两次告警的 mem_image.json 路径完全相同，底层均为 ENOENT。告警标记 Recoverable，两次失败前日志都记录了对子实例执行原地 resume。子实例之后可正常删除。按 pause API 功能失败暂列 P2。
- 重现观察场景为 `D/E14/FC/r1` 的有界 20 分钟 E14。18:43:34 父实例 fork 两个子实例，18:43:37 父实例 pause 并 resume，18:43:45 又创建了一份持久快照。子实例的两次 pause 失败分别在 18:43:47.501 和 18:43:49.108。父实例删除完成于 18:43:47.994。该次顺序中父实例仍存在时就已出现第一笔错误。两个子实例共享同一 fork，计为一个独立故障序列。单独重复次数未测。
- 失败样本序号为 3788、3801，见 `D/E14/FC/r1/{checks,samples}.jsonl` 和 `server.log`。保留 39 条带时间戳的相关事件于 `H/fc-pause-timeline.jsonl`。缺失文件对应 fork 时记录的内存快照配置。
- 相关代码为 `src/sandbox/firecracker/sandbox.rs:987–995`、`:1322–1338`，managed 目录按沙箱 ID 分组、每次 capture 使用新的 UUID；`src/sandbox/firecracker/config.rs:54–64` 在 guard Drop 时递归清理其根目录。日志未记录实际移除该文件的调用栈，具体触发路径待定位。任务书未列此项。

## P2-003　CT-share-u full fork 返回 201，同一请求的一个子实例恢复失败

- 组件为共享页恢复。有限活跃数的 E14 混合负载，256 MiB、seed=1，原实例的一次 full fork 请求创建两个子实例。18:55:54 服务端记录 `shared_parent=true`，第一个子实例到达 ready，第二个在 CRIU 恢复阶段退出 1。两项结果一起以 HTTP 201 返回，客户端记录 1/2 成功并计一次操作失败。
- 场景为 `D/E14-bound/CT-share-u/r1` 的第 1,612 项操作。日志为 `criu/pie/restorer.c:1763: share-pages: can't move a piece of 0x7ee12b200000 at offset 0x0`，随后为 `Restorer fail 21`。原始 server.log、checks.jsonl 与 samples.jsonl 均已保存，逐失败关联见 `H/soak-errors.jsonl`。该次请求未形成第二个可用于工作集校验的子实例。
- `images/criu/patches/0001-restore-share-pages.patch:1132–1149` 在分段移动的系统调用返回值与目标地址不一致时记录该错误。当前日志未给出具体 errno。容器 fork 包装错误的位置为 `src/sandbox/container/fork.rs:204`。本项按请求部分失败列 P2。任务书未列此项。

## P2-004　32 路共享页启动的每实例 PSS 中位数在三轮间为 37.5 至 294.8 MiB

- 组件为共享页恢复的内存占用。release、CT-share-u、1 GiB、E3 依次取 N=1、8、32，每轮重新生成源快照。32 路的三个批次全部通过工作集校验。每批 32 个实例的 PSS 中位数依次为 294.79、37.50、129.71 MiB；对应 private 为 270.86、5.27、100.45 MiB，anon 为 270.33、4.73、99.92 MiB。
- 三批的 pages-*.img 映射 RSS 中位数都是 1,024.00 MiB。先前 `perf-1201-final/new` 在相同工作集大小、同一 CRIU 哈希下，三批 PSS 中位数为 36.86、36.97、36.86 MiB。历史 commit 字段为空。原任务的 C3 参考值为 37 MiB。本项暂按重复运行中观察到的内存增量和波动列 P2。
- 证据为 `E/E3/CT-share-u/r{1,2,3}/{samples,checks}.jsonl` 和 `H/pss-history.csv`。其中 private 和 anon 来自实例全部进程的 smaps_rollup，镜像 RSS 是按 VMA 路径加总，三个读数有重叠。主矩阵没有记录这些匿名页具体来自哪些 VMA，以上三轮数据也不能单独归因到某个提交。

- 按源快照复核，以 r2 为参照，r1、r3 的未压缩归档分别大 266.53 和 95.24 MiB。在 N=1 时，匿名内存就已多 265.44 和 95.28 MiB；N=32 的差分别是 265.60 和 95.19 MiB。另做 24 个独立批次，轮换当前／前版 server、当前／旧 CRIU 及启动顺序。共 768 个实例通过校验，24 个首遍 PSS 批次中位数为 36.72–37.53 MiB，每批镜像映射的 inode 数均为 1。24 批未重现主矩阵的高值。见 `H/pss-capture.csv`、`H/pss-followup.csv`。

## P2-005　当前版本在合并完成后的首个 pause 中位数为 695.0 ms，其余为 483.9 ms

- 组件为 CT-share-u 的增量捕获与后台合并，这是任务书已列出的性能现象。当前 release、1 GiB 工作集、每轮写 10‰、连续执行 50 个正式周期，另有两轮预热。当前版本产生了 13 次成功合并和 13 次采纳，单次合并写出量中位数 1,032.0 MiB。按时间窗口可归组的 12 次“完成后的首个 pause”里，p50 / p90 / 最大值为 695.0 / 777.2 / 1,928.1 ms。其余 38 次为 483.9 / 510.9 / 536.2 ms。正式轮全部通过恢复校验。
- 复测方法为 E5、CT-share-u、1 GiB、samples=50。对同一沙箱，用客户端记录估算两次相邻 pause 的开始时刻，当两者之间出现服务端成功合并完成日志，就把后一次计为完成后首次。每组每个版本各一个独立服务进程，周期取自该进程。作为同场对照，a9023b5 配同一新 CRIU 的该两组中位数为 485.9 ms（12 次）和 499.8 ms（38 次）；与估算后台合并区间相交的 12 次 pause 为 839.2 ms。当前版本与估算区间相交的 13 次 pause 为 487.4 ms。
- 服务端日志的产生点见 `src/sandbox/container/mod.rs:2190–2221`，采纳计时见 `mod.rs:2104–2150`。原始证据在 `E/E5-{current,before,old-criu}/CT-share-u/r1/`，逐周期匹配见 `H/merge-windows.csv`。时间相关性已经测到，磁盘设备排队或具体的内核锁未单独计时。本项按 pause 时延波动暂列 P2。

- 另做四个独立区组，在写入结束至发出 pause 之间分别等 0、750 ms，每种等待 80 个正式周期。等待 0 时，完成后首个 pause 中位数为 662.0 ms（20 个），其余为 484.1 ms（60 个）。等待 750 ms 时对应为 705.2、495.5 ms（20、60 个）。两种配置与估算合并区间重叠的请求分别为 20/80、0/80。见 `H/gap-cycles.csv`。

## P2-006　32 路快照启动时，提高恢复上限伴随网络槽分配、spawn 和 restore 耗时增加

- 已知现象，组件为 CT-share-u 的并发启动。1 GiB 工作集，32 个实例从同一快照同时启动并逐页校验。主矩阵的 CT-share-u / FC 三批中位数为 4.073 / 1.467 s。另以独立新服务分别将 restore_concurrency 设置为 8 和 32，各运行一批 32 个实例。两批全部通过，轮首 1 分钟 load 为 11.39 和 11.04。
- 上限 8 / 32 两批每实例的中位数分别为 queued 1,020.5 / 0.0 ms，slot 268.5 / 1,180.0 ms，spawn 38.0 / 341.0 ms，restore 394.5 / 760.5 ms。network 为 268.5 / 1,184.5 ms，包含 slot；netns 和 veth 两个单列字段中位数均为 0。两批的 warm_slots 起始值中位数都是 0、范围都是 0–4。含最后一个实例校验在内的整批耗时为 3,173.2 / 2,936.2 ms。
- 入口为 E3、CT-share-u、levels=32、mib=1024，分别使用上述两个恢复上限。证据在 `E/E3-concurrency{8,32}/CT-share-u/r1/` 以及 `H/ready32.md`。字段来源为 `src/sandbox/container/mod.rs:1902–1917`、`:2564–2583`，slot 包含等待 allocate_configured 返回的时间。`src/sandbox/network/manager.rs:375–402` 中该调用同时涉及分配与应用已有出站策略。本轮容器缺少 perf 可执行文件，未定位到具体内核锁或函数。按并发下的每实例阶段耗时暂列 P2。

- 在四个独立区组中轮换恢复上限 4、8、16、32，整批完成中位数分别为 3.59、3.07、2.85、3.49 s。另一组在同一服务、同一快照上连续做两批 N=32。上限 32 时，第一批和第二批的整批中位数为 2.91、1.99 s，slot 的批次中位数为 1,182、0 ms，warm_slots 为 0、10。上限 8 时，整批分别为 3.07、2.53 s。两种上限各有四对，均逐页校验通过。见 `H/warm-waves.csv`、`X/restore-*/`。

## P2-007　RL E11、E13 的六个后端配置均在首次创建 Python 实例时等满 600 秒

- 组件为 RL 首次建实例和 OCI 镜像获取；E11 和 E13 均为 3/3 个独立后端配置，各 1 轮。用原 sample-calc 任务文件、原始镜像缓存种子，分别在 FC、CT-runc-u 和 CT-share-u 执行 E11 的 G=8、16。三个配置均在 prepare 的首个 create 收到客户端 HTTP 0 timed out，后续 rollout 没有数据。E13 的三配置也在首次 prepare 的 create 以同一错误退出，未取得 reset 样本。此前三种配置的同名 E11、E13 都有有效数据。
- 三个服务解析到同一个 linux/amd64 manifest，摘要为 `sha256:44085b551578963fb7c40f6ed85800e374e9841ba873dfc7855ed2e7ba62fbff`。都记录了有未转换层、开始后台 image copy。CT-share-u 的同一个 regctl 子进程有 74 次观测，首末相距 584.3 s，累计 CPU 增加 0.27 s，wchar 增加 4.48 MiB。CT-runc-u 记录连续 60 s 无进度后终止复制并重试；两次复制分别观测到 304.2 s 和 264.2 s。FC 的进程观测在中途开始。
- 原任务书只列了 CT-share-u 的 E12 首次创建超过五分钟。本轮新观察包括 E11、FC、CT-runc-u、客户端超时，以及复制重试和进程读写计数。曾从独立工作站按该精确摘要取回同一镜像，核验 7 个压缩层共 412,095,170 字节。运行环境到 registry 的链路、registry 本身与复制程序各自造成的时间占比未分解，按首次启动未完成列 P2。
- 证据在 `E/E11/{FC,CT-runc-u,CT-share-u}/r1/{checks.jsonl,server.log}`、`E/E11/driver.log`、`H/rl-copy-live.jsonl`、`H/rl-copy-alerts.csv` 和 `E/rl-input/layout-integrity.json`。进程观测只读取该轮 server 的直接子进程。代码位置为 `src/image/oci_image.rs:504`、`:925`、`:987`，分别打印复制开始、重试和停滞告警。基准客户端默认 600 秒截止见 `scripts/benchmark/aenvbench/server.py:124`。

- 校验同一镜像摘要并由原服务转换后，在六个新的独立服务目录内补测 E11 和 E13，6/6 退出 0。E11 三个后端各通过 24/24 个 rollout 校验，E13 每个后端记录 20 次 launch、3 次 cold reset。各轮首条服务日志至首次启动完成为 1.45–18.46 s。此前、原轮与补测各阶段时间分别见 `H/rl-image-stages.csv`、`H/rl-stage-comparison.csv`，缓存来源见 `H/rl-seed-source.json`。

- 附录 E12 改用三种缓存，按两个相反次序执行。原种子的首次创建分别为 600.043 s 超时和 40.550 s 成功，空缓存分别为 65.197 s 成功和 600.101 s 超时。两次超时中同一复制 PID 的观测跨度分别为 595.170 s、595.446 s。已转换缓存两次均返回 201，耗时 3.072 s、1.942 s，均未观测到 image copy 子进程。四次成功运行的分支状态校验均通过。见 `X/e12-*/CT-share-u/r1/first-cold.jsonl`。

## P3-001　C2 外部 HTTP 检查首轮失败，连续三次重跑通过

- 级别暂列 P3。组件为 C2 测试及其外部 HTTP 依赖。当前记录无法定位到网络、远端响应或 sandbox 实现。
- 复现步骤为在私有 home/run/tmp 中，以新 CRIU 和 userns 运行 C2 smoke。保留镜像种子，每次使用新的 sandbox 和工作目录。首次及三次复跑共 4 轮，失败 1 轮。
- 首轮输出 `FAIL  outbound HTTP works`，同轮 exec、1 MiB 文件传输和快照检查通过。该检查对 example.com 发起 HTTP 请求，然后在捕获的输出中匹配 HTML。套件未记录原始响应、HTTP 状态和 DNS 时延。
- 检查位置为 `scripts/tests/container-backend-c2/smoke.sh:94–95`。产品原因未定位。证据为 `B/userns/c2/r{1,2,3,4}/suite.log`、同目录的 `c2-server.log` 和 `B/status.tsv`。任务书的已知问题表未列此项。

## P3-002　E4 未得到任何子实例时，fork_all_ms 仍标记为成功

- 组件为性能测试采样。用被测机器上的 benchmark 源码副本，向原 E4 方法提供返回 HTTP 503、子实例列表为空的测试替身，N=1。记录的三次独立本地执行均出现同一现象。
- 同一次调用中 `fork_ms.ok=false`、`fork children verify.ok=false`，但 `fork_all_ms.ok=true`。对失败调用直接汇总该字段会计入无子实例的耗时。该用例验证采样逻辑，未对线上 sandbox 发出请求。
- 检查位置为 `scripts/benchmark/aenvbench/experiments.py:234–235`。校验条目检查数量，耗时条目使用空列表的 all()。驱动为 `scripts/bench/8h/retest-1614/repro/bench_samples.py`，证据为 `G/E4-empty-fork-local.jsonl`。任务书未列此项。

## P3-003　E14 活跃集合为空时可能把实际 launch 记为其他操作

- 组件为长稳测试按操作分类的计数。以空活跃集合进入原 E14 循环，在测试替身中固定首个调度选择为 delete，只执行一步。三次独立本地执行均记录相同结果。
- 测试实际调用 launch，随后写出 `op=delete, value=1, live=1`。收尾阶段另有一次真实 delete。总操作数仍为 1，分类与执行的 API 不同。
- 检查位置为 `scripts/benchmark/aenvbench/experiments.py:592`、`:625`。驱动为 `scripts/bench/8h/retest-1614/repro/empty_live.py`，证据为 `G/E14-empty-live-local.jsonl`。任务书未列此项。

## P3-004　跨节点恢复返回 HTTP 500 后，零解包量断言仍可通过

- 组件为 multinode-chain 功能套件。以 userns 配置和 crun 运行 chain 路径。4 次尝试均先报告节点 B 启动 S2 失败，随后报告 `PASS  chain: S2 unpacks nothing after S3 on node b (0 MiB)`。
- 同一轮里 S3 与 S2 均未成功恢复。0 MiB 出现在失败请求之后，套件整体仍报失败。该条 PASS 不能用于表示一次成功恢复复用了缓存。
- 复现步骤为运行 `multinode-chain-crun`，按时间顺序对照 node B 的 S3、S2 请求状态与 S2 的解包量断言。证据为 `B/userns/multinode-chain-crun/r{1,2,3,4}/suite.log`，对应 server 日志包含设置单调时钟偏移失败。
- 依据为 `scripts/tests/container-backend-sharedpages/multinode-chain.sh:193` 的 `launch_counted` 和第 268 行的 S2 解包量检查。前者对失败请求也记录差值，后者只比较该差值。crun 环境限制已知，此项记录测试输出的独立现象。

## P3-005　首次 SIGKILL 后驱动因参数重名退出，跳过计划内重启

- 组件为本轮新增的故障注入驱动。第一轮在 pause 期间向记录的 server PID 发出 SIGKILL，客户端收到 HTTP 0。随后记录函数因两个同名的 operation 参数抛出 TypeError。驱动首次 1/1 次遇到此错误，私有轮次退出 125。
- 私有命名空间结束前记录 5 个挂载、1 个 OCI 实例，外部基线一度有 4 条匹配的网络规则。当时 18000 端口空闲。原进程退出后，测试保留了本轮私有工作目录。
- 回到由本轮进程与三个私有挂载共同验证的原命名空间后，使用同一状态目录重新启动 debug server。API 列出 1 个暂停实例，resume 返回 201，16,384 页校验通过，DELETE 返回 204。正常退出后，挂载、OCI、server、ublk、FUSE、网络规则均回到起始值。
- 复现步骤为执行初版 C/crash 的第一轮 pause 注入，再读取 SIGKILL 后的 interrupted_operation_ms 记录。原始调用栈、失败轮及恢复结果分别在 `C/crash/driver.log`、`C/crash/CT-share-u/r1/`、`C/crash/recovery/events.jsonl`、`C/recovery-run.log`。仅修正了自写驱动的记录函数参数，保留初次退出信息。该项是本轮驱动问题。

## P3-006　节点磁盘采样将稀疏文件表观长度计入字节数

- 组件为 benchmark 节点采样。以 developer 在本轮私有目录创建逻辑长度 64 MiB 的稀疏测试文件，不写入数据，采样后按保护规则删除。1 次实测中，文件长度为 67,108,864 字节，文件分配块为 0 字节，目录自身分配 4,096 字节。节点探针针对该目录返回 67,108,864 字节。
- `scripts/benchmark/aenvbench/probe.py:169–176` 将该值描述为实际字节，实际运行 du -sb；该值保留了稀疏文件的逻辑长度。无法由这个夹具反推每个真实 dump 的空间差。
- 驱动为 `scripts/bench/8h/retest-1614/repro/cache_size.py`，证据为 `G/cache-size.json`。D 的补充采样同时保留已分配字节。任务书未列此项。

## P3-007　挂盘注入前后的设备总数检查将成功请求也会留下的在线设备计为失败

- 组件为本轮 C 驱动。新进程首次处理挂盘请求，注入返回 500，设备名从空变为 ublkb17，进程运行约 4 秒后检查仍在，原断言失败。随后 server 正常退出，轮前和轮后的设备列表一致。
- 在另一个新进程做 3 次相同挂盘请求并删除成功实例，3 次均为 HTTP 201。第三个新进程重复注入 3 次，均为 HTTP 500。两组第一次操作都出现 ublkb17，10 秒时仍在，第二、三次均无新增；采样时沙箱挂载数均为 0。
- 证据为 `C/container-mount-drive/CT-share-u/r1/{checks,samples}.jsonl`、`C/{mount-control,mount-repeat}/CT-share-u/r1/samples.jsonl` 及各自的 ublk-before/after。此断言的基准取在新进程第一次请求前。设备的具体用途未通过设备节点探测。任务书未列此驱动问题。

## P3-008　E14 设置 concurrency=16，活跃集合仍增至 146 个实例

- 组件为长稳负载调度。原 E14 使用 CT-share-u、256 MiB、seed=1、concurrency=16。第一个 5 分钟资源样本记录 server 跟踪 103 个实例、515 个沙箱挂载、107 个 netns。原调度共运行 1 次，完成 1,334 个操作，首末操作相距 401.3 秒，操作返回失败 0 次，活跃集合最高 146。为回到要求的负载范围，驱动发出中止信号，轮次退出 130，之后挂载与设备回到基线。
- `scripts/benchmark/aenvbench/experiments.py:589–590` 在到达目标时仍为 launch 保留权重，fork 可增加 2 个子实例，snapshot 后启动可增加 1 个。帮助信息将此参数描述为 E14 的活跃沙箱数。超过 16 后采集的资源数据不能代表固定 16 个活跃实例。
- 原始证据在 `D/E14/CT-share-u/r1/{samples,resources,checks}.jsonl` 和 `D/native-stop.json`。正式长稳补测的调度选择保存在各轮 `e14-selection.json`，报告保留原始记录和实测样本数。任务书未列此项。

## P3-009　E14 写命令返回失败后仍可记录该次写入成功

- 组件为 E14 混合负载的错误计数。以 developer 身份对原始 E14 函数运行两步，第一步 launch 成功，第二步的工作集写命令返回 `ok=false`，随后对原内容的 verify 返回成功。三个独立进程均记录 `op=write, value=1`，整轮 `soak_errors=0`。
- `scripts/benchmark/aenvbench/experiments.py:600–601` 调用了 write 并忽略返回值，使用随后 verify 的结果计数。夹具替换工作集响应和随机选择，未向真实 sandbox 注入写失败。实际长稳驱动另行记录每次失败的写命令，可用对应轮的 failure-detail.jsonl 和资源表与原指标交叉核对。
- 复现驱动为 `scripts/bench/8h/retest-1614/repro/e14_write.py`，原始输出为 `G/E14-write-accounting.jsonl`，时刻与负载为 `G/write-accounting.log`。任务书未列此项。

## P3-010　E14 部分 fork 成功后，存活子实例脱离负载计数直到收尾

- 组件为 benchmark 的 fork 异常处理与 E14 实例追踪。与 P2-003 同一请求中，子实例 `01a23665-8aed-70c3-9b7c-f48fd5bd9b58` 于 18:55:54.728 到达 ready。直到 19:29:34.215，收尾的删除请求才开始，删除成功。两者相距约 33 分 39 秒。
- `scripts/benchmark/aenvbench/server.py:183–187` 先把实际创建的子实例加入全局 IDs，随后因数量与请求不符抛出异常。`scripts/benchmark/aenvbench/experiments.py:603–605` 只有 fork 正常返回才将这些子实例加入 E14 的 live。最终 `Server.stop` 从全局 IDs 删除该子实例。故障后第一个五分钟采样记录 live=12，server 跟踪 14 个实例；原有源实例另占一席。
- 实测一次部分成功请求，1 个成功子实例出现上述现象。复现观察场景为有界 CT-share-u 长稳，证据在 `D/E14-bound/CT-share-u/r1/{resources,samples,checks}.jsonl`、同目录的 server.log 与 `H/soak-errors.jsonl`。外部基线最终回到起始值。本项按运行中计数偏差列 P3。任务书未列此项。

## P3-011　已通过校验的 63 个 FC fork 子实例，原探针的 PSS 均为零

- 组件为 benchmark 内存探针，此项已知。本轮在 1 GiB E4 的 N=1、4、16 各做 3 轮，每轮全部子实例均通过工作集校验。原探针对 63/63 个子实例都写出 PSS=0，三个并发档均为 3/3 轮出现。相同 FC 在 E3 的 N=32 有 96/96 个非零样本，PSS 中位数为 69.36 MiB。
- `scripts/benchmark/aenvbench/probe.py:61–93` 从 server 日志中按 sandbox_id 关联 work_dir 或 pool_work_dir，再与 VMM 的进程工作目录或 socket 匹配。对 fork 的部分目录事件，日志 span 只有 source_sandbox_id。另一条工具盘链接事件同时记录了子实例 sandbox_id 及 destination；D 的对应日志可查到逐一映射。原探针不使用该字段。未找到 PID 时，`probe.py:123–129` 的累计值初始为零。
- 复现入口为 E4、FC、1 GiB、levels=1,4,16。证据为 `E/E4/FC/r{1,2,3}/{samples,checks}.jsonl`、同轮 server.log 与 `H/memory-coverage.csv`。零值已从报告的实例内存分布中剔除，原始 samples.jsonl 保留。

- 附录用相同三个 N 档各跑三轮，再次得到 63/63 个已校验、原探针 PSS 为零的子实例。同一时刻根据工具盘 destination、该 server 直接子进程的 cwd 以及 API socket 唯一匹配 VMM，独立读取得到 63 个非零 PSS。N=1、4、16 的每实例中位数分别为 1,093.9、320.9、114.4 MiB（n=3、12、48）。证据在 `X/fc-fork-memory-b*/FC/r1/fork-memory.jsonl`。

## P3-012　原矩阵分析生成 88 组 FC 汇总，跨后端比值表中没有 FC

- 组件为 `scripts/benchmark/analyze.py`。对正式矩阵 E1、E3、E4、E6、E9 的三个 profile 各三轮执行一次原分析，基准选择 CT-runc-u。分析退出 0，checks.csv 没有失败行。summary.csv 有 390 行数据，包括 88 行 FC；ratios.csv 的 148 行全部为 CT-share-u 对 CT-runc-u。
- `analyze.py:23–25` 将 runtime 加入参数列表，`:54–56` 按参数构造分组键，`:103–107` 用完全相同的参数从基准查找分组。E1 同一工况的 FC 样本把 runtime 记为 firecracker、容器记为 runc。以冷启动到可用为例，同一份样本算得 FC / CT-runc-u 的 p50 比为 2.3668，原比值表中缺少该项。
- 复现入口与本轮 45 个输入文件组在 `E/matrix-sources.txt`、`E/analyze-exit` 及 `scripts/bench/8h/retest-1614/matrix-report.sh`。原分析文件为 `E/summary/{summary,ratios,checks}.csv`。补充统计按相同工作负载和测量条件匹配，并剔除已识别的无效观测，得到 72 行 FC 比值；见 `H/matched-ratios.csv`、`H/excluded-observations.csv`。任务书未列此项。

## P3-013　E13 的 reset 全部返回 503 时仍报告正吞吐并退出 0

- 组件为 RL E13 的失败记账。使用原 bench.main、E13 和 Recorder，令准备返回现成的样例快照，将三次 launch reset、三次 cold reset 均替换为约 20 ms 后返回 503 的本地响应。三个独立进程均记录 6 次失败 reset、0 个完成 episode、0 项独立检查，主入口退出码均为 0。两种模式每轮的 episodes_per_h 都为正、标记 ok=true。这些吞吐值来自夹具。
- 复现入口为 `scripts/bench/8h/repro/r1614/episode_counts.py`，参数 1、2 或 3 对应独立输出目录；已有的轮次再次执行时使用新的 replay 子目录。原始 `samples.jsonl`、`checks.jsonl` 与实测的返回码在 `X/e13-accounting/r{1,2,3}/`，运行记录在同级 `driver.log`。实际已转换镜像的 E13 补测中，三个后端均产生了全部 23 个 episode 样本。
- `scripts/benchmark/aenvbench/rl.py:345–347` 对非 201 的 reset 记录失败样本后继续，`:357` 的吞吐分子使用配置的尝试数。Recorder 的 sample 路径在 `aenvbench/record.py:87–97`，只有 `:99–102` 的 check 增加失败断言数。主入口按异常和失败断言数计算退出码，见 `scripts/benchmark/bench.py:114–119`。任务书未列此项。

## 已知现象复核

任务书列出的两个 volume lib 失败本轮未复现。完整 lib 测试运行 1 次，结果 1180 通过、0 失败、7 忽略。证据为 `A/agentenv-lib.log`。
