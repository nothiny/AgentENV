"""Write the C1–C11 evidence table and the original workloads' load ranges."""
from collections import defaultdict
import json
import re
from metrics import base, dest, loads, pct, quant, rows, values

share = "CT-share-u"
fc = "FC"


def metric(tag, profile, name, **filters):
    a = values(tag, profile, name, **filters)
    return f"{quant(a,.5):.2f} (n={len(a)})" if a else "缺测 (n=0)"


def group(tags):
    observations=[]
    for (tag, _, _), line in loads.items():
        if tag in tags:
            match=re.search(r"load average[s]?:\s*([0-9.]+)", line)
            if match: observations.append(float(match.group(1)))
    return f"{min(observations):g}–{max(observations):g}" if observations else "—"


def emit(index, old, new, definition, tags, path, f):
    print("|", " | ".join((index,old,new,definition,group(tags),path)), "|",file=f)


with (dest/"claims.md").open("w") as f:
    print("| 声明 | 原数字 | 此轮复测 | 测量口径 | 轮首 1 分钟 load 范围 | 证据 |",
          "|---|---|---|---|---:|---|",sep="\n",file=f)
    ts=["E1-no-userns","E1"]
    m=" / ".join(metric(t,p,"create_ready_ms") for t,p in [(ts[0],"CT-runc"),(ts[1],"CT-runc-u"),(ts[1],fc)])
    emit("C1","170 / 169 / 420 ms",m,"CT-runc、CT-runc-u、FC。create 至首次 exec true，p50，排除前三次预热，ms",ts,"E/E1*/*/r*/samples.jsonl",f)
    for index,old,name,nn,unit,description in [
        ("C2","391 / 1227 ms","launch_all_ms",1,"ms","N=1，从并发批开始至工作集逐页校验完成"),
        ("C3","37 / 72 MiB","pss_mib",32,"MiB","N=32，校验后逐实例 smaps_rollup 的 PSS；容器按 cgroup 内 PID 加总，FC 用 VMM 进程"),
        ("C4","2.63 / 1.51 s","launch_all_ms",32,"ms","N=32，从同批开始至最后一个实例通过逐页校验")]:
        m=" / ".join(metric("E3",p,name,n=nn) for p in [share,fc])
        emit(index,old,m+" "+unit,description+"，CT-share-u / FC，p50",["E3"],"E/E3/*/r*/samples.jsonl",f)
    m="，".join(label+" "+" / ".join(metric("E4",p,key,n=1) for p in [share,fc])
               for label,key in [("校验","fork_all_ms"),("请求","fork_ms")])
    emit("C5","校验 763 / 1233；请求 577–645 / 135 ms",m,"N=1，父到子校验及 fork 请求各自的 p50，CT-share-u / FC，ms",["E4"],"E/E4/*/r*/{samples,checks}.jsonl",f)
    m="，".join(f"N={n} {metric('E4',share,'fork_frozen_ms',n=n)}" for n in (1,4,16))
    emit("C6","279–298 ms",m,"CT-share-u，来自 full-fork capture 日志的 frozen_ms，各组 p50",["E4"],"E/E4/CT-share-u/r*/server.log",f)
    ts=["E5-current","E5-fc"]
    m="，".join(key+" "+" / ".join(metric(t,p,key) for t,p in zip(ts,[share,fc])) for key in ["pause_ms","resume_ms"])
    emit("C7","CT 470–493 / 354 ms；FC 279 / 112 ms",m,"1 GiB，每轮写 1%，同一沙箱 API p50，CT-share-u / FC，ms",ts,"E/E5-{current,fc}/*/r1/samples.jsonl",f)
    series=sorted(rows["E5-current",share,"resume_ms"],key=lambda r:r["iteration"])
    a=[r["value"] for r in series]
    m=(f"范围 {min(a):.1f}–{max(a):.1f} ms (n={len(a)})，首/末 10 轮 p50 {quant(a[:10],.5):.1f}/{quant(a[-10:],.5):.1f} ms" if a else "缺测 (n=0)")
    flag=rows["E5-current",share,"pause_capture_ms"]
    m+=f"，shared_parent=false {sum(r.get('shared_parent') is False for r in flag)} / 有标记 {sum(isinstance(r.get('shared_parent'),bool) for r in flag)}"
    emit("C8","50 轮 resume 310–440 ms，无整份重新 dump",m,"排除前两次预热；整份 dump 的 MAX_DEPTH 日志另列",["E5-current"],"E/E5-current/CT-share-u/r1/；H/merge-messages.json",f)
    m="，".join(metric("E6",share,key,kind="pause",permille=10)+" "+unit
               for key,unit in [("dump_top_mib","MiB"),("capture_ms","ms")])
    emit("C9","约 13 MiB / 326 ms",m,"1 GiB，写 10‰ 后 pause，顶层 pages 文件长度与服务端 capture_ms 分列 p50",["E6"],"E/E6/CT-share-u/r*/samples.jsonl",f)
    ts=["C10-current-two","C10-old-two"]
    m="，".join(t+" "+"/".join(metric(t,share,"store_growth_mib",kind="snapshot",permille=1000,rep=r) for r in [0,1]) for t in ts)
    emit("C10","2.4 GiB（此前 6.3 GiB）",m,"每组写入 1000‰，snapshot 发布前后库的 du -sb 差值，单位 MiB，按两次重复分别列 p50，历史数据见 H/historical.csv",ts,"E/C10-*-two/CT-share-u/r*/；E/E6/",f)
    suites=json.loads((dest/"suites.json").read_text())
    iso=[r for r in suites if r["suite"]=="isolation" and r["mode"]=="userns"]
    rr=[r for r in suites if r["suite"].endswith("-runc") and r["mode"]=="userns" and r["trial"]==1]
    trials="；".join(f"{r['pass']} PASS / {len(r['fail'])} FAIL" for r in iso) or "缺测"
    n_load=[float(k.group(1)) for r in iso+rr for l in r["loads"] if (k:=re.search(r"load average:\s*([.0-9]+)",l))]
    print(f"| C11 | runc 全部回归通过，39 个隔离探针通过 | runc 专项首轮 {sum(r['rc']==0 for r in rr)}/{len(rr)} 退出 0；isolation {trials} | 基础功能套件及不可运行项另见阶段 B 明细；用套件实际输出统计 | "+(f"{min(n_load):g}–{max(n_load):g}" if n_load else "—")+" | B/status.tsv、B/userns/、H/suites.json |",file=f)
