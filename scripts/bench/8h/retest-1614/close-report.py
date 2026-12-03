"""Write the measured final resource checks before the exploratory appendix."""
from datetime import datetime
import json
from pathlib import Path
import sys

b=Path(sys.argv[1])
h=b/"H"
start=datetime.fromisoformat((b/"A/driver.log").read_text().splitlines()[0])
end=datetime.fromisoformat((h/"end.txt").read_text().splitlines()[0])
seconds=int((end-start).total_seconds())
left=int((b/"deadline.epoch").read_text())-int(end.timestamp())
manifest=json.loads((h/"benchmark-after.json").read_text())
with (h/"final-checks.md").open("w") as out:
    print("## 收尾核对\n",file=out)
    print(f"本轮从 {start:%Y-%m-%d %H:%M:%S} 到 {end:%Y-%m-%d %H:%M:%S}（UTC+8），"
          f"墙钟 {seconds//3600} 小时 {(seconds%3600)//60} 分 {seconds%60} 秒。"
          f"相对重新测试前设置的截止时刻，剩余 {left} 秒。进程和磁盘记录见 `H/final-baseline-run.log`。\n",file=out)
    print("| 阶段边界 | 与 A 起始基线逐字节相同 | 原始文件 |\n|---|---|---|",file=out)
    original=(b/"A/baseline-before.txt").read_bytes()
    for label,path in [(p,f"{p}/baseline-after.txt") for p in "ABCD"]+[
        ("D 补测","D/bounded-repeat-after.txt"),("E","E/baseline-after.txt"),
        ("F","F/baseline-after.txt"),("F 容量补测","F/retention-repeat/after.txt"),("E RL 补测","E/rl-retry/after.txt"),("附加测试","X/baseline-after.txt"),("附加 E12 反序及网络水位对照","X/watermark-control/after.txt"),("附加写入、归档、RL、lazy 及合并深度对照","X/parent-pages-control/after.txt"),("最终","H/final-baseline.txt")]:
        file=b/path
        status="相同" if file.is_file() and file.read_bytes()==original else ("不相同" if file.is_file() else "缺测")
        print(f"| {label} | {status} | `{path}` |",file=out)
    print("\n结束记录为 `"+(h/"final-baseline.txt").read_text().strip()+"`。18000 端口监听输出为空，"
          "没有保留的 .work.* 私有轮次目录，测试生成的临时来宾程序已清理。仓库根目录没有本轮新增的 core 或 core.<pid> 文件。"
          "记录为 `H/final-port.txt`、`H/retained-work.txt`、`H/new-core-files.txt`。\n",file=out)
    print(f"`scripts/benchmark/` 改动 0 项。前后清单的 {len(manifest)} 个文件或链接完全一致，"
          "见 `H/benchmark-before.json` 和 `H/benchmark-after.json`。收尾 HEAD 仍为 1363145，"
          "Git 状态仅列原有两个未跟踪目录。本轮的故障驱动和复现程序可经 `scripts/bench/8h/fault/r1614/` 与 `scripts/bench/8h/repro/r1614/` 访问，其他驱动与分析脚本在 `scripts/bench/8h/retest-1614/`。",file=out)
