#!/usr/bin/env python3
"""Check CRIU 4.1.1 merge-images with synthetic page images, without a running sandbox.

Run with the same capabilities and SHARED_CRIU as criu.sh.
"""
import os
import struct
import subprocess
import tempfile
from itertools import groupby
from pathlib import Path

CRIU = os.environ.get("SHARED_CRIU", "/state/criu-shared/criu")
PAGE = 4096
PAGES = range(773)  # Three 256-page batches and a short tail.


def varint(n):
    if n < 128:
        return bytes([n])
    return bytes([128 | (n & 127)]) + varint(n >> 7)


def record(data):
    return struct.pack("<I", len(data)) + data


def pagemap(present, split=False):
    # IMG_COMMON_MAGIC, PAGEMAP_MAGIC, then pagemap_head with pages_id=1.
    image = struct.pack("<II", 0x54564319, 0x56084025) + record(b"\x08\x01")
    # Leave an address gap halfway through. Split older layers further so a
    # contiguous file extent may span multiple parent pagemap entries.
    for (_, local, _), run in groupby(PAGES, lambda i: (i >= 400, i in present, i // 7 if split else 0)):
        indices = list(run)
        start = indices[0]
        addr = (1 + start + (start >= 400)) * PAGE
        flags = 4 if local else 1  # PE_PRESENT or PE_PARENT
        image += record(b"\x08" + varint(addr) + b"\x10" + varint(len(indices)) + b"\x20" + bytes([flags]))
    return image


def merge(work, top, keep, case):
    out = work / f"{case}-{keep}"
    out.mkdir()
    parent = out / "parent"
    parent.symlink_to(top)
    cmd = [CRIU, "merge-images", "-D", str(out), "-v4"]
    if os.getuid():
        cmd.append("--unprivileged")
    if keep:
        cmd.append("--keep-root")
    env = os.environ.copy()
    if case == "partial":
        env["CRIU_FAULT"] = "131"  # FI_PARTIAL_PAGES
    if case == "dedup":
        cmd.append("--auto-dedup")
    result = subprocess.run(cmd, env=env, capture_output=True, timeout=10)
    if case in ("dedup", "truncated"):
        assert result.returncode == 1 and parent.is_symlink() and parent.samefile(top), result.stderr[-512:]
        expected = b"--auto-dedup would modify" if case == "dedup" else b"Can't read async pr bytes (0 /"
        assert expected in result.stderr, result.stderr[-512:]
        return
    assert result.returncode == 0 and not parent.is_symlink(), result.stderr[-512:]
    if case == "partial":
        assert b"trim preadv" in result.stderr, "fault injection did not split a read"
    assert (out / "share-id").samefile(top / "share-id")
    return out


def check(work):
    # Interleaved writes, repeated overwrites and a run larger than a batch.
    changes = [set(PAGES), set(PAGES[::2]) | set(range(470, 750)), set(range(0, 450, 5)), set(range(1, 450, 11))]
    latest, originals = {}, {}
    for generation, changed in enumerate(changes):
        layer = work / str(generation)
        layer.mkdir()
        if generation:
            (layer / "parent").symlink_to(top)
        for i in changed:
            latest[i] = struct.pack("<II", generation + 1, i) * (PAGE // 8)
        originals[layer / "pagemap-1.img"] = pagemap(changed, split=generation < len(changes) - 1)
        originals[layer / "pages-1.img"] = b"".join(latest[i] for i in sorted(changed))
        top = layer
    for path, data in originals.items():
        path.write_bytes(data)
    (top / "share-id").write_text("test-version\n")
    for keep in (False, True):
        expected = set.union(*changes[1:]) if keep else set(PAGES)
        for case in ("normal", "partial"):
            out = merge(work, top, keep, case)
            assert (out / "pagemap-1.img").read_bytes() == pagemap(expected)
            assert (out / "pages-1.img").read_bytes() == b"".join(latest[i] for i in sorted(expected))
            print(f"PASS  keep-root={keep} {case} ({len(expected)} pages)")
        # Auto-dedup would punch holes in immutable input images.
        merge(work, top, keep, "dedup")
        for path, data in originals.items():
            assert path.read_bytes() == data, path
        print(f"PASS  keep-root={keep} rejects auto-dedup without modifying inputs")

    # A short read followed by EOF must fail without publishing an incomplete merge.
    os.truncate(top / "pages-1.img", PAGE + 333)
    for keep in (False, True):
        merge(work, top, keep, "truncated")
        print(f"PASS  keep-root={keep} rejects truncated image and retains parent")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O to enable the image checks")
    with tempfile.TemporaryDirectory(prefix="criu-merge-") as tmp:
        check(Path(tmp))
