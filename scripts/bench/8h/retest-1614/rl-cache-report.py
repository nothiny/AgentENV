"""Keep original network-backed trials and private-cache RL retries distinct."""
import json
from pathlib import Path
import sys

base=Path(sys.argv[1])
h=base/"H"
def rows(rd, name):
    file=rd/name
    if file.exists():
        for line in file.open():
            try:yield json.loads(line)
            except ValueError:continue

def outcome(rd):
    rc=rd/"exit-status"
    if not rc.is_file():return "—", "—", "—"
    checks=list(rows(rd,"checks.jsonl"))
    err=next((c.get("error","") for c in checks if not c["ok"]),None)
    if err:err=err.replace("|","／").replace("\n"," ")[:150]
    return rc.read_text().strip(),f"{sum(bool(c['ok']) for c in checks)}/{len(checks)}",err or "—"

if not (base/"E/E11").exists():raise SystemExit()
with (h/"rl-retry.md").open("w") as f:
    print("原轮沿用任务的 docker.io/library/python:3.12 和基准框架的镜像缓存种子。普通 create 的客户端截止为 600 秒，HTTP 0 表示未收到 HTTP 响应。\n",file=f)
    print("| 工况 | profile | 原轮退出 | 原轮检查通过/总数 | 首条失败 | 补测退出 | 补测检查通过/总数 | 补测首条失败 |\n|---|---|---:|---:|---|---:|---:|---|",file=f)
    for exp in ("E11","E13"):
        for profile in ("FC","CT-runc-u","CT-share-u"):
            orig=base/"E"/exp/profile/"r1"
            retry=base/"E"/(exp+"-cached")/profile/"r1"
            print("| "+" | ".join([exp,profile,*outcome(orig),*outcome(retry)])+" |",file=f)
    print("\nE13 的正常执行不写独立 checks 条目。补测的 0/0 表示无独立断言；各模式的 reset、episode 及删除成功状态记录在 samples.jsonl，计数和分布列在上下两表。",file=f)
    source=h/"rl-seed-source.json"
    if source.is_file():
        ref=json.loads(source.read_text())
        print(f"\n私有镜像缓存来自已退出的独立服务轮 `{ref['source']}`，只复制 image-cache。"
              f"记录的镜像 manifest 为 `{ref['digest']}`。每次补测都在新的私有目录中复制该种子，"
              "使用原 regctl 和原题同一份任务文件，用户态 Git 仍以 developer 运行。"
              "补测的首次镜像准备条件与原轮不同。原始输出及开始和结束负载见 `E/{E11,E13}-cached/<profile>/`。",file=f)
    manifest=base/"E/rl-seed-prep/CT-share-u/r1/verified-image.json"
    if manifest.is_file():
        m=json.loads(manifest.read_text())
        print(f"\n准备种子时，逐一核验 linux/amd64 的 {m['layers']} 个压缩层"
              f"（合计 {m['compressed_layer_bytes']/2**20:.2f} MiB）、config 和 manifest 的 SHA-256。"
              "仅在准备轮把该精确摘要的外部 image copy 重定向到私有 OCI 目录，由原版 regctl 复制。"
              "镜像转换、首次运行 Python 和缓存写入由原服务完成。证据为 `E/rl-input/registry-manifest.json`、"
              "`E/rl-seed-prep/CT-share-u/r1/{verified-image.json,source-substitution.txt,server.log}`。",file=f)
    if (h/"rl-seed-inventory.csv").exists():
        print("\n22:39 左右，原种子的 commits 一级目录有 4 个条目，已转换种子有 11 个。两者 configs 的一级条目分别为 46、48 个，"
              "名称包含该完整 manifest 哈希的分别为 0、2 个。这是对两个种子目录的采样，未读取凭据。实测 UTC 和各目录计数见 `H/rl-seed-inventory.csv`。",file=f)
