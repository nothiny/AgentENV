#!/usr/bin/env bash
set -euo pipefail
base=${1:?result directory}
case "$base" in /var/tmp/i_yinzida/aenv-ct/state/bench/8h-2026-12-02-r1614) ;; *) exit 2;; esac
cd /home/i_yinzida/AgentENV-ct
box=/state/bench/8h-2026-12-02-r1614
run=/src/scripts/bench/8h/retest-1614
deadline=$(cat "$base/deadline.epoch")
echo "$$" > "$base/driver.pid"
for phase in C D E F; do
    while [ ! -f "$base/B/exit-status" ]; do
        (( $(date +%s) < deadline - 300 )) || exit 124
        sleep 5
    done
    test "$(cat "$base/B/exit-status")" -lt 124 || exit 125
    if [ -e "$base/$phase/exit-status" ]; then
        test "$(cat "$base/$phase/exit-status")" -lt 124 || exit 125
        continue
    fi
    (( $(date +%s) < deadline - 300 )) || exit 124
    test -z "$(docker exec -u developer yzd-aenv-ct-dev ss -H -ltn 'sport = :18000')" || exit 125
    { date -Is; uptime; df -h /var/tmp; } > "$base/$phase/host-start.txt"
    rc=0
    docker exec -u 0 -e HOME=/root -e AENV_8H_RUN=r1614 -e DEADLINE="$deadline" yzd-aenv-ct-dev bash "$run/run-bench-phase.sh" "$phase" "$box" > "$base/$phase/phase.log" 2>&1 || rc=$?
    { date -Is; uptime; echo "exit=$rc"; } > "$base/$phase/host-end.txt"
    if ((rc >= 124)); then exit "$rc"; fi
done
echo 0 > "$base/driver-exit"
