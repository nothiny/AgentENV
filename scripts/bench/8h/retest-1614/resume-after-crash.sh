#!/usr/bin/env bash
set -euo pipefail
base=/var/tmp/i_yinzida/aenv-ct/state/bench/8h-2026-12-02-r1614
box=/state/bench/8h-2026-12-02-r1614
s=/home/i_yinzida/AgentENV-ct/scripts/bench/8h/retest-1614
cs=/src/scripts/bench/8h/retest-1614
test "$(cat "$base/C/exit-status")" = 125
test ! -f "$base/C/recheck-host.pid"
echo "$$" > "$base/C/recheck-host.pid"
mkdir -p "$base/C/initial-dispatch"
cp "$base/C/"{baseline-before.txt,baseline-after.txt,exit-status,phase.log,host-start.txt,host-end.txt} "$base/C/initial-dispatch/"
docker exec -u 0 -e HOME=/root yzd-aenv-ct-dev bash -c '
    set -euo pipefail; source "$1/common.sh"; preflight
    p=$2/work/.work.OMcs60
    before=$(baseline)
    test "$before" = "$(cat "$2/A/baseline-before.txt")"
    echo "$before"
    for oldpid in 2051356 2051480; do
        if [ -r "/proc/$oldpid/mountinfo" ] && grep -Fq ".work.OMcs60" "/proc/$oldpid/mountinfo"; then exit 125; fi
    done
    mkdir -p "$2/C/crash/initial-private-logs"
    (cd "$p" && find . -xdev -type f -name "*.log" -size -20M -exec cp --parents -t "$2/C/crash/initial-private-logs" -- {} +)
    safe_remove_dir "$p"
' cleanup "$cs" "$box" > "$base/C/initial-dispatch/cleanup.txt" 2>&1
{ date -Is; uptime; } > "$base/C/recheck-start.txt"
rc=0
docker exec -u 0 -e HOME=/root -e C_RECHECK=1 -e AENV_8H_RUN=r1614 yzd-aenv-ct-dev bash "$cs/run-bench-phase.sh" C "$box" > "$base/C/recheck-phase.log" 2>&1 || rc=$?
{ date -Is; uptime; echo "exit=$rc"; } > "$base/C/host-end.txt"
test "$rc" -lt 124 || exit "$rc"
bash "$s/phase-reports.sh" >> "$base/H/report-driver.log" 2>&1 &
bash "$s/record.sh" "$base"
