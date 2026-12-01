# compare.py BASE_DIR NEW_DIR METRIC_REGEX [group keys...]
# p50 per (config, metric, keys) in BASE vs NEW, non-warmup ok samples.
import json, glob, sys, re, collections
base, new, rx = sys.argv[1], sys.argv[2], re.compile(sys.argv[3]); keys = sys.argv[4:]
def load(root):
    d = collections.defaultdict(list)
    for f in glob.glob(f"{root}/**/samples.jsonl", recursive=True):
        for l in open(f):
            s = json.loads(l)
            if s.get("ok") and not s.get("warmup") and isinstance(s.get("value"), (int, float)) and rx.search(s["metric"]):
                d[(s["config"], s["metric"]) + tuple(str(s.get(k, "")) for k in keys)].append(s["value"])
    return {k: sorted(v)[len(v)//2] for k, v in d.items()}, {k: len(v) for k, v in d.items()}
b, bn = load(base); n, nn = load(new)
for k in sorted(set(b) | set(n), key=lambda k: (k[1],) + k[2:] + (k[0],)):
    bv, nv = b.get(k), n.get(k)
    r = f"{nv/bv:5.2f}x" if bv and nv is not None else "  -  "
    f = lambda v: "-" if v is None else f"{v:9.1f}"
    print(f"{k[0]:11s} {k[1]:22s} {chr(32).join(k[2:]):10s} base={f(bv)} (n={bn.get(k,0):3d})  new={f(nv)} (n={nn.get(k,0):3d})  {r}")
