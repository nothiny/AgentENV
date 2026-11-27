#!/bin/bash
# Checks a CRIU built by images/criu/build.sh on the cases --share-pages
# must leave alone or get right, without the server: each case is dumped,
# restored with --share-pages in a new PID namespace, and checks its own
# memory (criucase.c).
#   tree  a child forked from its parent dropped half of an inherited
#         mapping: it must read zeros there, not the parent's pages.
#   rwx   a read-write-execute mapping must still execute after restore.
#   adjacent  two adjacent mappings, one run in the dump: both shared.
#   holes     a mapping with untouched pages and pages rewritten after the
#             pre-dump: shared apart from those.
# Each case states how much of its memory must come mapped from the dump
# (file-backed Rss of the restored processes after they read it all).
# Each case runs with a plain dump and with a pre-dump parent (the
# restorer's mapping path and the premapped path).
#
#   docker exec yzd-aenv-ct-dev bash /src/scripts/tests/container-backend-sharedpages/criu.sh
# SHARED_CRIU (default /state/criu-shared/criu).
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
CRIU=${SHARED_CRIU:-/state/criu-shared/criu}
WORK=$(mktemp -d /state/sharedpages-criu.XXXXXX)
# A case that crashes leaves its core here, not in the caller's directory.
cd "$WORK" || exit 1
FAILURES=0
PIDS=()
cleanup() {
    [ "${#PIDS[@]}" -gt 0 ] && kill -9 "${PIDS[@]}" 2>/dev/null
    wait 2>/dev/null
    rm -rf "$WORK"
}
trap cleanup EXIT
REPORTED=0
pass() { echo "PASS  $*"; REPORTED=$((REPORTED + 1)); }
fail() { echo "FAIL  $*"; FAILURES=$((FAILURES + 1)); REPORTED=$((REPORTED + 1)); }
# Lines of FILE matching PATTERN; 0 when it is missing.
count() { # pattern file
    local n
    n=$(grep -cE "$1" "$2" 2>/dev/null)
    echo "${n:-0}"
}

gcc -O2 -Wall -Wextra -static -o "$WORK/criucase" "$HERE/criucase.c" || { echo "cannot build criucase"; exit 1; }

# Pids of the case's processes in our namespace, by role, from their log.
wait_ready() { # dir count
    for _ in $(seq 1 100); do
        [ "$(count ' ready ' "$1/log")" -ge "$2" ] && return 0
        sleep 0.1
    done
    return 1
}
ask_all() { # dir pids... -> waits for one answer per pid
    local d=$1; shift
    local before
    before=$(count ' (ok|bad) ' "$d/log")
    kill -USR1 "$@" 2>/dev/null
    for _ in $(seq 1 100); do
        [ "$(count ' (ok|bad) ' "$d/log")" -ge $((before + $#)) ] && return
        sleep 0.1
    done
}
# The processes restored into the PID namespace whose init is CRIU's pid $1.
restored_pids() { # criu-pid
    local ns=$(readlink "/proc/$1/ns/pid_for_children" 2>/dev/null) p
    for p in $(pgrep -x criucase); do
        [ "$(readlink /proc/$p/ns/pid)" = "$ns" ] && echo "$p"
    done
}

# MiB of the restored processes' memory mapped from the dump's images.
dump_backed_mib() { # pids...
    local p kib=0 n
    for p in "$@"; do
        n=$(awk '/^[0-9a-f]+-[0-9a-f]+ /{f = ($0 ~ /pages-[0-9]+\.img/)} f && $1 == "Rss:" {s += $2} END {print s + 0}' "/proc/$p/smaps" 2>/dev/null)
        kib=$((kib + ${n:-0}))
    done
    echo $((kib / 1024))
}

run_case() { # case mode count min-shared-MiB
    local kind=$1 mode=$2 count=$3 min=$4 d=$WORK/$1-$2
    mkdir -p "$d/dump" "$d/pre"
    setsid "$WORK/criucase" "$kind" "$d" </dev/null >/dev/null 2>&1 &
    local leader=$!
    PIDS+=("$leader")
    wait_ready "$d" "$count" || { fail "$kind/$mode: the case started"; return; }
    PIDS+=($(pgrep -P "$leader"))
    ask_all "$d" "$leader" $(pgrep -P "$leader")
    if [ "$mode" = predump ]; then
        "$CRIU" pre-dump -t "$leader" -D "$d/pre" -o predump.log -v4 >/dev/null 2>&1 ||
            { fail "$kind/$mode: pre-dump"; return; }
        if [ "$kind" = holes ]; then
            kill -USR2 "$leader"
            for _ in $(seq 1 100); do [ "$(count ' rewrote ' "$d/log")" -ge 1 ] && break; sleep 0.1; done
        fi
        "$CRIU" dump -t "$leader" -D "$d/dump" --prev-images-dir ../pre --track-mem -o dump.log -v4 >/dev/null 2>&1 ||
            { fail "$kind/$mode: dump"; return; }
    else
        "$CRIU" dump -t "$leader" -D "$d/dump" -o dump.log -v4 >/dev/null 2>&1 ||
            { fail "$kind/$mode: dump"; return; }
    fi
    : > "$d/log"
    unshare --pid --fork --mount-proc "$CRIU" restore -D "$d/dump" --share-pages -o restore.log -v4 \
        </dev/null >/dev/null 2>&1 &
    local unshare=$!
    PIDS+=("$unshare")
    local criu=
    for _ in $(seq 1 100); do criu=$(pgrep -P "$unshare" -x criu | head -1); [ -n "$criu" ] && break; sleep 0.05; done
    local restored=()
    for _ in $(seq 1 100); do
        mapfile -t restored < <(restored_pids "$criu")
        [ "${#restored[@]}" -ge "$count" ] && break
        sleep 0.1
    done
    PIDS+=("${restored[@]}")
    if [ "${#restored[@]}" -lt "$count" ]; then
        fail "$kind/$mode: restore ($(grep -m1 Error "$d/dump/restore.log"))"
        return
    fi
    sleep 0.5
    ask_all "$d" "${restored[@]}"
    local mapped=$(grep -h 'nr_mapped' "$d/dump/restore.log" | awk '{s += $NF} END {print s + 0}')
    local files=0 p
    for p in "${restored[@]}"; do
        files=$((files + $(count 'pages-.*\.img' "/proc/$p/maps")))
    done
    local alive=0
    for p in "${restored[@]}"; do kill -0 "$p" 2>/dev/null && alive=$((alive + 1)); done
    local bad=$(grep -E ' bad ' "$d/log" | tr '\n' ';')
    local shared=$(dump_backed_mib "${restored[@]}")
    if [ -z "$bad" ] && [ "$(count ' ok ' "$d/log")" = "$count" ] && [ "$shared" -ge "$min" ]; then
        pass "$kind/$mode: every process reads its memory as dumped; $shared MiB mapped from the dump (at least $min; $files mappings, $mapped premapped pages)"
    else
        fail "$kind/$mode: $bad$(count ' ok ' "$d/log") ok of $count, $alive still alive, $shared MiB mapped from the dump (at least $min)"
    fi
    kill -9 "${restored[@]}" "$leader" $(pgrep -P "$leader") 2>/dev/null
}

"$CRIU" check --share-pages >/dev/null 2>&1 && pass "$CRIU shares pages" || fail "$CRIU shares pages"
for mode in plain predump; do
    # A child that inherited a mapping is restored by copying: correctness only.
    run_case tree "$mode" 2 0
    run_case rwx "$mode" 1 60
    run_case adjacent "$mode" 1 90
    run_case holes "$mode" 1 55
done
# The check of the binary and four cases in two modes.
[ "$REPORTED" = 9 ] || fail "only $REPORTED of 9 checks reported"
echo
if [ "$FAILURES" -eq 0 ]; then echo "criu share-pages: all checks passed"; else echo "criu share-pages: $FAILURES check(s) failed"; exit 1; fi
