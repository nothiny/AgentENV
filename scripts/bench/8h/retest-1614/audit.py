"""List all planned round results, including missing or interrupted round directories."""
import csv
from pathlib import Path
import sys

base = Path(sys.argv[1])
out = base / "H"
profiles = ("FC", "CT-runc-u", "CT-share-u")
checks = []


def expect(group, phase, tag, modes, repeats):
    for mode in modes:
        for repeat in range(1, repeats+1):
            path = base / phase / tag / mode / f"r{repeat}"
            status = path / "exit-status"
            checks.append((group, str(path.relative_to(base)),
                           status.read_text().strip() if status.is_file() else "缺失"))


for tag in ("container-mount-drive","container-pause-seal","container-restore",
            "persist-paused-record","publish-rootfs-delay","restack-rewrite-config"):
    expect("C 六个注入点","C",tag,["CT-share-u"],1)
for tag in ("mount-control","mount-repeat","crash-retry"):
    expect("C 复查和崩溃矩阵","C",tag,["CT-share-u"],1)
expect("D 限制活跃数的长稳","D","E14",["CT-runc-u","FC"],1)
expect("D 限制活跃数的长稳","D","E14-bound",["CT-share-u"],1)
expect("D 原调度中止轮","D","E14",["CT-share-u"],1)
for tag in ("E1","E3","E4","E6","E9"):
    expect("E 完整矩阵","E",tag,profiles,3)
expect("E 冷启动无 userns 对照","E","E1-no-userns",["CT-runc"],3)
for tag in ("C10-current-two","C10-old-two"):
    expect("E 两次全写的历史对照","E",tag,["CT-share-u"],3)
for tag in ("E5-current","E5-before","E5-old-criu"):
    expect("E5 三版本 50 轮","E",tag,["CT-share-u"],1)
for tag,profile in (("E5-fc","FC"),("E5-runc","CT-runc-u")):
    expect("E5 后端对照","E",tag,[profile],1)
for tag in ("E3-concurrency8","E3-concurrency32","C10-store"):
    expect("E 并发及保留快照","E",tag,["CT-share-u"],1)
for tag in ("E11","E13"):
    expect("E RL 短跑","E",tag,profiles,1)
expect("E RL 镜像准备","E","rl-seed-prep",["CT-share-u"],1)
for tag in ("E11-cached","E13-cached"):
    expect("E RL 已转换缓存补测","E",tag,profiles,1)
for tag in ("crash-merge-window","flatten0","flatten1","overlap","merge-correctness","small-cache","kept-merges"):
    expect("F 专项 bench","F",tag,["CT-share-u"],1)
expect("F 第九条合并容量补测","F","kept-merges-small-ninth",["CT-share-u"],1)
expect("F 专项 bench","F","shared-off",["CT-runc-u"],1)
for tag in ("lazy","lazy-small","lazy-old"):
    p=base/"F"/tag/"exit-status"
    checks.append(("F 跨节点 lazy",f"F/{tag}",p.read_text().strip() if p.exists() else "缺失"))

with (out/"coverage-audit.csv").open("w") as f:
    writer=csv.writer(f)
    writer.writerow(("group","relative_path","exit"))
    writer.writerows(checks)
with (out/"coverage-audit.md").open("w") as f:
    print("| 已排定的数据组 | 有退出码 / 计划轮数 | 退出 0 | 非零退出（码×次数） |",file=f)
    print("|---|---:|---:|---|",file=f)
    for group in dict.fromkeys(row[0] for row in checks):
        statuses=[status for g,_,status in checks if g==group]
        bad=sorted(set(statuses)-{"0","缺失"})
        print(f"| {group} | {len(statuses)-statuses.count('缺失')} / {len(statuses)} | {statuses.count('0')} | "
              +("、".join(f"{code}×{statuses.count(code)}" for code in bad) or "—")+" |",file=f)
    print("\n逐轮路径和退出码见 `H/coverage-audit.csv`。C 的首版 crash 命令在重启前退出 125，另存于 C/crash 和 C/initial-dispatch。C 的定点合并补测使用 F/crash-merge-window 的同一批样本。",file=f)
