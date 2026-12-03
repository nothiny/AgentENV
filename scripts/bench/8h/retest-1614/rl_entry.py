"""Run the supplied guest workload under developer in each disposable guest."""
import os
from pathlib import Path
import shlex
import sys

sys.path.insert(0, "/src/scripts/benchmark")
import bench
from aenvbench import rl


class DeveloperReplayer(rl.Replayer):
    def install(self, sid):
        directory = shlex.quote(self.wd)
        command = (
            "set -e; id developer >/dev/null 2>&1 || useradd -m -u 1052 -s /bin/bash developer; "
            f"install -d -o developer {directory} /tmp/bench-rl; "
            "cat > /tmp/bench-rl/edit.py <<'EOF'\n" + rl.EDIT_HELPER + "\nEOF"
        )
        result = self.server.exec(sid, command)
        if result["code"]:
            raise RuntimeError(f"guest developer setup: {result['stderr'][:300]}")

    def sh(self, sid, command, timeout=120, cd=True):
        command = command.replace("/root/bench/edit.py", "/tmp/bench-rl/edit.py")
        prefix = f"cd {shlex.quote(self.wd)} && " if cd else ""
        inner = f"{prefix}{self.env}{command}"
        return self.server.exec(sid, "runuser -u developer -- bash -c " + shlex.quote(inner),
                                timeout=timeout)


rl.Replayer = DeveloperReplayer
if "--exp" in sys.argv and sys.argv[sys.argv.index("--exp") + 1] == "E12":
    from cold_trace import FirstColdTrace
    bench.Server = FirstColdTrace
out=Path(sys.argv[sys.argv.index("--out")+1])
import rl_cache
if os.environ.get("BENCH_USE_RL_SEED")=="1":
    rl_cache.use_seed(out)
status=bench.main()
if status==0 and out.is_relative_to(rl_cache.BASE/"E") and os.environ.get("BENCH_USE_RL_SEED")!="1":
    try:
        rl_cache.save(out)
    except (OSError, RuntimeError) as error:
        (out/"seed-capture-error.txt").write_text(str(error))
raise SystemExit(status)
