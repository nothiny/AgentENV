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
#   chain  a PID namespace dumped, restored shared, changed and dumped
#          again three generations deep, as the server pauses, forks and
#          snapshots a shared sandbox: each dump with --share-images-root
#          holds only the pages written since its parent (a process forked
#          after a restore has no parent pages: all of its own), every
#          restore maps the chain into processes without children, and
#          the MADV_DONTNEED guard fails on shared memory, leaves private
#          memory alone and does not pile up across generations. With the
#          restore stamp, copied memory of restored tasks is dumped
#          incrementally too, a second dump of running tasks builds on the
#          first, and a process that takes a restored task's pid is not
#          trusted.
#   gaps   the guard covers pages copied over the root mapping. With root
#          mapping disabled the same pages are private anonymous gaps.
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


# Pages dumped and pages left in the parent by converted VMAs of host pid
# $2, from dump log $1.
share_pages_of() { # log pid -> "dumped parent"
    awk -v pid="$2" '
        /Dumping pages \(type: [0-9]+ pid: [0-9]+\)/ { match($0, /pid: [0-9]+/); cur = substr($0, RSTART + 5, RLENGTH - 5) }
        cur == pid && /share-pages: .* pages dumped, [0-9]+ in the parent/ {
            for (i = 1; i <= NF; i++) { if ($i == "pages" && $(i+1) == "dumped,") d += $(i-1); if ($i == "in" && $(i+1) == "the") h += $(i-1) }
        }
        END { print d + 0, h + 0 }' "$1"
}
# The process in pid namespace of $1 whose namespace pid is $2.
ns_pid() { # init-host-pid nspid
    local ns p
    ns=$(readlink "/proc/$1/ns/pid") || return
    for p in $(pgrep -x criucase); do
        [ "$(readlink /proc/$p/ns/pid)" = "$ns" ] || continue
        [ "$(awk '/^NSpid:/{print $NF}' /proc/$p/status)" = "$2" ] && echo "$p"
    done
}
# Pages dumped for host pid $2 in dump log $1, plain and converted VMAs.
dumped_pages_of() { # log pid
    awk -v pid="$2" '
        /Dumping pages \(type: [0-9]+ pid: [0-9]+\)/ { match($0, /pid: [0-9]+/); cur = substr($0, RSTART + 5, RLENGTH - 5) }
        cur == pid && /Pagemap generated: [0-9]+ pages/ { for (i = 1; i <= NF; i++) if ($i == "generated:") n += $(i+1) }
        cur == pid && /share-pages: .* pages dumped,/ { for (i = 1; i <= NF; i++) if ($i == "pages" && $(i+1) == "dumped,") n += $(i-1) }
        END { print n + 0 }' "$1"
}
# Whether dump log $1 says host pid $2 trusts (or not) its soft-dirty bits.
trusts() { grep -q "share-pages: pid $2 trusts" "$1"; }
# Restores generation $1 of case dir $2 (default chain), shared and
# stamped. A dump without a share-id gets one first, as the server gives
# every dump it keeps.
chain_restore() { # gen [dir [restore options...]] -> sets INIT
    local g=$1 d=${2:-$WORK/chain}
    rm -f "$d/g$g.pid"
    [ -s "$d/g$g/share-id" ] || echo "test-g$g-$$" > "$d/g$g/share-id"
    "$CRIU" restore -D "$d/g$g" -d --share-pages --share-pages-guard --share-stamp "$d/stamp" \
        --pidfile "$d/g$g.pid" -o restore.log -v4 "${@:3}" </dev/null >/dev/null 2>&1 || return 1
    INIT=$(cat "$d/g$g.pid")
    PIDS+=("$INIT")
}
chain_dump() { # gen parent-gen|- [running] [dir]
    local g=$1 parent=$2 d=${4:-$WORK/chain}
    local args=(-t "$INIT" -D "$d/g$g" --share-images-root "$WORK" --share-stamp "$d/stamp" -o dump.log -v4)
    [ "$parent" != - ] && args+=(--prev-images-dir "../g$parent" --track-mem)
    [ "${3:-}" = running ] && args+=(--leave-running)
    mkdir -p "$d/g$g"
    "$CRIU" dump "${args[@]}" </dev/null >/dev/null 2>&1
}
wait_line() { # dir pattern
    for _ in $(seq 1 100); do [ "$(count "$2" "$1/log")" -ge 1 ] && return 0; sleep 0.1; done
    return 1
}
run_chain() {
    local d=$WORK/chain kid kid2 n
    mkdir -p "$d"
    unshare --pid --fork setsid "$WORK/criucase" chain "$d" </dev/null >/dev/null 2>&1 &
    PIDS+=("$!")
    wait_ready "$d" 1 || { fail "chain: the case started"; return; }
    INIT=$(pgrep -P "$!" -x criucase)
    PIDS+=("$INIT")
    chain_dump 0 - || { fail "chain: dump 0 ($(grep -m1 Error "$d/g0/dump.log"))"; return; }
    chain_restore 0 || { fail "chain: restore 0 ($(grep -m1 Error "$d/g0/restore.log"))"; return; }

    # Generation 1: rewrite, and fork a kid the parent dump never had.
    : > "$d/log"
    kill -USR2 "$INIT"
    wait_line "$d" ' rewrote 1'
    kill -WINCH "$INIT"
    wait_ready "$d" 1 || { fail "chain: the kid started"; return; }
    kid=$(ns_pid "$INIT" 2)
    ask_all "$d" "$INIT" "$kid"
    chain_dump 1 0 || { fail "chain: dump 1 ($(grep -m1 Error "$d/g1/dump.log"))"; return; }
    local init_pages kid_pages
    init_pages=$(share_pages_of "$d/g1/dump.log" "$INIT")
    kid_pages=$(share_pages_of "$d/g1/dump.log" "$kid")
    # 16384 pages; generation 1 rewrote 328 of them.
    set -- $init_pages
    if [ "$1" -le 400 ] && [ "$2" -ge 15900 ]; then
        pass "chain: dump 1 holds the init's written pages only ($1 dumped, $2 left in the parent)"
    else
        fail "chain: dump 1 of the init: $1 dumped, $2 left in the parent (want <= 400 and >= 15900)"
    fi
    set -- $kid_pages
    if [ "$1" -ge 16384 ] && [ "$2" = 0 ]; then
        pass "chain: the kid forked after the restore is dumped whole ($1 pages, $2 in the parent)"
    else
        fail "chain: the kid forked after the restore: $1 dumped, $2 in the parent (want all dumped)"
    fi
    if trusts "$d/g1/dump.log" "$INIT" && ! trusts "$d/g1/dump.log" "$kid"; then
        pass "chain: dump 1 trusts the restored init's soft-dirty bits, not the new kid's"
    else
        fail "chain: dump 1 trust: $(grep 'soft-dirty against' "$d/g1/dump.log" | tr '\n' ';')"
    fi

    # Generation 2, from the chain g1 -> g0. The init now has a child, so
    # its memory is restored by copying (see images/criu/README.md); the
    # kid's is mapped. Dumps 2 and 3 leave the tasks running, as a fork or
    # a snapshot does.
    chain_restore 1 || { fail "chain: restore 1 ($(grep -m1 Error "$d/g1/restore.log"))"; return; }
    kid=$(ns_pid "$INIT" 2)
    PIDS+=("$kid")
    : > "$d/log"
    ask_all "$d" "$INIT" "$kid"
    local ok1 shared1
    ok1=$(count ' ok ' "$d/log")
    shared1=$(dump_backed_mib "$kid")
    kill -USR2 "$INIT"
    wait_line "$d" ' rewrote 2'
    chain_dump 2 1 running || { fail "chain: dump 2 ($(grep -m1 Error "$d/g2/dump.log"))"; return; }
    kid_pages=$(share_pages_of "$d/g2/dump.log" "$kid")
    n=$(dumped_pages_of "$d/g2/dump.log" "$INIT")
    if [ "$n" -le 1000 ]; then
        pass "chain: dump 2 of the init, whose memory was copied, holds what it wrote ($n pages of 16384)"
    else
        fail "chain: dump 2 of the init holds $n pages (want <= 1000: 328 rewritten)"
    fi
    set -- $kid_pages
    if [ "$1" -le 50 ] && [ "$2" -ge 16300 ]; then
        pass "chain: dump 2 holds only what the kid changed since g1 ($1 dumped, $2 left in the parent)"
    else
        fail "chain: dump 2 of the kid: $1 dumped, $2 left in the parent (want <= 50 and >= 16300)"
    fi
    kill -USR2 "$INIT"
    wait_line "$d" ' rewrote 3'
    chain_dump 3 2 running || { fail "chain: dump 3 ($(grep -m1 Error "$d/g3/dump.log"))"; return; }
    n=$(dumped_pages_of "$d/g3/dump.log" "$INIT")
    if [ "$n" -le 1000 ] && trusts "$d/g3/dump.log" "$INIT"; then
        pass "chain: a second dump of running tasks holds only what changed since the first ($n pages)"
    else
        fail "chain: dump 3 of the init holds $n pages (want <= 1000, trusted)"
    fi

    # The kid exits and a new one takes its pid: it is not trusted.
    kill -9 "$kid"
    for _ in $(seq 1 50); do kill -0 "$kid" 2>/dev/null || break; sleep 0.1; done
    nsenter -t "$INIT" -p -- sh -c 'echo 1 > /proc/sys/kernel/ns_last_pid'
    : > "$d/log"
    kill -WINCH "$INIT"
    wait_ready "$d" 1 || { fail "chain: the second kid started"; return; }
    kid2=$(ns_pid "$INIT" 2)
    PIDS+=("$kid2")
    chain_dump 4 3 || { fail "chain: dump 4 ($(grep -m1 Error "$d/g4/dump.log"))"; return; }
    n=$(dumped_pages_of "$d/g4/dump.log" "$kid2")
    if [ -n "$kid2" ] && ! trusts "$d/g4/dump.log" "$kid2" && [ "$n" -ge 16384 ] && trusts "$d/g4/dump.log" "$INIT"; then
        pass "chain: a new process on a restored task's pid is not trusted and is dumped whole ($n pages)"
    else
        fail "chain: pid reuse: kid2=$kid2 $n pages; $(grep 'soft-dirty against' "$d/g4/dump.log" | tr '\n' ';')"
    fi

    chain_restore 4 || { fail "chain: restore 4 ($(grep -m1 Error "$d/g4/restore.log"))"; return; }
    kid2=$(ns_pid "$INIT" 2)
    PIDS+=("$kid2")
    : > "$d/log"
    ask_all "$d" "$INIT" "$kid2"
    local ok4 shared4
    ok4=$(count ' ok ' "$d/log")
    shared4=$(dump_backed_mib "$kid2")
    if [ "$ok1" = 2 ] && [ "$ok4" = 2 ] && [ "$shared1" -ge 60 ] && [ "$shared4" -ge 60 ]; then
        pass "chain: restores of g1 and g4 read every page as written; the kid maps $shared1 and $shared4 MiB"
    else
        fail "chain: restores of g1/g4: $ok1/$ok4 ok of 2, the kid maps $shared1/$shared4 MiB (at least 60)"
    fi

    # The guard: shared memory refuses MADV_DONTNEED, private memory zeroes.
    : > "$d/log"
    kill -ALRM "$kid2"
    wait_line "$d" 'anon-'
    local filters
    filters=$(awk '/^Seccomp_filters:/{print $2}' "/proc/$kid2/status")
    if grep -q '^kid guard-intact 22$' "$d/log" && grep -q '^kid anon-zero 0$' "$d/log" && [ "$filters" = 1 ]; then
        pass "chain: MADV_DONTNEED fails with EINVAL on shared memory and zeroes private memory ($filters seccomp filters)"
    else
        fail "chain: guard: $(tr '\n' ';' < "$d/log") $filters seccomp filters"
    fi
    kill -9 "$INIT" 2>/dev/null
}
# Restore the same interleaved 96-page parent and 32-page child runs both
# ways. Discarding a copied-over page would expose the root's old data.
run_gaps() {
    local d=$WORK/gaps
    mkdir -p "$d"
    unshare --pid --fork setsid "$WORK/criucase" gaps "$d" </dev/null >/dev/null 2>&1 &
    PIDS+=("$!")
    wait_ready "$d" 1 || { fail "gaps: the case started"; return; }
    INIT=$(pgrep -P "$!" -x criucase)
    PIDS+=("$INIT")
    chain_dump 0 - "" "$d" || { fail "gaps: dump 0"; return; }
    chain_restore 0 "$d" || { fail "gaps: restore 0 ($(grep -m1 Error "$d/g0/restore.log"))"; return; }
    : > "$d/log"
    kill -USR2 "$INIT"
    wait_line "$d" ' rewrote '
    chain_dump 1 0 "" "$d" || { fail "gaps: dump 1 ($(grep -m1 Error "$d/g1/dump.log"))"; return; }
    check_gaps "$d" root "gap-data 22"
    check_gaps "$d" split "gap-zero 0" --no-share-root-map
}
check_gaps() {
    local d=$1 mode=$2 expected=$3
    chain_restore 1 "$d" "${@:4}" || { fail "gaps/$mode: restore 1 ($(grep -m1 Error "$d/g1/restore.log"))"; return; }
    : > "$d/log"
    ask_all "$d" "$INIT"
    local ok shared
    ok=$(count ' ok ' "$d/log")
    shared=$(dump_backed_mib "$INIT")
    if [ "$ok" = 1 ] && [ "$shared" -ge 40 ]; then
        pass "gaps/$mode: the restore reads every page as written and maps the long runs ($shared MiB)"
    else
        fail "gaps/$mode: $ok ok of 1, $shared MiB mapped (at least 40)"
    fi
    : > "$d/log"
    kill -ALRM "$INIT"
    wait_line "$d" 'run-'
    if grep -Fxq "gaps $expected" "$d/log" && grep -q '^gaps run-intact 22$' "$d/log" &&
        grep -q '^gaps straddle-intact 22$' "$d/log"; then
        pass "gaps/$mode: MADV_DONTNEED reports $expected and protects every overlapping run"
    else
        fail "gaps/$mode: $(tr '\n' ';' < "$d/log")"
    fi
    kill -9 "$INIT" 2>/dev/null
}

"$CRIU" check --share-pages >/dev/null 2>&1 && pass "$CRIU shares pages" || fail "$CRIU shares pages"
for mode in plain predump; do
    # A child that inherited a mapping is restored by copying: correctness only.
    run_case tree "$mode" 2 0
    run_case rwx "$mode" 1 60
    run_case adjacent "$mode" 1 90
    run_case holes "$mode" 1 55
done
run_chain
run_gaps
# The check of the binary, four cases in two modes, nine chain checks and
# two gaps checks in each mapping mode.
[ "$REPORTED" = 22 ] || fail "only $REPORTED of 22 checks reported"
echo
if [ "$FAILURES" -eq 0 ]; then echo "criu share-pages: all checks passed"; else echo "criu share-pages: $FAILURES check(s) failed"; exit 1; fi
