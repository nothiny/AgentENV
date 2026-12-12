"""A resident Python process. Only the PID and two generation markers live on disk."""
import hashlib
import mmap
import os
from pathlib import Path
import signal
import sys


def serve(root, volume, mib):
    size = mib << 20
    data = mmap.mmap(-1, size, flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS)
    for offset in range(0, size, 1 << 20):
        data[offset:offset + (1 << 20)] = os.urandom(1 << 20)

    # The nonce and generation must come back with the process. Never reload
    # them from the filesystem, even when the same PID is reused.
    nonce = os.urandom(16).hex()
    generation = 0
    markers = (root / "marker", volume / "marker")

    def publish():
        for path in markers:
            with path.open("w") as f:
                f.write(str(generation))
                f.flush()
                os.fsync(f.fileno())

    publish()
    signals = {signal.SIGUSR1, signal.SIGUSR2}
    signal.pthread_sigmask(signal.SIG_BLOCK, signals)
    (root / "pid").write_text(str(os.getpid()))
    while True:
        if signal.sigwait(signals) == signal.SIGUSR2:
            # Dirty one byte in every hundredth 4 KiB page.
            for offset in range(0, size, 409600):
                data[offset] ^= 1
            generation += 1
            publish()
        if any(p.read_text() != str(generation) for p in markers):
            result = "inconsistent filesystem"
        else:
            result = f"{nonce} {generation} {hashlib.sha256(data).hexdigest()}"
        (root / "reply.tmp").write_text(result)
        (root / "reply.tmp").replace(root / "reply")


if __name__ == "__main__":
    serve(Path(sys.argv[1]), Path(sys.argv[2]), int(sys.argv[3]))
