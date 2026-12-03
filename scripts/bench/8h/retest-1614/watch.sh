#!/usr/bin/env bash
set -u
base=/var/tmp/i_yinzida/aenv-ct/state/bench/8h-2026-12-02-r1614
for cycle in $(seq 1 10); do
    if [ -r "$base/driver-exit" ]; then break; fi
    if [ -r "$base/B/exit-status" ] && [ "$(cat "$base/B/exit-status")" -ge 124 ]; then break; fi
    if [ -r "$base/driver.pid" ] && ! kill -0 "$(cat "$base/driver.pid")" 2>/dev/null; then break; fi
    sleep 5
done
bash /home/i_yinzida/AgentENV-ct/scripts/bench/8h/retest-1614/progress.sh
