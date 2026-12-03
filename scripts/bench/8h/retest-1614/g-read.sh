#!/usr/bin/env bash
set -euo pipefail
ulimit -c 0
export TZ=Asia/Shanghai
case "$1" in /state/bench/8h-2026-12-02-r1614/G) ;; *) exit 2;; esac
out=$1
cd /src
run=/src/scripts/bench/8h/retest-1614
{ date -Is; uptime; df -h /var/tmp; } > "$out/start.txt"
git diff --stat fe480ae..HEAD -- src/sandbox/container images/criu > "$out/change-list.txt"
git diff fe480ae..HEAD -- src/sandbox/container images/criu > "$out/subject.diff"
git show --format=fuller 1363145 -- src/sandbox/container > "$out/1363145.diff"
python3 -B "$run/repro/bench_samples.py" > "$out/E4-empty-fork.jsonl"
python3 -B "$run/repro/empty_live.py" > "$out/E14-empty-live.jsonl"
python3 -B "$run/repro/cache_size.py" "$out/sparse-fixture" > "$out/cache-size.json"
test_bin=$(sed -n 's/.*Running unittests src\/lib.rs (\([^)]*\)).*/\1/p' "${out%/G}/A/agentenv-lib.log" | head -1)
if [ -x "$test_bin" ]; then
    mkdir "$out/unit-tmp"
    status=0
    TMPDIR="$out/unit-tmp" DEBUGINFOD_URLS= gdb -q -nx -batch -iex 'set auto-load off' -iex 'set debuginfod enabled off' -x "$run/repro/cache-count.gdb" "$test_bin" > "$out/cache-metadata-debug.txt" 2>&1 || status=$?
    echo "gdb_exit=$status" >> "$out/cache-metadata-debug.txt"
fi
source "$run/common.sh"
if [ -d "$out/unit-tmp" ]; then safe_remove_dir "$out/unit-tmp" >> "$out/cleanup.log"; fi
safe_remove_dir "$out/sparse-fixture" >> "$out/cleanup.log"
{ date -Is; uptime; echo exit=0; } > "$out/end.txt"
