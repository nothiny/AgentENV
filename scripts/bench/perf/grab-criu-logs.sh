#!/usr/bin/env bash
# Read-only: copies CRIU logs out of live round work dirs until the matrix ends.
out=/state/bench/perf-1130; dst=$out/criu-logs
mkdir -p "$dst"
while ! grep -q "EXIT=" "$out/matrix.log" 2>/dev/null; do
  for f in $(find "$out"/E*/.work.* -path "*/criu/*.log" -size +0 2>/dev/null); do
    exp=$(echo "$f" | sed -E "s#^$out/(E[0-9]+)/.*#\1#")
    sb=$(basename "$(dirname "$(dirname "$f")")")
    mkdir -p "$dst/$exp"
    cp -f "$f" "$dst/$exp/$sb.$(basename "$f")" 2>/dev/null
  done
  sleep 1
done
