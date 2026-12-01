import json,glob,sys,collections
pat=sys.argv[1]; msg=sys.argv[2] if len(sys.argv)>2 else "container ready"
d=collections.defaultdict(lambda: collections.defaultdict(list))
ROOT=__import__("os").environ.get("ROOT","/state/bench/perf-1130")
for f in glob.glob(f"{ROOT}/{pat}/server.log"):
    cfg=f.split("/")[-3]
    for l in open(f):
        if msg not in l: continue
        try: x=json.loads(l)["fields"]
        except Exception: continue
        if x.get("message")!=msg: continue
        tag=cfg+(" restored" if x.get("restored") else "")
        for k,v in x.items():
            if isinstance(v,(int,float)) and not isinstance(v,bool) and v>=0: d[tag][k].append(v)
for tag,m in sorted(d.items()):
    print("==",tag, "n=%d"%max(len(v) for v in m.values()))
    print("  "+"  ".join("%s=%s"%(k,sorted(v)[len(v)//2]) for k,v in m.items()))
