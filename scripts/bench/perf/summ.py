import json,glob,sys,collections
exp=sys.argv[1]; keys=sys.argv[2:]  # extra grouping keys
d=collections.defaultdict(list)
ROOT=__import__("os").environ.get("ROOT","/state/bench/perf-1130")
for f in glob.glob(f"{ROOT}/{exp}/*/r*/samples.jsonl"):
    for l in open(f):
        s=json.loads(l)
        if s.get("ok") and not s.get("warmup") and isinstance(s.get("value"),(int,float)):
            d[(s["config"],s["metric"])+tuple(str(s.get(k,"")) for k in keys)].append(s["value"])
for k,v in sorted(d.items(), key=lambda kv: (kv[0][1],)+kv[0][2:]+(kv[0][0],)):
    v=sorted(v); print(*k, "n=%d"%len(v), "p50=%.1f"%v[len(v)//2], "p90=%.1f"%v[min(len(v)-1,int(len(v)*.9))], sep="\t")
