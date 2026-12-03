"""PSS and anonymous footprint in the original N=32 runs and the version-matched follow-up."""
from collections import defaultdict
from pathlib import Path
import csv
import json
import statistics
import sys

b=Path(sys.argv[1])
h=b/"H"
def rows(p):
    if p.is_file():
        for line in p.open(errors="replace"):
            try:yield json.loads(line)
            except ValueError:continue

def median(v):
    return statistics.median(v) if v else None

def fmt(v):
    return "—" if v is None else f"{v:.2f}"

metrics=("pss_mib","rss_mib","private_mib","anon_mib","image_mapped_mib","launch_all_ms")
records=[]
for label,root in [("本轮",b/"E")]+[(s,b.parent/s) for s in
        ("perf-1130","perf-1201-A","perf-1201-final/old","perf-1201-final/new")]:
    for rd in sorted((root/"E3/CT-share-u").glob("r*")):
        if not (rd/"env.json").is_file():continue
        env=json.loads((rd/"env.json").read_text())
        groups=defaultdict(list)
        for r in rows(rd/"samples.jsonl"):
            if r.get("ok") and not r.get("warmup") and r.get("n")==32 and r["metric"] in metrics:
                groups[r["metric"]].append(r["value"])
        records.append((label,rd.name,len(groups["pss_mib"]),*[median(groups[k]) for k in metrics],
                        env.get("args",{}).get("mib"),env["uptime"],env.get("commit"),
                        env.get("criu_binary_sha256"),str(rd.relative_to(b.parent))))
with (h/"pss-history.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("collection","round","pss_n",*metrics,"configured_mib","load","commit","criu_sha","raw"))
    w.writerows(records)
with (h/"pss-matrix.md").open("w") as f:
    print("每行是 CT-share-u、1 GiB、N=32 的一次独立批次。PSS、private、anon 和映射 RSS 是逐实例中位数，单位 MiB。映射 RSS 按 smaps 中保留 pages-*.img 路径的映射计数；同一页也可能贡献 Anonymous，不能把这两列直接相加。\n",file=f)
    print("| 数据 | 轮 | PSS 样本数 | PSS | 全部 RSS | private | anon | 镜像映射 RSS | 整批校验 ms |\n|---|---|---:|---:|---:|---:|---:|---:|---:|",file=f)
    for record in records:
        if record[0] not in ("本轮","perf-1201-final/new"):continue
        print("| "+" | ".join([*record[:2],str(record[2]),*(fmt(v) for v in record[3:9])])+" |",file=f)
    print("\n另外三个历史集合及各轮 CRIU 哈希、commit 字段、负载见 `H/pss-history.csv`。原始明细为各轮 samples.jsonl。",file=f)

captures=[]
for rd in sorted((b/"E/E3/CT-share-u").glob("r*")):
    events=[r.get("fields",{}) for r in rows(rd/"server.log")]
    archives=[e for e in events if e.get("message")=="container snapshot dump archived"]
    takes=[e for e in events if e.get("message")=="container captured for a snapshot"]
    if len(archives)!=1 or len(takes)!=1 or archives[0].get("container")!=takes[0].get("container"):
        continue
    samples=list(rows(rd/"samples.jsonl"))
    anon=[median([r["value"] for r in samples if r["metric"]=="anon_mib" and r.get("n")==n and r["ok"]]) for n in (1,8,32)]
    data=archives[0];take=takes[0]
    captures.append((rd.name,data["archive_bytes"]/2**20,take["pre_dump_ms"],take["frozen_ms"],data["pack_ms"],*anon,str(rd.relative_to(b))))
with (h/"pss-capture.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("round","archive_mib","pre_dump_ms","frozen_ms","pack_ms","anon_n1_mib","anon_n8_mib","anon_n32_mib","raw"))
    w.writerows(captures)
if captures:
    with (h/"pss-matrix.md").open("a") as f:
        print("\n三个 N 档依次使用同一份源快照，三轮分别重新生成快照。下表把每轮唯一的源 capture 与同一 sandbox 的 archive 日志匹配。"
              "三次均执行了 pre-dump，shared_parent=false，压缩为 None。各 N 档的 anon 为实例中位数。\n",file=f)
        print("| 轮 | 归档 MiB | pre-dump ms | 冻结 ms | 打包 ms | anon N=1 MiB | anon N=8 MiB | anon N=32 MiB |\n|---|---:|---:|---:|---:|---:|---:|---:|",file=f)
        for r in captures:print("| "+" | ".join([r[0],*(fmt(v) for v in r[1:-1])])+" |",file=f)
        if len(captures)==3:
            reference=captures[1]
            for r in (captures[0],captures[2]):
                print(f"\n{r[0]} 相对 {reference[0]} 的归档多 {r[1]-reference[1]:.2f} MiB，"
                      f"在 N=1 时匿名内存已多 {r[5]-reference[5]:.2f} MiB，N=32 时多 {r[7]-reference[7]:.2f} MiB。",file=f)
        print("\n服务报告整个归档的长度。原轮没有保存逐层页面分布，造成两者同时变化的具体页未做逐页归因。见 `H/pss-capture.csv`。",file=f)
follow=[]
for rd in sorted((b/"X").glob("pss-b*-*/*/r1")):
    tag=rd.parents[1].name
    _,block,version=tag.split("-")
    checked={r["sandbox"] for r in rows(rd/"checks.jsonl") if r["check"]=="launch verifies" and r["ok"]}
    members={r["sandbox"] for r in rows(rd/"samples.jsonl")
             if r["metric"]=="pss_mib" and r.get("n")==32}
    checked.intersection_update(members)
    if len(checked)!=32:continue
    by=defaultdict(list)
    inodes=defaultdict(set)
    for r in rows(rd/"mapping-composition.jsonl"):
        if r["sandbox"] not in checked or r["unreadable"] or not r["total_kib"].get("Pss"):continue
        stage=r["sample"]
        total=r["total_kib"];img=r["image_kib"]
        for k,v in (("pss",total["Pss"]),("total_anon",total.get("Anonymous",0)),
                    ("image_rss",img.get("Rss",0)),("image_anon",img.get("Anonymous",0)),
                    ("image_private_dirty",img.get("Private_Dirty",0)),("image_shared_clean",img.get("Shared_Clean",0)),
                    ("image_huge",img.get("AnonHugePages",0)),("image_file_pmd",img.get("FilePmdMapped",0))):
            by[stage,k].append(v/1024)
        inodes[stage].update(map(tuple,r["image_inodes"]))
    for stage in ("first","after_2s"):
        fields=("pss","total_anon","image_rss","image_anon","image_private_dirty","image_shared_clean","image_huge","image_file_pmd")
        follow.append((version,block,stage,len(by[stage,"pss"]),*(median(by[stage,k]) for k in fields),
                       len(inodes[stage]),str(rd.relative_to(b))))
with (h/"pss-followup.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("version","block","observation","n","total_pss_mib","total_anon_mib","image_rss_mib",
                "image_anon_mib","image_private_dirty_mib","image_shared_clean_mib","image_anon_huge_mib","image_file_pmd_mib","distinct_image_inodes","raw"))
    w.writerows(follow)
with (h/"pss-followup.md").open("w") as f:
    if follow:
        print("### 32 路共享页 PSS 的版本对照\n",file=f)
        print("固定 CT-share-u、1 GiB、N=32、恢复许可数 8，每轮重新生成快照，常驻源实例另计。每个区组轮换三个版本的顺序，共六种排列。另有一轮同版本的 sequence 对照，交替放在三个版本之前、之后，沿用主矩阵的 N=1、8、32 顺序。待 32 个实例全部校验通过，逐实例读专属 cgroup 进程的 smaps，分别累加全部 VMA 和标有 pages-*.img 文件名的 VMA；完成一次全批扫描后静置 2 秒再读一遍。下表每行给出一次独立批次的实例中位数（MiB）。\n",file=f)
        print("| 版本 | 区组 | 首次完整实例数 | 全部 PSS | 镜像 RSS | 镜像内 Anonymous | 镜像内 Private_Dirty | 镜像 inode 数 | 第二次 PSS |\n|---|---|---:|---:|---:|---:|---:|---:|---:|",file=f)
        for r in follow:
            if r[2]!="first":continue
            second=next((q[4] for q in follow if q[:2]==r[:2] and q[2]=="after_2s"),None)
            print("| "+" | ".join([r[0],r[1],str(r[3]),*(fmt(r[i]) for i in (4,6,7,8)),str(r[12]),fmt(second)])+" |",file=f)
        print("\ncurrent 为 1363145 + 新 CRIU，previous 为 a9023b5 + 同一新 CRIU，oldcriu 为 1363145 + pre0003。这三组直接启动 N=32，sequence 与 current 的二进制相同，但先在同一源快照上完成并清理 N=1 和 8 的批次。inode 数按设备号与 inode 在该批去重。详细内存分类、第二次扫描与数据目录见 `H/pss-followup.csv`。",file=f)
        first={(r[0],r[1]):r[4] for r in follow if r[2]=="first" and r[3]==32}
        paired=[]
        for block in sorted({k[1] for k in first}):
            current=first.get(("current",block))
            sequence=first.get(("sequence",block))
            if current is not None and sequence is not None:
                paired.append((block,sequence-current))
        if paired:
            print("\n同一区组内，先启动 N=1、8 再测 N=32 与直接测 N=32 的首遍 PSS 中位数之差"
                  "（前者减后者，MiB）："+"、".join(f"{block} {delta:+.2f}" for block,delta in paired)+"。",file=f)
