#!/usr/bin/env bash
set -euo pipefail
cd /src
s=/src/scripts/bench/8h/retest-1614
b=/state/bench/8h-2026-12-02-r1614/G
source "$s/common.sh"
test "$(id -u)" = 1052
work=$b/lazy-repro-fixture
mkdir "$work"
shopt -s nullglob
libs=(/target/debug/deps/libanyhow-*.rlib)
test "${#libs[@]}" -ge 1
exec > "$b/lazy-source-repro.log" 2>&1
date -Is; uptime
for lib in "${libs[@]}"; do
    if rustc --edition=2024 -A dead_code --crate-name aenv_lazy_parent_observation --extern "anyhow=$lib" -L dependency=/target/debug/deps "$s/repro/materialize-parent.rs" -o "$work/trace-parent"; then break; fi
done
test -x "$work/trace-parent"
for i in 1 2 3; do "$work/trace-parent" "$work/r$i"; done
safe_remove_dir "$work"
date -Is; uptime; echo 'exit=0'
