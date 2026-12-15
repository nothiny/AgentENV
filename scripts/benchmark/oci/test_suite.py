"""Unit tests for the multi-process benchmark workloads, telemetry, and report generator."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from report import render_markdown
from workloads import INSPECT_TREE_PY, build_registry, parse_probe_output, state_key
from workloads.tree import GUEST_TREE_PY, PROBE_TREE_PY


class MultiProcessSuiteTests(unittest.TestCase):
    def test_registry_and_memory_budgets(self):
        reg = build_registry(tree_mib=512)
        self.assertEqual(
            list(reg.keys()),
            ["T1-single", "T2-medium", "T3-large", "T4-extreme", "W1-coding", "W2-jupyter", "W3-chromium"],
        )
        for name in ("T1-single", "T2-medium", "T3-large", "T4-extreme", "W1-coding", "W2-jupyter"):
            self.assertEqual(reg[name].memory_mb, 4096)
            self.assertEqual(reg[name].cpu_count, 4)
        self.assertEqual(reg["W3-chromium"].memory_mb, 8192)
        self.assertEqual(reg["W3-chromium"].cpu_count, 4)

    def test_inspect_tree_script_outputs_valid_metrics(self):
        sleeper = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(10)"])
        try:
            out = subprocess.check_output([sys.executable, "-c", INSPECT_TREE_PY], text=True)
            stats = json.loads(out.strip())
            for key in ("proc_count", "thread_count", "vma_count", "fd_count", "guest_rss_mib", "top_comms"):
                self.assertIn(key, stats)
            self.assertGreaterEqual(stats["proc_count"], 1)
            self.assertGreaterEqual(stats["thread_count"], stats["proc_count"])
        finally:
            sleeper.terminate()
            sleeper.wait(timeout=5)

    def test_guest_tree_distinct_vmas_pipes_and_mutate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "root"
            vol = Path(tmp) / "vol"
            root.mkdir()
            vol.mkdir()
            script = root / "guest_tree.py"
            script.write_text(GUEST_TREE_PY)
            proc = subprocess.Popen(
                [sys.executable, str(script), str(root), str(vol), "8", "4", "3", "16", "4"],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            )
            try:
                deadline = time.monotonic() + 30
                while time.monotonic() < deadline:
                    if (root / "ready").exists() and (root / "ctl.sock").exists():
                        break
                    if proc.poll() is not None:
                        self.fail(f"guest_tree exited early ({proc.returncode}): {proc.stderr.read()}")
                    time.sleep(0.05)
                else:
                    self.fail("guest_tree did not become ready")

                # Verify guard pages actually created distinct VMAs in /proc/<pid>/maps.
                maps = Path(f"/proc/{proc.pid}/maps").read_text()
                guard_vmas = sum(1 for line in maps.splitlines() if " ---p " in line)
                self.assertGreaterEqual(guard_vmas, 8)

                probe_code = PROBE_TREE_PY.replace("/root/probe/ctl.sock", str(root / "ctl.sock"))
                out0 = subprocess.check_output([sys.executable, "-c", probe_code, "0"], text=True)
                s0 = parse_probe_output(out0)
                self.assertEqual(s0["generation"], 0)
                self.assertEqual(s0["workers"], 4)
                self.assertEqual(s0["threads"], 12)

                out1 = subprocess.check_output([sys.executable, "-c", probe_code, "1"], text=True)
                s1 = parse_probe_output(out1)
                self.assertEqual(s1["nonce"], s0["nonce"])
                self.assertEqual(s1["generation"], 1)
                self.assertNotEqual(s1["digest"], s0["digest"])
                self.assertEqual((root / "marker").read_text().strip(), "1")
                self.assertEqual((vol / "marker").read_text().strip(), "1")

                # Re-checking without mutate preserves generation and digest.
                out2 = subprocess.check_output([sys.executable, "-c", probe_code, "0"], text=True)
                self.assertEqual(state_key(parse_probe_output(out2)), state_key(s1))
            finally:
                proc.terminate()
                proc.wait(timeout=10)
                proc.stdout.close()
                proc.stderr.close()

    def test_report_markdown_renders_success_and_failure(self):
        manifest = {"machine": "x86_64", "kernel": "6.8.0", "cpus": 128, "count": 4, "rounds": 3, "tree_mib": 512}
        results = [
            {
                "workload": "T1-single",
                "profile": "firecracker",
                "memory_mb": 4096,
                "ok": True,
                "passed_rounds": 3,
                "rounds": 3,
                "tree_stats": {"proc_count": 3, "thread_count": 5, "vma_count": 120, "fd_count": 30, "guest_rss_mib": 530.0},
                "summary": {
                    "capture_api_ms": {"n": 3, "p50": 500.0, "p95": 520.0},
                    "launch_api_ms": {"n": 12, "p50": 80.0, "p95": 95.0},
                    "launch_to_command_ms": {"n": 12, "p50": 120.0, "p95": 135.0},
                    "launch_all_verified_ms": {"n": 3, "p50": 310.0, "p95": 330.0},
                    "launch_total_pss_mib": {"n": 3, "p50": 620.0, "p95": 630.0},
                    "recapture_api_ms": {"n": 3, "p50": 150.0, "p95": 160.0},
                    "pause_api_ms": {"n": 3, "p50": 90.0, "p95": 95.0},
                    "resume_to_command_ms": {"n": 3, "p50": 110.0, "p95": 120.0},
                    "fork_api_ms": {"n": 3, "p50": 140.0, "p95": 150.0},
                },
            },
            {
                "workload": "W3-chromium",
                "profile": "copy",
                "memory_mb": 8192,
                "ok": False,
                "passed_rounds": 0,
                "rounds": 3,
                "tree_stats": {"proc_count": 18, "thread_count": 210, "vma_count": 3200, "fd_count": 900, "guest_rss_mib": 680.0},
                "error": "RuntimeError: criu dump failed",
                "diagnostics": ["criu error: unsupported fd"],
            },
        ]
        md = render_markdown(manifest, results)
        self.assertIn("`T1-single`", md)
        self.assertIn("`W3-chromium`", md)
        self.assertIn("Failure Diagnostics", md)
        self.assertIn("criu error: unsupported fd", md)


if __name__ == "__main__":
    unittest.main()
