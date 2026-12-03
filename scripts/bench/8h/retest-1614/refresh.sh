#!/usr/bin/env bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
s=/home/i_yinzida/AgentENV-ct/scripts/bench/8h/retest-1614
b=/var/tmp/i_yinzida/aenv-ct/state/bench/8h-2026-12-02-r1614
for program in extract reasons functional soak-errors operations claims rl_compare rl-stages rl-scale rl-image rl-cache-report ready launch-phases pss-compare merge-windows resume-stages coverage lazy-evidence lazy-budget audit waves pool-report parent-report archive-report rollover-report long-depth x-coverage appendix report; do
    python3 -B "$s/$program.py" "$b"
done
cp "$b/H/RESULTS.md" "$s/../RESULTS.md"
