import re,sys,glob,statistics
ts=re.compile(r"^\((\d+)\.(\d+)\)\s*(.*)")
tot=[]
for f in sys.argv[2:] if len(sys.argv)>2 else []: pass
files=sorted(glob.glob(sys.argv[1]))
for i,f in enumerate(files):
    rows=[]
    for l in open(f,errors="replace"):
        m=ts.match(l)
        if m: rows.append((int(m.group(1))+int(m.group(2))/1e6, m.group(3)[:110]))
    if not rows: continue
    tot.append(rows[-1][0])
    if i<2:
        print("==",f.split("/")[-1],"total=%.3fs lines=%d"%(rows[-1][0],len(rows)))
        gaps=sorted(((rows[j+1][0]-rows[j][0],rows[j][0],rows[j][1],rows[j+1][1]) for j in range(len(rows)-1)),reverse=True)[:8]
        for g,t,a,b in gaps: print("  gap %.0fms at %.3f after: %s\n      before: %s"%(g*1e3,t,a,b))
tot.sort(); print("files=%d total p50=%.3f p90=%.3f max=%.3f"%(len(tot),tot[len(tot)//2],tot[int(len(tot)*.9)],tot[-1]))
