#!/usr/bin/env bash
set -u
b=/var/tmp/i_yinzida/aenv-ct/state/bench/8h-2026-12-02-r1614
s=/home/i_yinzida/AgentENV-ct/scripts/bench/8h/retest-1614
deadline=$(cat "$b/deadline.epoch")
echo "$$" > "$b/H/report-driver.pid"
for phase in B C D E F; do
    while [ ! -f "$b/$phase/exit-status" ]; do
        [ "$(date +%s)" -lt "$((deadline-300))" ] || exit 124
        sleep 25
    done
    { date -Is; echo "phase: $phase"; bash "$s/refresh.sh"; } >> "$b/H/report-refresh.log" 2>&1 || exit 1
    [ "$(cat "$b/$phase/exit-status")" -lt 124 ] || exit 125
done
