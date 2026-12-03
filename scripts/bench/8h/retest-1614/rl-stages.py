"""Compare matching RL tasks, separating preparation, launch and replay."""
from collections import defaultdict
import csv
import json
from pathlib import Path
import statistics
import sys

root = Path(sys.argv[1])
output = root / "H"
cold = defaultdict(list)
series = defaultdict(list)
groups = defaultdict(list)
for period, folder in (("此前", root.parent/"rl-2026-12-02/main"), ("本轮", root/"E")):
    for path in sorted(folder.glob("E1[13]*/*/r*/samples.jsonl")):
        tag=path.parents[2].name
        if tag not in ("E11","E13","E11-cached","E13-cached"):continue
        work=tag.split("-")[0]
        if period=="本轮":
            retry=folder/(work+"-cached")/path.parent.parent.name/path.parent.name/"exit-status"
            use_retry=retry.exists() and retry.read_text().strip()=="0"
            if use_retry!=tag.endswith("-cached"):continue
        profile = path.parent.parent.name
        experiment = work
        for line in path.open(errors="replace"):
            try:
                row = json.loads(line)
            except ValueError:
                continue
            name = row["metric"]
            if (experiment == "E13" and row.get("mode") == "cold" and name == "reset_ms" and row["ok"] and isinstance(row["value"],(int,float))):
                cold[profile,period].append(row["value"])
            if not row["ok"] or row["warmup"] or not isinstance(row["value"], (float, int)):
                continue
            group = str(row.get("G", row.get("mode", "")))
            task = row.get("task", "")
            metrics = {"prepare_ms", "t_first_action_ms", "t_all_started_ms", "group_wall_s",
                       "rollout_wall_s", "step_ms", "steps_per_s", "reset_ms", "episode_s", "episodes_per_h"}
            if name not in metrics:
                continue
            series[experiment, profile, group, task, name, period].append(row["value"])
            groups[experiment, profile, group, name, period].append(row["value"])
            if name == "rollout_wall_s":
                for field in ("eval_ms","exec_ms"):
                    if isinstance(row.get(field), (float,int)):
                        series[experiment, profile, group, task, field, period].append(row[field])
                        groups[experiment, profile, group, field, period].append(row[field])

with (output/"rl-stage-comparison.csv").open("w") as f:
    w=csv.writer(f)
    w.writerow(("experiment","profile","G_or_mode","task","metric","previous_n","previous_median","fresh_n","fresh_median"))
    for key in sorted({k[:-1] for k in series}):
        vals=[series[key+(period,)] for period in ("此前", "本轮")]
        w.writerow((*key,*[number for data in vals for number in (len(data), statistics.median(data) if data else None)]))

def pair(exp, profile, group, metric, divisor=1):
    a,b=(groups[exp,profile,group,metric,p] for p in ("此前","本轮"))
    if not a or not b:
        return "—"
    return f"{statistics.median(a)/divisor:.2f} / {statistics.median(b)/divisor:.2f}"

with (output/"rl-stages.md").open("w") as f:
    print("以下各格均为此前 / 本轮的中位数。有成功私有缓存补测的 profile 使用补测数据，原始超时和两次尝试的样本数见上表。E11 的组计时从同批提交 launch 开始，第一和最后一个动作均在来宾执行一次 echo 后计时；回放、奖励评测及释放实例位于不同计时边界。prepare 单独运行且不计入 group_wall_s。\n",file=f)
    print("| profile | G | 末次动作 s | 回放单实例 s | 单步 ms | 奖励评测 ms | 步/s | 任务准备 s |\n|---|---:|---:|---:|---:|---:|---:|---:|",file=f)
    for profile in ("FC","CT-runc-u","CT-share-u"):
        for group in ("8","16"):
            cells=[pair("E11",profile,group,metric,scale) for metric,scale in
                   (("t_all_started_ms",1000),("rollout_wall_s",1),("step_ms",1),("eval_ms",1),("steps_per_s",1))]
            print("| "+" | ".join([profile,group,*cells,pair("E11",profile,"","prepare_ms",1000)])+" |",file=f)
    print("\nE13 的快照 reset 计到 launch 返回，cold reset 还包含来宾初始化和任务 setup。在默认 20 次样本下，launch 20 次中前两次不纳入 reset 分布，cold 3 次中只有最后一次纳入。episode_s 的原始样本包含前两次，episodes_per_h 是各模式仅一次的整组读数。\n",file=f)
    print("| profile | 模式 | episode_s 此前 / 本轮 | episodes/h 此前 / 本轮 |\n|---|---|---:|---:|",file=f)
    for profile in ("FC","CT-runc-u","CT-share-u"):
        for group in ("cold","launch"):
            print("| "+" | ".join([profile,group,*[pair("E13",profile,group,k) for k in ("episode_s","episodes_per_h")]])+" |",file=f)
    print("\nE13 cold 的整组吞吐包含三次 reset，reset 中位数只取第三次。按原始顺序，单位 ms。\n",file=f)
    print("| profile | 此前三次 cold reset | 本轮三次 cold reset |\n|---|---|---|",file=f)
    for profile in ("FC","CT-runc-u","CT-share-u"):
        cells=[" / ".join(f"{v:.1f}" for v in cold[profile,period]) or "—" for period in ("此前","本轮")]
        print("| "+" | ".join([profile,*cells])+" |",file=f)
    if all(len(cold[p,"本轮"])==3 for p in ("FC","CT-runc-u","CT-share-u")):
        print("\n此前三种后端的第一个 cold reset 均超过 3 秒，补测均低于 0.55 秒。这一次首轮会进入每小时 episode 数的分母。"
              "E11 的 CT-runc-u 在 G=8 时整组从 1.46 s 增至 2.70 s，最后一个实例完成首次动作从 0.88 s 增至 1.55 s，"
              "单实例回放从 0.67 s 增至 1.04 s。CT-share-u 的 G=16 整组从 1.82 s 增至 2.77 s，对应的两个阶段分别从 1.05 s 增至 1.57 s、0.77 s 增至 1.17 s。"
              "并发阶段彼此重叠。每个 G 和配置在两个时期各只有一批，镜像准备条件和当时主机负载也有差异。",file=f)
    print("\n原始任务、指标和逐任务样本数见 `H/rl-stage-comparison.csv`。",file=f)
