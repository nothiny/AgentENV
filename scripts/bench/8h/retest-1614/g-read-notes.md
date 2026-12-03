# 代码检查记录

代码版本为 1363145。下列行号指该版本的文件，CRIU 行号按仓库中的补丁文件计算。

| 检查 | 代码记录 | 可核对的运行数据 |
| --- | --- | --- |
| 两把沙箱互斥锁 | mod.rs:2104、2158、2268 的 adopt_merge、start_flatten、shared_parent 均先取 flat_parent，再取 dump_lease。adopt_merge 持有两把锁时读取各层 share-id，并可同步调用 relink。链有多少文件、文件系统是否回退到 copy，都会影响持锁区间内的工作量。没有单独的锁等待计时。 | E5 server.log 记录采纳耗时。计时在取得两把锁之后开始，覆盖后续文件系统操作；日志没有记录取得这两把锁之前的等待。 |
| 后台合并及沙箱退出 | mod.rs:2191–2196 将源 lease 移入 spawn_blocking，flatten 完成后 drop。dumps.rs:97 的 end_merge 在释放 merges 锁后 drop 淘汰的 lease。dumps.rs:707 的 flatten 用单独的 merge_turn 串行化节点的 merge-images 调用。 | C 的 SIGKILL 记录，F 的分支校验与第九条合并。 |
| 缓存目录与活跃引用 | dumps.rs:528–530 在映射锁内增加 holders。evict 只选 holders 为零且已初始化的 entry，先更名后在映射锁外移除目录。linked_entry 的 bytes 记作零。目录外的硬链接与稀疏文件会影响 du 和物理占用的关系。 | F/small-cache，G/cache-size.json，D 的资源序列。 |
| 初始化失败 | dumps.rs:517–532 先在 HashMap 登记 entry。545–547 的初始化错误触发 Hold::drop 减少 holders，791–803 对未初始化 entry 直接 continue。连续不同 cache key 初始化失败后，表项没有从这条清理路径移走。GDB 在现有单测第一次失败后读到底层有 1 个表项，然后同一 key 重试成功。 | G/cache-metadata-debug.txt。单 key 已观测，多 key 的长期驻留量未测。见 P1-001。 |
| lazy 层读取中断 | dumps.rs:445–449 创建唯一 staging 路径，后续 ranged read 或长度检查失败以 ? 返回，493–496 的 rename 只在读取成功后执行。与 unpack 失败的显式删除分支不同。 | 未复现、推断。重启启动清理在 mod.rs:270–278。 |
| 域标签 | dumps.rs:340、350 对 chain 及 layer 键加入 scope。节点合并表的查询使用 share-id；dumps.rs:61 的 NodeRestores::merge_of 参数只含各层名称。另有 mod.rs:2909–2915，登记快照 dump 时用 scoped key，紧接的 acquire 使用 dump_id。两处代码的键构造不同。 | B 的常规隔离套件用标准 API 检查映射文件身份。未做跨域绕过复现，未测到跨域数据读取。 |
| 页跟踪 | 0001 的 share_stamp_load 与 share_task_trusted 核对父 share-id、真实 PID、虚拟 PID、启动时间。0005 第 116 行的 share_parent_has 在可信且 soft-dirty 未置位时检查父 pagemap 是否含地址。0004 按 VMA 边界区分 root 映射与上层覆盖。 | F 使用普通同域分支写入，先在宿主测试进程保存 fingerprint，再比对后代逐页校验。已有 criu.sh 含 holes、不同 VMA 及 PID 身份用例。 |
| userns、network lock 与 discard guard | 0002 提供 userns 基准恢复逻辑；0003 改动 network-lock 的 RPC 配置分支。0001 第 894–1005 行包含按映射区间处理 MADV_DONTNEED 的过滤器。 | B 的 isolation 与 multinode-chain 的普通配置检查。E 的 N=32 时间字段来自 server 的日志。 |

### CRIU 边界条件

| 补丁与源位置 | 代码处理 | 本轮运行覆盖 |
|---|---|---|
| 0001 第 564、607 行 | share-stamp 读取和对当前任务的信任判断是两个步骤，增量判定再使用 soft-dirty。 | C 的恢复锚点保留了外部 fingerprint；F 的共享祖先与重叠捕获另做逐页核对。 |
| 0002 第 41–60 行 | 没有基址或映射范围为空时返回；其余范围保留与最小父 ID 的偏移，并检查上界。 | B 的 isolation 两种驱动配置各 39 项，套件内部切换配置。空映射表和上界分支没有单独命中计数。 |
| 0003 第 17–18、32、44 行 | 在比较 restore 子命令前检查 argv 与 optind，增加 network_lock_rpc_config 的特性探测。 | 当前版本启动日志记录 skip；N=32 数据为整个恢复流程，未单独测量这一个分支。 |
| 0004 第 146–196、209–246 行 | 根层与当前层相同、或根层为 lazy 时跳过预映射。连续范围截断到当前 VMA 的末端；根层缺页时转到后续范围。覆盖层通过 read_pages 恢复。 | B 的直接 CRIU adjacent、holes 用例在恢复设置时钟偏移时失败。成功运行的 server 工作集检查与这些直接用例分别记录。 |
| 0005 第 161–220 行 | 打开 pagemap 失败直接返回错误；已打开时，advance 返回 0 会结束循环。按块读取和写出页，成功路径记录总页数，包括可为 0 的计数。 | B 的 lazy 合并失败发生在 raw image fd；独立的合法零页 pagemap 合并未单测。 |
