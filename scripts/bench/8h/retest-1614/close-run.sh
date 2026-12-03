#!/usr/bin/env bash
set -euo pipefail
export TZ=Asia/Shanghai
b=/var/tmp/i_yinzida/aenv-ct/state/bench/8h-2026-12-02-r1614
repo=/home/i_yinzida/AgentENV-ct
suite=$repo/scripts/bench/8h/retest-1614
box=yzd-aenv-ct-dev
for phase in A B C D E F G X; do test -s "$b/$phase/exit-status"; done
test -s "$b/D/bounded-repeat-exit"
test -s "$b/F/retention-repeat/exit-status"
test -s "$b/X/end.txt"
test -s "$b/X/watermark-control/exit-status"
test -s "$b/X/parent-pages-control/exit-status"
test -s "$b/E/rl-retry/exit-status"
python3 -B "$suite/x-coverage.py" "$b" --final > "$b/H/appendix-coverage-final.txt"
docker exec -u 0 -e HOME=/root "$box" bash /src/scripts/bench/8h/retest-1614/final-test-baseline.sh > "$b/H/final-baseline-run.log" 2>&1
docker exec -u developer "$box" bash -c 'cd /src && git rev-parse HEAD && git status --short --branch' > "$b/H/git-after.txt"
python3 -B "$suite/manifest.py" "$repo/scripts/benchmark" > "$b/H/benchmark-after.json"
cmp "$b/H/benchmark-before.json" "$b/H/benchmark-after.json"
test "$(head -1 "$b/H/git-after.txt")" = 1363145ac8fcded17523912e2b1f6aad77cd2d46
tail -n +2 "$b/H/git-after.txt" | cmp "$b/H/tracked-after-c.txt" -
find "$repo" -maxdepth 1 -type f \( -name core -o -name 'core.[0-9]*' \) -newer "$b/host-start.txt" > "$b/H/new-core-files.txt"
test ! -s "$b/H/new-core-files.txt"
cmp "$b/A/baseline-before.txt" "$b/H/final-baseline.txt"
for f in launch-concurrency.png e5-resume.png pss-concurrency.png; do test -s "$b/H/$f"; done
{ date -Is; uptime; echo exit=0; } > "$b/H/end.txt"
echo 0 > "$b/H/exit-status"
python3 -B "$suite/close-report.py" "$b"
bash "$suite/refresh.sh"
cp "$suite/../ISSUES.md" "$b/H/ISSUES.md"
cmp "$b/H/RESULTS.md" "$suite/../RESULTS.md"
date -Is > "$b/H/finished"
