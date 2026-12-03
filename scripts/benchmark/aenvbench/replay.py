"""E15: open-loop replay of timed agentic-RL rollouts (W-Trace).

The LLM is replaced by sleeping each step's recorded think time; the
actions run for real in sandboxes. So a trace (paper/trace-format.md on the
atc branch: NAME.tasks.jsonl, with NAME.meta.json beside it) gives the
same input every round, on any machine.

  run.sh OUT E15 PROFILE ROUNDS -- --tasks NAME.tasks.jsonl [options]

Options (bench.py): --replay-mode sync|async, --trainers K (independent
trainers, the knob for node concurrency), --groups-per-step (groups in one
logical training step, trace-format section 5), --park-tau S (pause a
sandbox idle for S seconds, resume it when its action comes; -1 never),
--think-scale, --max-steps, --time-limit-s, --start snapshot|cold,
--oracle-every M, --net-steps run|skip.

Sync: the logical steps (groups_per_step consecutive groups) are dealt to K
trainers round robin; a trainer runs its steps one after another, all of a
step's episodes at once, and starts the next when they are all done.
Async: episodes start at their arrive_ms; K copies, each offset by
span / K, run over one another.

Recorded (every sample carries mode, K, park_tau, think_scale):
  step_extra_ms      per step: from the end of its think time to the start
                     of its action (waiting for a pause, then resuming)
  exec_ms, exec_slowdown   the action, and over its recorded time
  pause_ms, resume_ms, ready_ms, episode_s
  train_step_s, train_step_ideal_s, train_step_inflation   (sync)
  episodes_per_h, steps_per_s, peak_node_mem_mib
  node_mem_mib, node_anon_mib, node_file_mib, live, parked, executing
                     (every --sample-period s; the node = the dev
                     container's cgroup)
Checks: replay launched, episode ends as its oracle (1 in --oracle-every),
and exit_match / out_match counts (actions whose exit code / output hash
differs from the trace's; network actions are counted apart).
"""

import hashlib
import json
import random
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from . import probe
from .experiments import memory_samples
from .rl import Replayer, load_tasks


class Clock:
    """Wall time; tests pass one that runs faster."""

    def now(self):
        return time.monotonic()

    def sleep(self, seconds):
        if seconds > 0:
            time.sleep(seconds)


# -- the trace -------------------------------------------------------------------

class Episode:
    def __init__(self, task, ep, steps):
        self.task, self.ep, self.steps = task, ep, steps
        self.id = ep.get("episode_id") or f"{task['task_id']}#{ep.get('traj', 0)}"
        self.group = ep.get("group_id") or task["task_id"]

    def ideal_s(self, scale, max_steps):
        """The episode with no environment overhead: start, think, act, reward."""
        steps = self.steps[:max_steps] if max_steps else self.steps
        think = sum(float(s.get("think_ms") or 0) for s in steps) * scale
        act = sum(float(s.get("exec_ms_rec") or 0) for s in steps)
        other = float(self.ep.get("ready_ms") or 0) + float(self.ep.get("reward_ms") or 0)
        return (think + act + other) / 1000


def load_trace(path, task_limit=None):
    """(meta, [Episode]) from NAME.tasks.jsonl and NAME.meta.json. A task
    without episodes (an E11 tasks file) gives one per trajectory, in one
    group of its own."""
    tasks = load_tasks(path, task_limit)
    name = str(path)
    meta_path = Path(name[: -len(".tasks.jsonl")] + ".meta.json") if name.endswith(".tasks.jsonl") else None
    meta = json.loads(meta_path.read_text()) if meta_path and meta_path.exists() else {}
    episodes = []
    for task in tasks:
        eps = task.get("episodes") or [
            {"traj": i, "episode_id": f"{task['task_id']}#{i}", "group_id": task["task_id"],
             "rollout_idx": i, "train_step": None, "timing": "dur"}
            for i in range(len(task["trajectories"]))]
        for ep in eps:
            episodes.append(Episode(task, ep, task["trajectories"][ep.get("traj", 0)]))
    return meta, episodes


def logical_steps(episodes, groups_per_step):
    """Episodes in groups (in trace order of train_step, then first
    appearance), groups_per_step groups to a logical training step."""
    groups, order = {}, []
    for i, e in enumerate(episodes):
        if e.group not in groups:
            groups[e.group] = []
            ts = e.ep.get("train_step")
            order.append((ts if ts is not None else float("inf"), i, e.group))
        groups[e.group].append(e)
    order.sort(key=lambda o: (o[0], o[1]))
    ordered = [groups[g] for _, _, g in order]
    n = max(1, groups_per_step)
    return [sum(ordered[i:i + n], []) for i in range(0, len(ordered), n)]


def deal(steps, trainers):
    """Trainer k gets steps k, k + K, k + 2K, ... With more trainers than the
    trace has steps, the steps are reused (in the same order) so that each
    trainer has one: node concurrency is then K x the step's episodes."""
    k = max(1, trainers)
    if steps and len(steps) < k:
        steps = (steps * -(-k // len(steps)))[:k]
    return [steps[i::k] for i in range(k)]


def async_starts(episodes, copies):
    """(start_s, episode) for K copies of an async trace, each offset by span / K."""
    arrivals = [(float(e.ep.get("arrive_ms") or 0) / 1000, e) for e in episodes]
    span = max((a for a, _ in arrivals), default=0.0)
    k = max(1, copies)
    out = [(a + c * span / k, e) for c in range(k) for a, e in arrivals]
    out.sort(key=lambda x: x[0])
    return out


def park_extra(think_s, tau, pause_s, resume_s):
    """The time a parked step adds to its action: what the pause overran of
    the think time left after tau, then the resume."""
    return max(0.0, pause_s - (think_s - tau)) + resume_s


# -- the replay --------------------------------------------------------------------

class Replay:
    def __init__(self, server, rec, args, clock=None, node_sampler=None, mem_sampler=None):
        self.server, self.rec, self.args = server, rec, args
        self.clock = clock or Clock()
        self.node_sampler = node_sampler
        self.mem_sampler = mem_sampler
        a = args
        self.mode = getattr(a, "replay_mode", None) or "sync"
        self.K = int(getattr(a, "trainers", None) or 1)
        tau = getattr(a, "park_tau", None)
        self.tau = float(-1 if tau is None else tau)
        self.scale = float(getattr(a, "think_scale", None) or 1.0)
        self.max_steps = int(getattr(a, "max_steps", None) or 0) or None
        self.limit = float(getattr(a, "time_limit_s", None) or 0) or None
        self.start_kind = getattr(a, "start", None) or "snapshot"
        every = getattr(a, "oracle_every", None)
        self.oracle_every = int(8 if every is None else every)
        self.net = getattr(a, "net_steps", None) or "run"
        self.fields = {"mode": self.mode, "K": self.K, "park_tau": self.tau, "think_scale": self.scale}
        self.lock = threading.Lock()
        self.state = {"live": 0, "parked": 0, "executing": 0}
        self.counts = {"steps": 0, "episodes": 0, "exit_checked": 0, "exit_same": 0,
                       "out_checked": 0, "out_same": 0, "net_steps": 0}
        self.live_ids = set()
        self.snaps, self.oracles = {}, {}
        self.t0 = None

    # -- bookkeeping
    def _bump(self, key, n=1, table="state"):
        with self.lock:
            getattr(self, table)[key] += n

    def expired(self):
        return self.limit is not None and self.clock.now() - self.t0 >= self.limit

    def sample(self, metric, value, **fields):
        self.rec.sample(metric, value, **self.fields, **fields)

    # -- preparation
    def prepare(self, episodes):
        from .rl import prepare as rl_prepare
        tasks = {}
        for e in episodes:
            tasks.setdefault(e.task["task_id"], e.task)
        if self.start_kind == "snapshot":
            for tid, task in tasks.items():
                snap, _, ms = rl_prepare(self.server, task)
                self.snaps[tid] = snap
                self.sample("prepare_ms", ms, task=tid)
        if self.oracle_every > 0:
            for i, e in enumerate(episodes):
                if i % self.oracle_every:
                    continue
                key = (e.task["task_id"], e.ep.get("traj", 0))
                if key not in self.oracles:
                    self.oracles[key] = self.final_print(e)

    def start_sandbox(self, task):
        if self.start_kind == "snapshot":
            return self.server.launch(self.snaps[task["task_id"]], check=False)
        r = self.server.create(task["image"], check=False, memory_mb=int(task.get("memory_mb", 4096)),
                               cpu=int(task.get("cpus", 2)))
        if r["status"] == 201:
            rp = Replayer(self.server, task)
            rp.install(r["body"]["sandboxID"])
            for cmd in task.get("setup", []):
                rp.sh(r["body"]["sandboxID"], cmd, timeout=1800, cd=False)
        return r

    def final_print(self, e):
        """The repository's state after a linear replay of the episode's
        (truncated) actions, with no think time: the oracle."""
        r = self.start_sandbox(e.task)
        if r["status"] != 201:
            return None
        sid = r["body"]["sandboxID"]
        rp = Replayer(self.server, e.task)
        for step in self.steps_of(e):
            self.act(rp, sid, step, record=False)
        state = rp.fingerprint(sid)
        self.server.delete(sid)
        return state

    def steps_of(self, e):
        return e.steps[: self.max_steps] if self.max_steps else e.steps

    # -- one action
    def act(self, rp, sid, step, record=True):
        if step.get("net") and self.net == "skip":
            self.clock.sleep(float(step.get("exec_ms_rec") or 0) / 1000)
            return None
        if step.get("kind", "bash") == "bash":
            r = rp.sh(sid, step["cmd"], timeout=int(step.get("timeout", 120)))
            res = {"ms": r["ms"], "code": r["code"],
                   "out_sha": hashlib.sha256(r["stdout"].encode(errors="surrogateescape")).hexdigest()[:16]}
        else:
            r = rp.step(sid, step)
            res = {"ms": r["ms"], "code": r["code"], "out_sha": None}
        if record:
            net = bool(step.get("net"))
            if step.get("exit") is not None:
                self._bump("exit_checked", table="counts")
                if res["code"] == step["exit"]:
                    self._bump("exit_same", table="counts")
            if step.get("out_sha") and res["out_sha"]:
                self._bump("out_checked", table="counts")
                if res["out_sha"] == step["out_sha"]:
                    self._bump("out_same", table="counts")
            if net:
                self._bump("net_steps", table="counts")
        return res

    # -- one episode
    def episode(self, e, check_oracle):
        c, task = self.clock, e.task
        t0 = c.now()
        r = self.start_sandbox(task)
        if r["status"] != 201:
            self.rec.check("replay launched", False, episode=e.id, http=r["status"])
            return False
        sid = r["body"]["sandboxID"]
        self.sample("ready_ms", (c.now() - t0) * 1000, start=self.start_kind)
        with self.lock:
            self.state["live"] += 1
            self.live_ids.add(sid)
        rp = Replayer(self.server, task)
        done = 0
        try:
            for step in self.steps_of(e):
                if self.expired():
                    break
                think = float(step.get("think_ms") or 0) / 1000 * self.scale
                extra = self.think(sid, think)
                self.sample("step_extra_ms", extra * 1000)
                self._bump("executing")
                try:
                    res = self.act(rp, sid, step)
                finally:
                    self._bump("executing", -1)
                if res is not None:
                    self.sample("exec_ms", res["ms"], net=bool(step.get("net")))
                    rec = float(step.get("exec_ms_rec") or 0)
                    if rec > 0:
                        self.sample("exec_slowdown", res["ms"] / rec)
                done += 1
                self._bump("steps", table="counts")
            if not self.expired():
                if task.get("eval"):
                    rp.reward(sid)
                else:
                    c.sleep(float(e.ep.get("reward_ms") or 0) / 1000)
            if check_oracle and done == len(self.steps_of(e)):
                want = self.oracles.get((task["task_id"], e.ep.get("traj", 0)))
                got = rp.fingerprint(sid)
                self.rec.check("episode ends as its oracle", bool(got) and got == want,
                               episode=e.id, got=got, expected=want)
        finally:
            with self.lock:
                self.state["live"] -= 1
                self.live_ids.discard(sid)
            self.server.delete(sid)
        full = done == len(self.steps_of(e))
        self.sample("episode_s", c.now() - t0, ok=full, steps=done)
        if full:
            self._bump("episodes", table="counts")
        return full

    def think(self, sid, think):
        """Sleeps a step's think time, parked past tau; returns what the
        parking added to the action's start."""
        c, tau = self.clock, self.tau
        if tau < 0 or think <= tau:
            c.sleep(think)
            return 0.0
        c.sleep(tau)
        t = c.now()
        p = self.server.pause(sid, check=False)
        pause_s = c.now() - t
        paused = p["status"] // 100 == 2
        self.sample("pause_ms", pause_s * 1000, ok=paused)
        if not paused:
            c.sleep(max(0.0, think - tau - pause_s))
            return max(0.0, pause_s - (think - tau))
        self._bump("parked")
        c.sleep(max(0.0, think - tau - pause_s))
        t = c.now()
        q = self.server.resume(sid, check=False)
        resume_s = c.now() - t
        self._bump("parked", -1)
        self.sample("resume_ms", resume_s * 1000, ok=q["status"] // 100 == 2)
        if q["status"] // 100 != 2:
            self.rec.check("parked sandbox resumes", False, sandbox=sid, http=q["status"])
        return park_extra(think, tau, pause_s, resume_s)

    # -- schedules
    def run_sync(self, episodes, groups_per_step):
        steps = logical_steps(episodes, groups_per_step)
        shards = deal(steps, self.K)
        index = {e.id: i for i, e in enumerate(episodes)}

        def trainer(k, mine):
            for n, step in enumerate(mine):
                if self.expired():
                    return
                t = self.clock.now()
                with ThreadPoolExecutor(max_workers=max(1, len(step))) as pool:
                    list(pool.map(lambda e: self.episode(
                        e, self.oracle_every > 0 and index[e.id] % self.oracle_every == 0), step))
                wall = self.clock.now() - t
                ideal = max((e.ideal_s(self.scale, self.max_steps) for e in step), default=0.0)
                truncated = self.expired()
                self.sample("train_step_s", wall, trainer=k, step=n, episodes=len(step), ok=not truncated)
                if ideal > 0:
                    self.sample("train_step_ideal_s", ideal, trainer=k, step=n)
                    self.sample("train_step_inflation", wall / ideal, trainer=k, step=n, ok=not truncated)

        with ThreadPoolExecutor(max_workers=len(shards)) as pool:
            list(pool.map(lambda kv: trainer(*kv), enumerate(shards)))

    def run_async(self, episodes):
        starts = async_starts(episodes, self.K)
        index = {e.id: i for i, e in enumerate(episodes)}
        with ThreadPoolExecutor(max_workers=max(1, len(starts))) as pool:
            futures = []
            for at, e in starts:
                wait = self.t0 + at - self.clock.now()
                if wait > 0:
                    self.clock.sleep(wait)
                if self.expired():
                    break
                futures.append(pool.submit(self.episode, e, self.oracle_every > 0
                                           and index[e.id] % self.oracle_every == 0))
            for f in futures:
                f.result()

    def run(self, episodes, groups_per_step=8):
        stop = threading.Event()
        sampler = threading.Thread(target=self.sampling, args=(stop,), daemon=True)
        self.t0 = self.clock.now()
        sampler.start()
        try:
            if self.mode == "async":
                self.run_async(episodes)
            else:
                self.run_sync(episodes, groups_per_step)
        finally:
            stop.set()
            sampler.join(timeout=30)
        wall = self.clock.now() - self.t0
        cnt = self.counts
        self.sample("steps_per_s", cnt["steps"] / wall if wall else 0.0, steps=cnt["steps"])
        self.sample("episodes_per_h", cnt["episodes"] / wall * 3600 if wall else 0.0,
                    episodes=cnt["episodes"])
        if cnt["exit_checked"]:
            self.sample("exit_match", cnt["exit_same"] / cnt["exit_checked"], n=cnt["exit_checked"])
        if cnt["out_checked"]:
            self.sample("out_match", cnt["out_same"] / cnt["out_checked"], n=cnt["out_checked"])
        self.sample("net_steps", cnt["net_steps"])
        self.sample("replay_wall_s", wall)
        return cnt

    def sampling(self, stop):
        period = float(getattr(self.args, "sample_period", None) or 2.0)
        peak, last_mem = 0.0, self.clock.now()
        while not stop.wait(period):
            with self.lock:
                state = dict(self.state)
                live = list(self.live_ids)
            row = self.node_sampler() if self.node_sampler else {}
            cur = (row.get("cgroup_current") or 0) / 2**20
            peak = max(peak, cur)
            t = self.clock.now() - self.t0
            self.sample("node_mem_mib", cur, t_s=t, **state)
            if row.get("cgroup_anon") is not None:
                self.sample("node_anon_mib", row["cgroup_anon"] / 2**20, t_s=t)
                self.sample("node_file_mib", (row.get("cgroup_file") or 0) / 2**20, t_s=t)
            if self.mem_sampler and live and self.clock.now() - last_mem >= 60:
                last_mem = self.clock.now()
                self.mem_sampler(random.Random(int(t)).sample(live, min(16, len(live))), t)
        self.sample("peak_node_mem_mib", peak)


def e15(ctx):
    a = ctx.args
    if not getattr(a, "tasks", None):
        raise SystemExit("E15 needs --tasks NAME.tasks.jsonl")
    meta, episodes = load_trace(a.tasks, int(getattr(a, "task_limit", None) or 0) or None)
    if not getattr(a, "replay_mode", None):
        a.replay_mode = meta.get("mode") or "sync"
    if a.replay_mode == "async" and any(e.ep.get("timing") == "dur" for e in episodes):
        raise SystemExit("this trace has no arrival times (timing=dur): replay it with --replay-mode sync")
    replay = Replay(
        ctx.server, ctx.rec, a,
        node_sampler=lambda: probe.node_sample(ctx.server),
        mem_sampler=lambda ids, t: memory_samples(ctx, ids, "replay", t_s=t))
    ctx.rec.sample("trace_episodes", len(episodes), trace=str(a.tasks), model=meta.get("model"),
                   **replay.fields)
    replay.prepare(episodes)
    replay.run(episodes, int(getattr(a, "groups_per_step", None) or 8))
    for snap in replay.snaps.values():
        ctx.server.delete_snapshot(snap)


EXPERIMENTS = {"E15": e15}
