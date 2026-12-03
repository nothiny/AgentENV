"""Draw the original three report figures with visible between-round variation."""
import json
from pathlib import Path
from statistics import median
import sys

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
from matplotlib.ticker import ScalarFormatter

root=Path(sys.argv[1])/"E"
palette=["#007A76","#BE5E19","#355CA2"]
profiles=("FC","CT-runc-u","CT-share-u")
plt.rcParams.update({"font.family":"DejaVu Sans","font.size":11,"axes.spines.right":False,
                     "axes.spines.top":False,"axes.titlesize":15,"axes.labelsize":11,
                     "axes.titlelocation":"left","axes.titlepad":14,"savefig.dpi":165})


def read(file):
    if file.is_file():
        for line in file.open():
            r=json.loads(line)
            if r.get("ok") and not r.get("warmup"):
                yield r


for metric,name,title,ylabel,unit in (
    ("launch_all_ms","launch-concurrency.png","Snapshot launch to verified workset","Batch time (s)",.001),
    ("pss_mib","pss-concurrency.png","Memory after snapshot launch","PSS per instance (MiB, log scale)",1)):
    fig,ax=plt.subplots(figsize=(8.6,4.6),layout="constrained")
    for profile,color in zip(profiles,palette):
        grouped=[]
        for n in (1,8,32):
            trials=[]
            for file in sorted((root/"E3"/profile).glob("r*/samples.jsonl")):
                vals=[r["value"]*unit for r in read(file) if r["metric"]==metric and r.get("n")==n
                      and isinstance(r["value"],(float,int)) and r["value"]>0]
                if vals:trials.append(vals)
            if trials:
                pooled=median([v for trial in trials for v in trial])
                grouped.append((n,pooled))
                ax.vlines(n,min(map(median,trials)),max(map(median,trials)),color=color,alpha=.6,lw=2)
                ax.scatter([n*2**(.045*(i-(len(trials)-1)/2)) for i in range(len(trials))],
                           list(map(median,trials)),s=30,facecolors="white",edgecolors=color,zorder=4,linewidths=1)
        if grouped:
            xs,ys=zip(*grouped)
            ax.plot(xs,ys,label=profile,lw=2.3,color=color)
    ax.set_xscale("log",base=2)
    ax.set_xticks([1,8,32],labels=["1","8","32"])
    ax.set_xlim(.76,43)
    if metric=="pss_mib":
        ax.set_yscale("log",base=2)
        ax.yaxis.set_major_formatter(ScalarFormatter())
    else:
        ax.set_ylim(bottom=0)
    ax.set(title=title,xlabel="Concurrent instances",ylabel=ylabel)
    ax.grid(axis="y",alpha=.2)
    ax.legend(loc="best",frameon=True,fontsize=10)
    fig.text(0.01,-.015,"1 GiB workload. Lines show pooled medians. Open circles show individual round medians.",fontsize=9,color="#465568")
    fig.savefig(root/name,bbox_inches="tight",pad_inches=.18)
    plt.close(fig)

fig,ax=plt.subplots(figsize=(8.6,4.6),layout="constrained")
for (tag,label),color in zip((("E5-current","1363145 + new CRIU"),("E5-before","a9023b5 + new CRIU"),
                             ("E5-old-criu","1363145 + pre0003")),palette):
    file=root/tag/"CT-share-u/r1/samples.jsonl"
    pts=sorted((r["iteration"]-1,r["value"]) for r in read(file) if r["metric"]=="resume_ms")
    if pts:
        x,y=zip(*pts)
        ax.plot(x,y,lw=1.7,marker="o",markersize=2.5,color=color,label=label)
ax.set(title="Resume latency across 50 pause / resume cycles",xlabel="Measured cycle",ylabel="Resume API (ms)")
ax.set_xlim(.5,50.5)
ax.grid(axis="y",alpha=.2)
ax.legend(loc="best",fontsize=9)
fig.text(.01,-.015,"CT-share-u, 1 GiB workload, 1% writes per cycle. Two warm-up cycles excluded.",fontsize=9,color="#465568")
fig.savefig(root/"e5-resume.png",bbox_inches="tight",pad_inches=.18)
plt.close(fig)
