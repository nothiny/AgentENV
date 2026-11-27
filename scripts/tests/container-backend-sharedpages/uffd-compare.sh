#!/bin/bash
# Density and MADV_DONTNEED semantics of four ways to restore one dump N
# times, with CRIU alone (no server):
#   copy          plain restore: every page read into private memory
#   share-fail    --share-pages --share-pages-guard: pages map the dump's
#                 images copy-on-write; MADV_DONTNEED on them fails (EINVAL)
#   share-reread  --share-pages: the same, and MADV_DONTNEED reads the dump
#                 back instead of zeros
#   uffd          --lazy-pages with CRIU's lazy-pages daemon: pages arrive
#                 by userfaultfd (UFFDIO_COPY) when touched, and the daemon
#                 copies the rest in the background; MADV_DONTNEED is right
# The process holds MIB MiB of a pattern (pattern.c) and runs as a PID
# namespace's init, as a container's processes do. For each mode it reports
# the median restore time, the memory the N copies take (sum of Pss, and of
# private anonymous memory) idle a few seconds after the restore and after
# each copy read every page, whether every copy reads the pattern, and what
# MADV_DONTNEED then reading gives.
#
#   docker exec yzd-aenv-ct-dev bash /src/scripts/tests/container-backend-sharedpages/uffd-compare.sh
# UFFD_N (default 4), UFFD_MIB (default 512), UFFD_IDLE (seconds, default 5),
# SHARED_CRIU (default /state/criu-shared/criu).
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
CRIU=${SHARED_CRIU:-/state/criu-shared/criu}
N=${UFFD_N:-4}
MIB=${UFFD_MIB:-512}
IDLE=${UFFD_IDLE:-5}
WORK=$(mktemp -d /state/uffd-compare.XXXXXX)
cd "$WORK" || exit 1
PIDS=()
cleanup() {
    [ "${#PIDS[@]}" -gt 0 ] && kill -9 "${PIDS[@]}" 2>/dev/null
    wait 2>/dev/null
    rm -rf "$WORK"
}
trap cleanup EXIT

gcc -O2 -Wall -Wextra -Werror -static -o "$WORK/pattern" "$HERE/pattern.c" || { echo "cannot build pattern"; exit 1; }
PAT=$WORK/pat
mkdir -p "$PAT"

# Signals pid under label and prints the answer's words after the label.
ask() { # pid label signal
    echo "$2" > "$PAT/label"
    kill "-$3" "$1"
    for _ in $(seq 1 600); do
        local line
        line=$(grep "^$2 " "$PAT/log" | tail -1)
        if [ -n "$line" ]; then echo "${line#"$2 "}"; return; fi
        sleep 0.1
    done
    echo "no answer"
}
# MiB: sum of Pss and of private anonymous memory of the pids.
memory() { # pids...
    local p pss=0 anon=0 a b
    for p in "$@"; do
        read -r a b < <(awk '/^Pss:/{p=$2} /^Anonymous:/{a=$2} END {print p + 0, a + 0}' "/proc/$p/smaps_rollup" 2>/dev/null)
        pss=$((pss + ${a:-0})); anon=$((anon + ${b:-0}))
    done
    echo "$((pss / 1024)) $((anon / 1024))"
}

# The dump: the pattern as a PID namespace's init.
echo src > "$PAT/label"
unshare --pid --fork setsid "$WORK/pattern" "$PAT" "$MIB" </dev/null >/dev/null 2>&1 &
PIDS+=("$!")
for _ in $(seq 1 600); do grep -q '^src ready' "$PAT/log" 2>/dev/null && break; sleep 0.1; done
SRC=$(pgrep -P "$!" -x pattern)
mkdir -p "$WORK/img"
"$CRIU" dump -t "$SRC" -D "$WORK/img" -o dump.log -v4 </dev/null >/dev/null 2>&1 || {
    echo "dump failed: $(grep -m1 Error "$WORK/img/dump.log")"; exit 1; }
# Warm the page cache: every mode reads the images.
cat "$WORK"/img/pages-*.img > /dev/null

printf '%-13s %10s %14s %14s %16s %16s %8s %s\n' mode restore_ms idle_pss_MiB idle_anon_MiB read_pss_MiB read_anon_MiB verify "MADV_DONTNEED"
for mode in copy share-fail share-reread uffd; do
    case $mode in
    copy) opts=() ;;
    share-fail) opts=(--share-pages --share-pages-guard) ;;
    share-reread) opts=(--share-pages) ;;
    uffd) opts=(--lazy-pages) ;;
    esac
    pids=() times=()
    : > "$PAT/log"
    for i in $(seq 1 "$N"); do
        w=$WORK/$mode-$i
        mkdir -p "$w"
        if [ "$mode" = uffd ]; then
            "$CRIU" lazy-pages -D "$WORK/img" -W "$w" -o lazy.log -v4 </dev/null >/dev/null 2>&1 &
            PIDS+=("$!")
            for _ in $(seq 1 100); do [ -S "$w/lazy-pages.socket" ] && break; sleep 0.05; done
        fi
        start=$(date +%s%N)
        if ! "$CRIU" restore -D "$WORK/img" -W "$w" -d --pidfile "$w/pid" "${opts[@]}" \
            -o restore.log -v4 </dev/null >/dev/null 2>&1; then
            echo "$mode: restore $i failed: $(grep -m1 Error "$w/restore.log")"
            continue
        fi
        times+=($((($(date +%s%N) - start) / 1000000)))
        pids+=("$(cat "$w/pid")")
        PIDS+=("${pids[-1]}")
    done
    sleep "$IDLE"
    idle=$(memory "${pids[@]}")
    ok=0
    for i in "${!pids[@]}"; do
        [ "$(ask "${pids[$i]}" "$mode-read-$i" USR1 | cut -d' ' -f1-2)" = "verify ok" ] && ok=$((ok + 1))
    done
    read_=$(memory "${pids[@]}")
    dontneed=$(ask "${pids[0]}" "$mode-dontneed" ALRM | cut -d' ' -f2-3)
    median=$(printf '%s\n' "${times[@]}" | sort -n | awk '{a[NR] = $1} END {print a[int((NR + 1) / 2)]}')
    printf '%-13s %10s %14s %14s %16s %16s %8s %s\n' "$mode" "$median" ${idle% *} ${idle#* } ${read_% *} ${read_#* } "$ok/$N" "$dontneed"
    kill -9 "${pids[@]}" 2>/dev/null
done
echo
echo "(N=$N copies of $MIB MiB; memory columns are totals over the N copies)"
