"""Unprivileged checks for the guest workload and benchmark driver."""
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest

from node import page_images
from run import HERE, PROFILES, Trial, summarize


class FakeTrial(Trial):
    """In-memory API for exercising the driver, never used to produce samples."""

    def __init__(self, root, profile):
        super().__init__(profile, root, SimpleNamespace(
            port=18000, bin=root, tools_url=None, criu=root / "criu",
            image="test", mib=1, count=2, command="true"))
        self.boxes = {}
        self.snaps = {}
        self.volumes = set()
        self.serial = 0
        self.lock = threading.Lock()
        self.node = SimpleNamespace(stdin=io.StringIO(), stdout=io.StringIO("123.5\n"))
        self.partial = False
        self.incremental = True
        self.leak = False
        self.paused = False
        self.restarted = False
        self.log.touch()

    def event(self, sid, message, **values):
        with self.log.open("a") as log:
            print(json.dumps({"fields": dict(values, container="aenv-" + sid, message=message)}),
                  file=log)

    def create(self, generation):
        self.serial += 1
        sid = str(self.serial)
        self.boxes[sid] = generation
        self.ready(sid)
        return {"sandboxID": sid, "backend": self.backend}

    def ready(self, sid):
        self.event(sid, "container ready", restored=True, shared_pages=self.profile == "shared")

    def api(self, method, path, body=None):
        with self.lock:
            return self.request(method, path, body)

    def request(self, method, path, body):
        if path == "/volumes":
            self.volumes.add(body["name"])
        elif path == "/sandboxes-cold":
            return self.create(0)
        elif path == "/sandboxes":
            return self.create(self.snaps[body["templateID"]])
        elif path.startswith("/volumes/"):
            self.volumes.remove(path.split("/")[-1])
        elif path.startswith("/snapshots/"):
            del self.snaps[path.split("/")[-1]]
        else:
            sid = path.split("/")[2]
            if method == "DELETE":
                del self.boxes[sid]
            elif method == "GET":
                return {"volumeMounts": [], "state": "paused" if self.paused else "running"}
            elif path.endswith("/snapshots"):
                self.snaps[body["name"]] = self.boxes[sid]
                self.event(sid, "container captured for a snapshot", frozen_ms=5,
                           shared_parent=self.incremental and bool(self.boxes[sid]))
                self.event(sid, "container snapshot dump chain layered", levels=len(self.snaps),
                           packed_bytes=1024, chain_bytes=2048, pack_ms=3)
                self.event(sid, "container snapshot dump archived", archive_bytes=4096, pack_ms=6)
                return {"snapshotID": body["name"]}
            elif path.endswith("/pause"):
                self.paused = True
            elif path.endswith("/resume"):
                self.paused = False
                self.ready(sid)
                return {"sandboxID": sid}
            elif path.endswith("/fork"):
                return [{"sandbox": self.create(self.boxes[sid])}
                        for _ in range(body["count"] - int(self.partial))]
            else:
                raise AssertionError(path)

    def stop(self):
        assert self.paused

    def start(self):
        self.restarted = True

    def exec(self, sid, command):
        assert sid in self.boxes

    def probe(self, sid, write=False):
        if self.leak and write:
            for box in self.boxes:
                self.boxes[box] += 1
        else:
            self.boxes[sid] += int(write)
        return ["nonce", str(self.boxes[sid]), str(self.boxes[sid] % 2)]


class BenchmarkTests(unittest.TestCase):
    def test_guest(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            volume = root / "volume"
            volume.mkdir()
            trial = FakeTrial(root, "copy")

            def execute(sid, command):
                return subprocess.check_output(
                    ["sh", "-ec", command.replace("/root/probe", tmp)], text=True, timeout=5)

            trial.exec = execute
            with subprocess.Popen([sys.executable, HERE / "guest.py", root, volume, "1"]) as child:
                try:
                    for _ in range(200):
                        if (root / "pid").exists() and (root / "pid").read_text():
                            break
                        time.sleep(0.01)
                    self.assertEqual((root / "pid").read_text(), str(child.pid))
                    first = Trial.probe(trial, "box")
                    changed = Trial.probe(trial, "box", write=True)
                    self.assertEqual(first[0], changed[0])
                    self.assertEqual(changed[1], "1")
                    self.assertNotEqual(first[2], changed[2])
                    self.assertEqual(Trial.probe(trial, "box"), changed)
                    (volume / "marker").write_text("0")
                    with self.assertRaisesRegex(RuntimeError, "invalid process or disk"):
                        Trial.probe(trial, "box")
                finally:
                    child.terminate()

    def test_config(self):
        with tempfile.TemporaryDirectory() as tmp:
            for profile in PROFILES:
                root = Path(tmp) / profile
                root.mkdir()
                FakeTrial(root, profile)
                conf = (root / "server.toml").read_text()
                self.assertEqual("criu_path =" in conf, profile == "shared")
                self.assertEqual('snapshot_dump_layout = "chain"' in conf, profile == "shared")
                self.assertEqual('snapshot_dump_layout = "self-contained"' in conf, profile == "copy")
                self.assertEqual('[container]' in conf, profile != "firecracker")

    def test_profiles(self):
        for profile in PROFILES:
            with self.subTest(profile=profile), tempfile.TemporaryDirectory() as tmp:
                trial = FakeTrial(Path(tmp), profile)
                row = trial.round(restart=True)
                self.assertTrue(trial.restarted)
                self.assertEqual(len(row["launch_api_ms"]), 2)
                self.assertEqual(row["launch_total_pss_mib"], 123.5)
                self.assertEqual("recapture_chain_bytes" in row, profile == "shared")
                self.assertFalse(trial.boxes or trial.snaps or trial.volumes)

    def test_failed_round_cleanup(self):
        for flag, message in (("partial", "partial fork"), ("incremental", "incremental"),
                              ("leak", "write leaked")):
            with self.subTest(flag=flag), tempfile.TemporaryDirectory() as tmp:
                trial = FakeTrial(Path(tmp), "shared")
                setattr(trial, flag, not getattr(trial, flag))
                with self.assertRaisesRegex(RuntimeError, message):
                    trial.round()
                self.assertFalse(trial.boxes or trial.snaps or trial.volumes)

    def test_stale_or_fallback_restore(self):
        with tempfile.TemporaryDirectory() as tmp:
            trial = FakeTrial(Path(tmp), "shared")
            trial.ready("box")
            offset = trial.log.stat().st_size
            trial.event("box", "container ready", restored=True, shared_pages=False)
            with self.assertRaisesRegex(RuntimeError, "fallback"):
                trial.verify_restore("box", offset)
            with self.assertRaisesRegex(RuntimeError, "missing restore"):
                trial.verify_restore("box", trial.log.stat().st_size)

    def test_images_and_summary(self):
        maps = """aa-bb rw-p 0000 00:01 42 /dump/pages-1.img
bb-cc rw-p 0000 00:02 42 /dump/other.img"""
        self.assertEqual(page_images(maps), {("00:01", "42")})
        self.assertEqual(summarize([{"m": [i, i + 1]} for i in range(0, 20, 2)])["m"],
                         {"n": 20, "p50": 9.5, "p95": 18})


if __name__ == "__main__":
    unittest.main()
