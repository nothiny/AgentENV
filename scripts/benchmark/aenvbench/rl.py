"""RL experiments E11-E13: recorded agent trajectories replayed in sandboxes.

Tasks are JSONL, one task per line (see rl/README in scripts/benchmark):

  {"task_id": "...", "image": "...", "workdir": "/testbed",
   "env": "source /opt/miniconda3/bin/activate testbed && ",
   "setup": ["cmd", ...],                  # run once, before the S0 snapshot
   "eval": {"cmd": "...", "timeout": 900}, # exit 0 = reward 1 (optional)
   "trajectories": [[step, ...], ...]}

  step: {"kind": "bash", "cmd": "...", "timeout": 120}
      | {"kind": "edit", "op": "create|str_replace|insert|view|replace_lines",
         "path": "...", "file_text"|"old"+"new"|"line"+"text"|"start"+"end"+"text"}

After every step the replayer takes the repository's fingerprint (sha256 of
`git status --porcelain` and `git diff`), so a rollout can be compared with a
linear replay of the same actions: the oracle.
"""

import base64
import json
import random
import shlex
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from . import probe
from .experiments import capture_fields, delete_all, memory_samples, number

EDIT_HELPER = r'''
import base64, json, os, sys
op = json.loads(base64.b64decode(sys.argv[1]))
path, kind = op.get("path", ""), op["op"]
def read():
    with open(path, encoding="utf-8", errors="surrogateescape") as f: return f.read()
def write(text):
    d = os.path.dirname(path)
    if d: os.makedirs(d, exist_ok=True)
    with open(path, "w", encoding="utf-8", errors="surrogateescape") as f: f.write(text)
    # A rewrite of the same length within the second the module was
    # compiled would leave its .pyc looking current: drop it.
    if path.endswith(".py"):
        import glob
        stem = os.path.splitext(os.path.basename(path))[0]
        for pyc in glob.glob(os.path.join(d or ".", "__pycache__", glob.escape(stem) + ".*.pyc")):
            try: os.unlink(pyc)
            except OSError: pass
try:
    if kind == "create": write(op.get("file_text", ""))
    elif kind == "view": read() if os.path.isfile(path) else os.listdir(path or ".")
    elif kind == "str_replace":
        text = read(); old = op.get("old", "")
        if text.count(old) != 1: print(json.dumps({"ok": False, "why": f"{text.count(old)} matches"})); sys.exit(0)
        write(text.replace(old, op.get("new", ""), 1))
    elif kind == "insert":
        lines = read().split("\n"); n = int(op.get("line", 0))
        lines[n:n] = op.get("text", "").split("\n"); write("\n".join(lines))
    elif kind == "replace_lines":
        lines = read().split("\n"); a, b = int(op["start"]), int(op["end"])
        lines[a - 1:b] = op.get("text", "").split("\n"); write("\n".join(lines))
    else: print(json.dumps({"ok": False, "why": "unknown op"})); sys.exit(0)
    print(json.dumps({"ok": True}))
except Exception as e:
    print(json.dumps({"ok": False, "why": str(e)[:200]}))
'''

FINGERPRINT = "(git status --porcelain; git diff) 2>/dev/null | sha256sum | cut -c1-16"


def load_tasks(path, limit=None):
    tasks = [json.loads(l) for l in Path(path).read_text().splitlines() if l.strip()]
    tasks = [t for t in tasks if t.get("trajectories")]
    return tasks[:limit] if limit else tasks


class Replayer:
    def __init__(self, server, task):
        self.server, self.task = server, task
        self.wd = task.get("workdir", "/testbed")
        # No bytecode written: see EDIT_HELPER; a shell edit (sed -i) of the
        # same length in the same second would hit the same stale .pyc.
        self.env = "export PYTHONDONTWRITEBYTECODE=1; " + task.get("env", "")

    def sh(self, sid, command, timeout=120, cd=True):
        script = (f"cd {shlex.quote(self.wd)} && " if cd else "") + f"{self.env}{command}"
        return self.server.exec(sid, "bash -c " + shlex.quote(script), timeout=timeout, user="root")

    def install(self, sid):
        self.server.exec(sid, "mkdir -p /root/bench && cat > /root/bench/edit.py <<'EOF'\n"
                         + EDIT_HELPER + "\nEOF", user="root")

    def step(self, sid, step):
        if step["kind"] == "bash":
            r = self.sh(sid, step["cmd"], timeout=int(step.get("timeout", 120)))
            ok = r["code"] != 124
        else:
            arg = base64.b64encode(json.dumps(step).encode()).decode()
            r = self.sh(sid, f"python3 /root/bench/edit.py {arg} || "
                        f"/opt/miniconda3/bin/python3 /root/bench/edit.py {arg}", timeout=120)
            try:
                ok = json.loads(r["stdout"].strip().splitlines()[-1]).get("ok", False)
            except (ValueError, IndexError):
                ok = False
        return {"ok": ok, "ms": r["ms"], "code": r["code"], "out_len": len(r["stdout"])}

    def fingerprint(self, sid):
        return self.sh(sid, FINGERPRINT, timeout=60)["stdout"].strip()

    def reward(self, sid):
        ev = self.task.get("eval")
        if not ev:
            return None, None
        r = self.sh(sid, ev["cmd"], timeout=int(ev.get("timeout", 900)))
        return int(r["code"] == 0), r["ms"]

    def replay(self, sid, steps, prints=True):
        """Runs steps; returns per-step results and the fingerprint after each."""
        out = []
        for i, step in enumerate(steps):
            res = self.step(sid, step)
            res["fingerprint"] = self.fingerprint(sid) if prints else None
            res["index"] = i
            out.append(res)
        return out


def prepare(server, task):
    """S0: a cold sandbox from the task image, set up, snapshotted."""
    t0 = time.monotonic()
    r = server.create(task["image"], memory_mb=int(task.get("memory_mb", 4096)),
                      cpu=int(task.get("cpus", 2)))
    sid = r["body"]["sandboxID"]
    rp = Replayer(server, task)
    rp.install(sid)
    for cmd in task.get("setup", []):
        res = rp.sh(sid, cmd, timeout=1800, cd=False)
        if res["code"] != 0:
            raise RuntimeError(f"setup of {task['task_id']} failed: {res['stderr'][-300:]}")
    base = rp.fingerprint(sid)
    snap = server.snapshot(sid, name=f"rl-{task['task_id']}"[:60])["body"]["snapshotID"]
    server.delete(sid)
    return snap, base, (time.monotonic() - t0) * 1000


def oracle(server, task, snap, traj_index):
    """Fingerprints of a linear replay of one trajectory from S0."""
    sid = server.launch(snap)["body"]["sandboxID"]
    rp = Replayer(server, task)
    steps = task["trajectories"][traj_index]
    res = rp.replay(sid, steps)
    reward, _ = rp.reward(sid)
    server.delete(sid)
    return [r["fingerprint"] for r in res], reward


# -- E11: GRPO groups --------------------------------------------------------------

def e11(ctx):
    tasks = load_tasks(ctx.args.tasks, int(getattr(ctx.args, "task_limit", None) or 0) or None)
    groups = [int(x) for x in (ctx.args.levels or "8,16,32").split(",")]
    parallel = int(getattr(ctx.args, "concurrency", None) or 1)
    prepared = {}
    for task in tasks:
        snap, base, ms = prepare(ctx.server, task)
        ctx.rec.sample("prepare_ms", ms, task=task["task_id"])
        oracles = [oracle(ctx.server, task, snap, i) for i in range(len(task["trajectories"]))]
        prepared[task["task_id"]] = (task, snap, oracles)
    for g in groups:
        start = time.monotonic()
        with ThreadPoolExecutor(max_workers=parallel) as pool:
            list(pool.map(lambda tid: group(ctx, *prepared[tid], g), list(prepared)))
        wall = time.monotonic() - start
        ctx.rec.sample("groups_wall_s", wall, G=g, groups=len(prepared), parallel=parallel)


def group(ctx, task, snap, oracles, g):
    rp = Replayer(ctx.server, task)
    start = time.monotonic()
    first_action = []
    steps_done = [0]
    lock = threading.Lock()

    def rollout(i):
        traj = i % len(task["trajectories"])
        r = ctx.server.launch(snap, check=False)
        if r["status"] != 201:
            ctx.rec.check("rollout launched", False, task=task["task_id"], http=r["status"])
            return None
        sid = r["body"]["sandboxID"]
        rp.sh(sid, f"echo rollout-{i} >/dev/null")
        with lock:
            first_action.append((time.monotonic() - start) * 1000)
        t0 = time.monotonic()
        res = rp.replay(sid, task["trajectories"][traj])
        exec_ms = sum(x["ms"] for x in res)
        reward, eval_ms = rp.reward(sid)
        prints = [x["fingerprint"] for x in res]
        want, want_reward = oracles[traj]
        ctx.rec.check("rollout matches the oracle", prints == want and reward == want_reward,
                      task=task["task_id"], traj=traj,
                      first_divergence=next((k for k, (a, b) in enumerate(zip(prints, want)) if a != b), None))
        ctx.rec.sample("rollout_wall_s", time.monotonic() - t0, G=g, task=task["task_id"],
                       exec_ms=exec_ms, steps=len(res), reward=reward, eval_ms=eval_ms)
        for x in res:
            ctx.rec.sample("step_ms", x["ms"], ok=x["ok"], G=g, task=task["task_id"],
                           kind=task["trajectories"][traj][x["index"]]["kind"])
        with lock:
            steps_done[0] += len(res)
        return sid

    with ThreadPoolExecutor(max_workers=g) as pool:
        futures = [pool.submit(rollout, i) for i in range(g)]
        ids = [f.result() for f in futures]
    wall = time.monotonic() - start
    ids = [i for i in ids if i]
    if first_action:
        ctx.rec.sample("t_first_action_ms", min(first_action), G=g, task=task["task_id"])
        ctx.rec.sample("t_all_started_ms", max(first_action), G=g, task=task["task_id"])
    ctx.rec.sample("group_wall_s", wall, G=g, task=task["task_id"], ok=len(ids) == g)
    ctx.rec.sample("steps_per_s", steps_done[0] / wall, G=g, task=task["task_id"])
    memory_samples(ctx, ids, "group-end", G=g, task=task["task_id"])
    delete_all(ctx.server, ids)


# -- E12: tree search ------------------------------------------------------------

class Node:
    def __init__(self, sid, history, depth):
        self.sid, self.history, self.depth = sid, history, depth
        self.paused = False
        self.print = None


def e12(ctx):
    tasks = load_tasks(ctx.args.tasks, int(getattr(ctx.args, "task_limit", None) or 0) or None)
    rng = random.Random(int(getattr(ctx.args, "seed", None) or 1))
    branch = int(getattr(ctx.args, "branch", None) or 3)
    max_depth = int(getattr(ctx.args, "depth", None) or 6)
    max_live = int(getattr(ctx.args, "max_live", None) or 24)
    for task in tasks:
        snap, _, _ = prepare(ctx.server, task)
        tree(ctx, task, snap, rng, branch, max_depth, max_live)


def tree(ctx, task, snap, rng, branch, max_depth, max_live):
    rp = Replayer(ctx.server, task)
    trajs = task["trajectories"]
    k = max(1, len(trajs[0]) // 3)
    root = Node(ctx.server.launch(snap)["body"]["sandboxID"], [], 0)
    run_actions(rp, root, [(0, i) for i in range(k)], trajs)
    frontier, live, done = [root], [root], []
    level = 0
    while frontier and level < max_depth:
        level += 1
        chosen = rng.sample(frontier, min(len(frontier), rng.choice([1, 2])))
        # Backtracking: now and then a node left paused earlier is expanded.
        parked = [n for n in done if n.paused]
        if parked and rng.random() < 0.3:
            back = rng.choice(parked)
            done.remove(back)
            chosen.append(back)
        for node in frontier:
            if node not in chosen and not node.paused:
                offset = ctx.server.log_offset()
                r = ctx.server.pause(node.sid, check=False)
                record_capture(ctx, offset, "container paused", "pause", r, level, task)
                node.paused = r["status"] // 100 == 2
        nxt = []
        for node in chosen:
            if node.paused:
                r = ctx.server.resume(node.sid, check=False)
                ctx.rec.sample("tree_resume_ms", r["ms"], ok=r["status"] // 100 == 2, level=level)
                node.paused = False
                ctx.rec.check("resumed node keeps its state", rp.fingerprint(node.sid) == node.print,
                              task=task["task_id"], level=level)
            if len(live) + branch > max_live:
                continue
            offset = ctx.server.log_offset()
            r = ctx.server.fork(node.sid, branch, check=False)
            record_capture(ctx, offset, "container captured for a full fork", "fork", r, level, task)
            for i, kid in enumerate(r["kids"]):
                child = Node(kid, list(node.history), node.depth + 1)
                t = (i + 1 + node.depth) % len(trajs)
                start = min(len(trajs[t]) - 1, k + node.depth * 2)
                run_actions(rp, child, [(t, j) for j in range(start, min(len(trajs[t]), start + 3))], trajs)
                nxt.append(child)
                live.append(child)
        if nxt:
            pick = rng.choice(nxt)
            offset = ctx.server.log_offset()
            s = ctx.server.snapshot(pick.sid, check=False)
            record_capture(ctx, offset, "container captured for a snapshot", "snapshot", s, level, task)
            if s["status"] == 201:
                sid = ctx.server.launch(s["body"]["snapshotID"])["body"]["sandboxID"]
                ctx.rec.check("snapshot launch keeps the state", rp.fingerprint(sid) == pick.print,
                              task=task["task_id"], level=level)
                ctx.server.delete(sid)
                ctx.server.delete_snapshot(s["body"]["snapshotID"])
        node_memory = probe.node_sample(ctx.server, heavy=True)
        ctx.rec.sample("tree_store_mib", (node_memory.get("store_bytes") or 0) / 2**20, level=level,
                       live=len(live), cache_mib=(node_memory.get("dump_cache_bytes") or 0) / 2**20)
        memory_samples(ctx, [n.sid for n in live if not n.paused], "tree", level=level)
        done += [n for n in frontier if n not in chosen and n not in done]
        frontier = nxt
    # Oracle: replay some leaves' histories linearly from S0.
    for leaf in rng.sample(live, min(3, len(live))):
        if leaf.paused:
            ctx.server.resume(leaf.sid, check=False)
        sid = ctx.server.launch(snap)["body"]["sandboxID"]
        oracle_node = Node(sid, [], 0)
        run_actions(rp, oracle_node, leaf.history, trajs)
        ctx.rec.check("branch matches its linear replay", oracle_node.print == rp.fingerprint(leaf.sid),
                      task=task["task_id"], depth=leaf.depth, actions=len(leaf.history))
        ctx.server.delete(sid)
    delete_all(ctx.server, [n.sid for n in live])


def run_actions(rp, node, actions, trajs):
    for t, j in actions:
        rp.step(node.sid, trajs[t][j])
        node.history.append((t, j))
    node.print = rp.fingerprint(node.sid)


def record_capture(ctx, offset, message, kind, result, level, task):
    ctx.rec.sample(f"tree_{kind}_ms", result["ms"], ok=result["status"] // 100 == 2,
                   level=level, task=task["task_id"])
    cap = capture_fields(ctx.server, offset, message)
    for key in ("frozen_ms", "capture_ms", "dump_ms"):
        if number(cap, key) is not None:
            ctx.rec.sample(f"tree_{key}", number(cap, key), kind=kind, level=level,
                           shared_parent=cap.get("shared_parent"))


# -- E13: episode reset ----------------------------------------------------------

def e13(ctx):
    tasks = load_tasks(ctx.args.tasks, 1)
    task = tasks[0]
    episodes = int(ctx.args.samples or 300)
    steps = task["trajectories"][0][:10]
    snap, _, _ = prepare(ctx.server, task)
    rp = Replayer(ctx.server, task)
    # The first episode's end state is the oracle: every episode, launched
    # or cold, replays the same steps from the same state.
    end_state = None
    for mode, count in (("launch", episodes), ("cold", max(3, episodes // 20))):
        t_all = time.monotonic()
        completed, checking = 0, 0.0
        for e in range(count):
            t0 = time.monotonic()
            if mode == "launch":
                r = ctx.server.launch(snap, check=False)
            else:
                r = ctx.server.create(task["image"], check=False,
                                      memory_mb=int(task.get("memory_mb", 4096)))
            if r["status"] != 201:
                ctx.rec.sample("reset_ms", None, ok=False, mode=mode)
                continue
            sid = r["body"]["sandboxID"]
            if mode == "cold":
                rp.install(sid)
                for cmd in task.get("setup", []):
                    rp.sh(sid, cmd, timeout=1800, cd=False)
            ctx.rec.sample("reset_ms", (time.monotonic() - t0) * 1000, mode=mode, warmup=e < 2)
            rp.replay(sid, steps, prints=False)
            t_check = time.monotonic()
            state = rp.fingerprint(sid)
            check_s = time.monotonic() - t_check
            checking += check_s
            if end_state is None:
                end_state = state
            same = bool(state) and state == end_state
            ctx.rec.check("e13 episode ends in the trajectory's state", same, mode=mode,
                          episode=e, state=state, expected=end_state)
            d = ctx.server.delete(sid)
            ok = d["status"] == 204
            # The episode as before: the check's exec is not part of it.
            ctx.rec.sample("episode_s", time.monotonic() - t0 - check_s, mode=mode, ok=ok)
            completed += ok and same
        # Completed episodes only, over the time they took (checks excluded).
        ctx.rec.sample("episodes_per_h", completed / (time.monotonic() - t_all - checking) * 3600,
                       mode=mode, ok=completed == count, attempted=count, completed=completed)


EXPERIMENTS = {"E11": e11, "E12": e12, "E13": e13}
