# Splits each CRIU restore log into stages by marker lines; prints p50 per stage.
import re,sys,glob
ts=re.compile(r"^\((\d+)\.(\d+)\)\s*(.*)")
marks=[("start",r"CRIU run id"),("net",r"net: Restoring netdev|Dumping netns links"),
       ("net_done",r"vdso: Parsing|LD: Got link"),("fork",r"Forking task with"),
       ("mounts",r"mnt-v2: |Restoring namespaces"),("mem",r"Read piov|nr_restored_pages|premap|share"),
       ("restorer",r"pie: .*seccomp|Restoring mode"),("finish",r"RPC|Restore finished|Running post-resume")]
agg={}
for f in sorted(glob.glob(sys.argv[1])):
    rows=[(int(m.group(1))+int(m.group(2))/1e6,m.group(3)) for l in open(f,errors="replace") if (m:=ts.match(l))]
    if not rows or rows[-1][0]<0.2: continue
    first={}
    for t,txt in rows:
        for name,rx in marks:
            if name not in first and re.search(rx,txt): first[name]=t
    first["end"]=rows[-1][0]
    seq=sorted(first.items(),key=lambda kv:kv[1])
    for (a,ta),(b,tb) in zip(seq,seq[1:]): agg.setdefault(a+"->"+b,[]).append((tb-ta)*1e3)
    agg.setdefault("TOTAL",[]).append(rows[-1][0]*1e3)
for k,v in sorted(agg.items(),key=lambda kv:-sorted(kv[1])[len(kv[1])//2]):
    v.sort(); print("%-22s n=%3d p50=%6.0fms p90=%6.0fms"%(k,len(v),v[len(v)//2],v[int(len(v)*.9)]))
