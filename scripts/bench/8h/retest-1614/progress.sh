#!/usr/bin/env bash
set -u
b=/var/tmp/i_yinzida/aenv-ct/state/bench/8h-2026-12-02-r1614
date -Is; uptime
cat "$b/B/status.tsv" | tail -3
for phase in C D E F; do
    if [ -f "$b/$phase/phase.log" ]; then
        echo "$phase"
        tail -3 "$b/$phase/phase.log"
        find "$b/$phase" -maxdepth 4 -name exit-status -printf '%T@ %p\n' | sort -n | tail -2 | cut -d' ' -f2-
    fi
done
for rc in "$b"/{B,C,D,E,F}/exit-status "$b/driver-exit"; do
    if [ -r "$rc" ]; then echo "$rc $(cat "$rc")"; fi
done
df -h /var/tmp | tail -1
