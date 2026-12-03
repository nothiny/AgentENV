"""Server configurations compared by the benchmark (spec section 2)."""

from dataclasses import dataclass, field
import os
import re
from pathlib import Path

BASE_CONFIG = Path("/src/scripts/tests/container-backend-c0/c0.toml")
SHARED_CRIU = os.environ.get("BENCH_CRIU", "/state/criu-shared/criu")


@dataclass(frozen=True)
class Profile:
    name: str
    backend: str  # "firecracker" or "container"
    runtime: str = "runc"
    container: dict = field(default_factory=dict)
    note: str = ""

    def server_toml(self, overrides=None):
        """The server config: c0's, with this profile's backend and keys."""
        text = BASE_CONFIG.read_text()
        text = re.sub(r"^enabled_backends = .*", f'enabled_backends = ["{self.backend}"]',
                      text, count=1, flags=re.M)
        tools_version = os.environ.get("BENCH_TOOLS_VERSION")
        tools_url = os.environ.get("BENCH_TOOLS_URL")
        if tools_version and tools_url:
            text = re.sub(r"^\[tools\]\n",
                          f'[tools]\nversion = "{tools_version}"\nurl = "{tools_url}"\n',
                          text, count=1, flags=re.M)
        ublk = os.environ.get("BENCH_UBLK")
        if ublk:
            text = re.sub(r"^daemon_binary_path = .*", f"daemon_binary_path = {toml_value(ublk)}",
                          text, count=1, flags=re.M)
        # BENCH_POOL_LOW: warm network slots (and Firecracker processes) kept
        # ready from the start, for bursts of launches (E3/E4 at N=32).
        pool_low = os.environ.get("BENCH_POOL_LOW")
        if pool_low:
            low_v = int(pool_low)
            text = re.sub(r"^low_watermark = .*", f"low_watermark = {low_v}",
                          text, count=1, flags=re.M)
            text = re.sub(r"^high_watermark = (\d+)",
                          lambda m: f"high_watermark = {max(int(m.group(1)), low_v)}",
                          text, count=1, flags=re.M)
        keys = {}
        if self.backend == "container":
            keys = {"runtime": self.runtime, **self.container, **(overrides or {})}
        elif overrides:
            keys = dict(overrides)
        if keys and self.backend == "container":
            text += "\n[container]\n" + "".join(f"{k} = {toml_value(v)}\n" for k, v in keys.items())
        return text


def toml_value(value):
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return str(value)
    return '"' + str(value).replace("\\", "\\\\").replace('"', '\\"') + '"'


SHARED = {"shared_pages": True, "criu_path": SHARED_CRIU, "shared_pages_discard": "fail"}

PROFILES = {
    p.name: p for p in [
        Profile("FC", "firecracker", note="Firecracker as deployed"),
        Profile("CT-runc", "container", "runc"),
        Profile("CT-crun", "container", "crun"),
        Profile("CT-share", "container", "runc", dict(SHARED)),
        Profile("CT-share-crun", "container", "crun", dict(SHARED)),
        Profile("CT-reread", "container", "runc", {**SHARED, "shared_pages_discard": "reread"},
                note="measurement only: breaks allocators that expect zeroed pages"),
        Profile("CT-runc-u", "container", "runc", {"user_namespace": True, "criu_path": SHARED_CRIU},
                note="hardened: per-sandbox user namespace"),
        Profile("CT-share-u", "container", "runc", {**SHARED, "user_namespace": True},
                note="hardened: shared pages + per-sandbox user namespace"),
        Profile("CT-nopre", "container", "runc", {"pre_dump_min_mb": 1 << 40},
                note="ablation: no pre-dump"),
        # A2, the evolution ablation: CT-share-u without background merges, and
        # also without mapping from the chain root (needs the D3 CRIU).
        Profile("CT-share-u-rootmap", "container", "runc",
                {**SHARED, "user_namespace": True, "dump_flatten_depth": 0},
                note="ablation: root mapping, no merge"),
        Profile("CT-share-u-naive", "container", "runc",
                {**SHARED, "user_namespace": True, "dump_flatten_depth": 0,
                 "shared_pages_root_map": False},
                note="ablation: neither root mapping nor merge"),
    ]
}


def get(name):
    try:
        return PROFILES[name]
    except KeyError:
        raise SystemExit(f"unknown profile {name!r}; known: {', '.join(PROFILES)}")
