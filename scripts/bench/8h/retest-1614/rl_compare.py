"""Compare each RL short-run median with the preserved main run using matching parameters."""
import csv
import json
from metrics import dest, loads, quant, values

with (dest/"historical.csv").open() as source, (dest/"rl-comparison.csv").open("w") as target:
    w=csv.writer(target)
    w.writerow(("experiment","profile","metric","parameters","previous_n","previous_p50","fresh_n",
                "fresh_p50","fresh_minus_previous","change_pct","previous_load","fresh_load","fresh_workload"))
    for row in csv.DictReader(source):
        if not row["run"].startswith("rl-2026-12-02/main/"):
            continue
        exp=row["experiment"]
        profile=row["profile"]
        filters=json.loads(row["filter"])
        tags=[exp]
        if (exp+"-cached",profile,"r1") in loads:tags.append(exp+"-cached")
        for tag in tags:
            now=values(tag,profile,row["metric"],**filters)
            old=float(row["p50"])
            new=quant(now,.5)
            delta=new-old if new is not None else None
            w.writerow((exp,profile,row["metric"],row["filter"],row["success_n"],old,len(now),new,delta,
                        100*delta/old if delta is not None and old else None,
                        row["load"],loads.get((tag,profile,"r1"),""),tag))
