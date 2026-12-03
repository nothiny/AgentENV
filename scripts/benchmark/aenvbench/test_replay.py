"""Offline tests of E15 (aenvbench/replay.py): no server, a fake one.

  cd scripts/benchmark && python3 -m aenvbench.test_replay
"""

import hashlib
import json
import tempfile
import threading
import time
from pathlib import Path
from types import SimpleNamespace

from .replay import Episode, Replay, async_starts, deal, load_trace, logical_steps, park_extra

OK_OUT = "ok\n"
OK_SHA = hashlib.sha256(OK_OUT.encode()).hexdigest()[:16]


class FakeServer:
    """Sandboxes that run anything in no time and answer OK_OUT; pause and
    resume take what the test says."""

    def __init__(self, pause_s=0.0, resume_s=0.0, fail_exit_for=None):
        self.pause_s, self.resume_s = pause_s, resume_s
        self.fail_exit_for = fail_exit_for or set()
        self.lock = threading.Lock()
        self.n = 0
        self.live, self.paused = set(), set()
        self.calls = {"launch": 0, "create": 0, "pause": 0, "resume": 0, "delete": 0, "snapshot": 0,
                      "exec": 0}
        self.max_live = 0

    def _new(self, kind):
        with self.lock:
            self.n += 1
            self.calls[kind] += 1
            sid = f"sb{self.n}"
            self.live.add(sid)
            self.max_live = max(self.max_live, len(self.live))
        return {"status": 201, "ms": 1.0, "body": {"sandboxID": sid}}

    def launch(self, template, check=True, **kw):
        return self._new("launch")

    def create(self, image, check=True, **kw):
        return self._new("create")

    def snapshot(self, sid, name=None, check=True):
        self.calls["snapshot"] += 1
        return {"status": 201, "body": {"snapshotID": f"snap-{sid}"}}

    def delete_snapshot(self, snap):
        return {"status": 204}

    def delete(self, sid):
        with self.lock:
            self.calls["delete"] += 1
            self.live.discard(sid)
        return {"status": 204}

    def pause(self, sid, check=True):
        time.sleep(self.pause_s)
        with self.lock:
            self.calls["pause"] += 1
            self.paused.add(sid)
        return {"status": 200, "ms": self.pause_s * 1000}

    def resume(self, sid, timeout=3600, check=True):
        time.sleep(self.resume_s)
        with self.lock:
            self.calls["resume"] += 1
            assert sid in self.paused, "resumed a sandbox that was not paused"
            self.paused.discard(sid)
        return {"status": 200, "ms": self.resume_s * 1000}

    def exec(self, sid, command, timeout=600, user=None):
        with self.lock:
            self.calls["exec"] += 1
            assert sid not in self.paused, "ran an action in a paused sandbox"
        code = 3 if any(m in command for m in self.fail_exit_for) else 0
        return {"code": code, "ms": 1.0, "stdout": OK_OUT, "stderr": ""}


class FakeRec:
    def __init__(self):
        self.samples, self.checks = [], []
        self.lock = threading.Lock()

    def sample(self, metric, value, **fields):
        with self.lock:
            self.samples.append({"metric": metric, "value": value, **fields})

    def check(self, name, ok, **detail):
        with self.lock:
            self.checks.append({"check": name, "ok": bool(ok), **detail})
        return ok

    def values(self, metric):
        return [s["value"] for s in self.samples if s["metric"] == metric]


def trace(tasks=2, groups=2, G=2, steps=3, think_ms=20.0, arrive_gap_ms=10.0):
    out = []
    for t in range(tasks):
        trajs, eps = [], []
        for g in range(groups):
            for r in range(G):
                i = len(trajs)
                trajs.append([{"kind": "bash", "cmd": f"echo {t}-{g}-{r}-{k}", "think_ms": think_ms,
                               "exec_ms_rec": 1.0, "exit": 0, "out_sha": OK_SHA} for k in range(steps)])
                eps.append({"traj": i, "episode_id": f"t{t}g{g}r{r}", "group_id": f"t{t}g{g}",
                            "rollout_idx": r, "train_step": g, "arrive_ms": (g * G + r) * arrive_gap_ms,
                            "timing": "abs"})
        out.append({"task_id": f"task{t}", "image": "img", "workdir": "/w", "setup": [],
                    "trajectories": trajs, "episodes": eps})
    return out


def write_trace(dir_, tasks, meta=None):
    path = Path(dir_) / "t.tasks.jsonl"
    path.write_text("".join(json.dumps(t) + "\n" for t in tasks))
    (Path(dir_) / "t.meta.json").write_text(json.dumps(meta or {"mode": "sync"}))
    return path


def args(**kw):
    base = dict(replay_mode="sync", trainers=1, park_tau=-1.0, think_scale=1.0, max_steps=None,
                time_limit_s=None, start="snapshot", oracle_every=1, net_steps="run", sample_period=0.01)
    base.update(kw)
    return SimpleNamespace(**base)


def test_schedule_helpers():
    eps = [Episode({"task_id": "t"}, {"episode_id": f"e{i}", "group_id": f"g{i // 2}",
                                      "train_step": 1 - i // 4, "arrive_ms": 100 * i}, []) for i in range(8)]
    steps = logical_steps(eps, 2)
    # Groups g2, g3 (train_step 0) come first, then g0, g1.
    assert [[e.id for e in s] for s in steps] == [["e4", "e5", "e6", "e7"], ["e0", "e1", "e2", "e3"]]
    assert [len(x) for x in deal(steps, 2)] == [1, 1]
    assert [len(x) for x in deal(steps, 3)] == [1, 1, 1]  # steps reused for more trainers
    starts = async_starts(eps, 2)
    assert len(starts) == 16 and starts[0][0] == 0.0
    assert abs(max(s for s, _ in starts) - (0.7 + 0.35)) < 1e-9
    assert park_extra(10.0, 2.0, 1.0, 0.4) == 0.4
    assert abs(park_extra(3.0, 2.0, 1.5, 0.4) - 0.9) < 1e-9


def test_sync_replay_with_parking():
    with tempfile.TemporaryDirectory() as d:
        path = write_trace(d, trace(think_ms=20.0))
        meta, eps = load_trace(path)
        server, rec = FakeServer(pause_s=0.03, resume_s=0.005, fail_exit_for={"echo 1-1-1-2"}), FakeRec()
        r = Replay(server, rec, args(park_tau=0.005, trainers=2), node_sampler=lambda: {"cgroup_current": 2**30})
        r.prepare(eps)
        counts = r.run(eps, groups_per_step=1)
    assert server.calls["snapshot"] == 2
    assert counts["episodes"] == 8 and counts["steps"] == 24
    assert server.calls["pause"] == 24 and server.calls["resume"] == 24
    # The pause (30 ms) overruns the think left after tau (15 ms): about 15 ms, plus the resume.
    extra = rec.values("step_extra_ms")
    assert len(extra) == 24 and min(extra) >= 15.0, extra
    assert len(rec.values("train_step_s")) == 4  # 4 groups, one per logical step
    assert all(c["ok"] for c in rec.checks if c["check"] == "episode ends as its oracle")
    assert len([c for c in rec.checks if c["check"] == "episode ends as its oracle"]) == 8
    assert rec.values("exit_match") == [23 / 24]
    assert rec.values("out_match") == [1.0]
    assert rec.values("peak_node_mem_mib") == [1024.0]
    assert server.live == set(), "a sandbox was left"
    assert all(s.get("park_tau") == 0.005 for s in rec.samples if s["metric"] == "step_extra_ms")


def test_no_parking_and_think_scale():
    with tempfile.TemporaryDirectory() as d:
        meta, eps = load_trace(write_trace(d, trace(think_ms=1000.0, tasks=1, groups=1, G=2, steps=2)))
        server, rec = FakeServer(), FakeRec()
        r = Replay(server, rec, args(think_scale=0.01, oracle_every=0))
        r.prepare(eps)
        t = time.monotonic()
        r.run(eps)
        wall = time.monotonic() - t
    assert server.calls["pause"] == 0 and 0.015 < wall < 1.0, wall
    assert rec.values("step_extra_ms") == [0.0] * 4
    infl = rec.values("train_step_inflation")
    assert len(infl) == 1 and infl[0] > 0.5, infl


def test_time_limit_and_async():
    with tempfile.TemporaryDirectory() as d:
        meta, eps = load_trace(write_trace(d, trace(think_ms=200.0, steps=10), {"mode": "async"}))
        server, rec = FakeServer(), FakeRec()
        r = Replay(server, rec, args(replay_mode="async", trainers=2, time_limit_s=0.3, oracle_every=0,
                                     start="cold"))
        r.prepare(eps)
        t = time.monotonic()
        counts = r.run(eps)
        wall = time.monotonic() - t
    assert wall < 1.5, wall
    assert counts["episodes"] == 0 and 0 < counts["steps"] < 160
    assert server.calls["create"] > 0 and server.calls["launch"] == 0
    assert server.live == set()
    assert all(not s.get("ok", True) for s in rec.samples if s["metric"] == "episode_s")


def test_max_steps_and_plain_tasks_file():
    with tempfile.TemporaryDirectory() as d:
        tasks = trace(tasks=1, groups=1, G=1, steps=5)
        for t in tasks:
            del t["episodes"]  # an E11 tasks file
        meta, eps = load_trace(write_trace(d, tasks))
        assert len(eps) == 1 and eps[0].group == "task0"
        server, rec = FakeServer(), FakeRec()
        r = Replay(server, rec, args(max_steps=2))
        r.prepare(eps)
        counts = r.run(eps)
    assert counts["steps"] == 2 and counts["episodes"] == 1
    assert [c["ok"] for c in rec.checks if c["check"] == "episode ends as its oracle"] == [True]


def main():
    for name, fn in sorted(globals().items()):
        if name.startswith("test_") and callable(fn):
            fn()
            print(f"ok  {name}")
    print("ALL OK")


if __name__ == "__main__":
    main()
