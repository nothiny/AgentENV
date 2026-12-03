#!/bin/bash
# Shared-pages restore (container.shared_pages, a CRIU built by
# images/criu/build.sh): launches of one container snapshot map its dump's
# memory copy-on-write instead of copying it, and such sandboxes can be
# paused, forked and snapshotted again, each dump holding only what changed.
#
# A source holds SHARED_MIB (default 1024) MiB of a known pattern
# (pattern.c) and is snapshotted. Then SHARED_COUNT (default 8) sandboxes
# are launched from it at once, first with shared pages on, then, after a
# restart, off. For each, it checks or reports:
#   - every launch verifies the whole pattern (on and off);
#   - a launch's writes stay out of the others and the source;
#   - memory added to this container's cgroup per launch: idle, after a
#     full read, after writing 10%, after writing everything;
#   - launch latency;
#   - MADV_DONTNEED: zero on a copy; refused with EINVAL on a shared
#     mapping (container.shared_pages_discard = "fail"), also when the
#     call starts on a page before it;
#   - with shared pages on, branching from a launch L that wrote 10%:
#       pause L (the dump holds about what L wrote), resume it (shared);
#       write 1% more and pause again (the dump holds about that 1%), and
#       resume it;
#       fork L into 2, fork one child into 2 more (dumps build on their
#       parents), a grandchild's writes stay its own;
#       snapshot the other child, write 1% more and snapshot it again (the
#       second dump holds about that 1%), launch it here, and after a restart
#       (the dump cache is gone) launch it again;
#       pause a child, restart, resume it;
#       autoPause launches are accepted;
#     every sandbox reads the pattern as L left it.
#
# Run as root inside the dev container after building the server, ublk
# daemon and CLI, and the patched CRIU:
#   images/criu/build.sh /var/tmp/i_yinzida/aenv-ct/state/criu-shared
#   docker exec -e SHARED_TOOLS_VERSION=0.1.2-dev.3 \
#     -e 'SHARED_TOOLS_URL=ocidir:///state/tools-oci:{version}' \
#     yzd-aenv-ct-dev bash /src/scripts/tests/container-backend-sharedpages/sharedpages.sh
# SHARED_CRIU (default /state/criu-shared/criu), SHARED_RUNTIME (runc).
#
# It refuses to run beside another server, and runs its own in a private
# mount namespace on a fresh state directory (with copies of the node's
# deps and image cache), runtime directory, /tmp and CLI config, so it
# cannot touch an existing development environment.
set -uo pipefail

PORT=18000
RUNTIME_PATH=${AENV_RUNTIME_PATH:-/run/yzd-aenv-ct}
if [ "${1:-}" != --isolated ]; then
    [ "$EUID" = 0 ] || { echo "run as root inside the dev container" >&2; exit 2; }
    if pgrep -f '(^|/)target/debug/server( |$)' >/dev/null || [ -n "$(ss -H -ltn "sport = :$PORT")" ]; then
        echo "a server is running or port $PORT is taken; stop it first" >&2
        exit 2
    fi
    ISO=$(mktemp -d /state/sharedpages-iso.XXXXXX)
    mkdir -p "$ISO"/{home,run,tmp,cli}
    cp -a --reflink=auto "$AENV_HOME_PATH/deps" "$AENV_HOME_PATH/image-cache" "$ISO/home/" 2>/dev/null
    rc=0
    unshare --mount --propagation private bash "$0" --isolated "$ISO" || rc=$?
    if [ "$rc" = 0 ]; then rm -rf "$ISO"; else echo "state kept in $ISO"; fi
    exit "$rc"
fi
ISO=$2
mount --bind "$ISO/home" "$AENV_HOME_PATH"
mount --bind "$ISO/run" "$RUNTIME_PATH"
mount --bind "$ISO/tmp" /tmp
export TMPDIR=/tmp XDG_CONFIG_HOME=$ISO/cli
mkdir -p "$XDG_CONFIG_HOME/aenv"

HERE=$(cd "$(dirname "$0")" && pwd)
BASE=/src/scripts/tests/container-backend-c0/c0.toml
SERVER=/target/debug/server
AENV=/target/debug/aenv
API=http://127.0.0.1:$PORT
IMAGE=${SHARED_IMAGE:-docker.io/library/ubuntu:22.04}
RUNTIME=${SHARED_RUNTIME:-runc}
CRIU=${SHARED_CRIU:-/state/criu-shared/criu}
MIB=${SHARED_MIB:-1024}
COUNT=${SHARED_COUNT:-8}
LOG=/state/sharedpages-server.log
WORK=$(mktemp -d /state/sharedpages.XXXXXX)
RUNTIME_ROOT=$RUNTIME_PATH/container/runtime
FAILURES=0
SERVER_PID=

pass() { echo "PASS  $*"; }
fail() { echo "FAIL  $*"; FAILURES=$((FAILURES + 1)); }
check() { local label=$1; shift; if "$@"; then pass "$label"; else fail "$label"; fi; }

start_server() { # shared_pages
    sed 's/^enabled_backends = .*/enabled_backends = ["container"]/' "$BASE" > "$WORK/server.toml"
    printf '\n[container]\nruntime = "%s"\nshared_pages = %s\ncriu_path = "%s"\n' \
        "$RUNTIME" "$1" "$CRIU" >> "$WORK/server.toml"
    if [ -n "${SHARED_TOOLS_VERSION:-}" ]; then
        sed -i "/^\[tools\]/a version = \"$SHARED_TOOLS_VERSION\"\nurl = \"$SHARED_TOOLS_URL\"" "$WORK/server.toml"
    fi
    echo "=== server, shared_pages = $1" >> "$LOG"
    AENV_CONFIG_PATH=$WORK/server.toml API_ADDR=127.0.0.1:$PORT "$SERVER" >> "$LOG" 2>&1 &
    SERVER_PID=$!
    local ready=no
    for _ in $(seq 1 240); do
        kill -0 "$SERVER_PID" 2>/dev/null || break
        # Ours, not whatever else answers on the port.
        if curl -sf -o /dev/null --max-time 1 "$API/health" &&
            ss -H -ltnp "sport = :$PORT" | grep -q "pid=$SERVER_PID,"; then
            ready=yes
            break
        fi
        sleep 0.5
    done
    [ "$ready" = yes ] || { echo "server did not start; see $LOG"; exit 1; }
    KEY=$(cat "$AENV_HOME_PATH/secrets/api-key")
    (umask 077; printf 'url = "%s"\napi_key = "%s"\n' "$API" "$KEY" > "$XDG_CONFIG_HOME/aenv/credentials")
}
stop_server() {
    [ -n "$SERVER_PID" ] && kill -TERM "$SERVER_PID" 2>/dev/null && wait "$SERVER_PID" 2>/dev/null
    SERVER_PID=
}
cleanup() { stop_server; rm -rf "$WORK"; }
trap cleanup EXIT

call() {
    local out
    out=$(curl -s -w '\n%{http_code}' -X "$1" "$API$2" -H "X-API-Key: $KEY" \
        -H 'Content-Type: application/json' ${3:+-d "$3"})
    STATUS=${out##*$'\n'}
    BODY_OUT=${out%$'\n'*}
}
in_box() { "$AENV" exec "$1" -- sh -c "$2" 2>&1; }
# Sends SIGNAL to the pattern process in BOX under LABEL and waits for its
# answer; prints the answer's words after the label.
ask() { # box label signal
    in_box "$1" "echo $2 > /root/pat/label; kill -$3 \$(awk '/^src ready/{print \$3; exit}' /root/pat/log)" >/dev/null
    for _ in $(seq 1 300); do
        local line
        line=$(in_box "$1" "grep '^$2 ' /root/pat/log | tail -1")
        if [ -n "$line" ]; then echo "${line#"$2 "}"; return; fi
        sleep 0.2
    done
    echo "no answer"
}
ask_all() { # label signal -> count of answers matching $3
    local id n=0 pids=() out=$WORK/ask
    rm -rf "$out"; mkdir -p "$out"
    for id in "${KIDS[@]}"; do ask "$id" "$1" "$2" > "$out/$id" & pids+=($!); done
    wait "${pids[@]}"
    for id in "${KIDS[@]}"; do grep -q "$3" "$out/$id" && n=$((n + 1)); done
    echo "$n"
}
# Memory charged to this container's cgroup, in MiB: total anon file.
memory() {
    sync
    sleep 2
    local current anon file
    current=$(cat /sys/fs/cgroup/memory.current)
    anon=$(awk '$1 == "anon" {print $2}' /sys/fs/cgroup/memory.stat)
    file=$(awk '$1 == "file" {print $2}' /sys/fs/cgroup/memory.stat)
    echo "$((current >> 20)) $((anon >> 20)) $((file >> 20))"
}
per_launch() { # before after -> MiB per launch for total, anon
    local b=($1) a=($2)
    echo "total $(( (a[0] - b[0]) / COUNT )) MiB, anon $(( (a[1] - b[1]) / COUNT )) MiB, file $(( (a[2] - b[2]) / COUNT )) MiB"
}
ready_field() { # id field
    sed 's/\x1b\[[0-9;]*m//g' "$LOG" | grep 'container ready' | grep "aenv-$1" | tail -1 |
        grep -o " $2=[^ ]*" | cut -d= -f2 | tr -d '"'
}

launch_batch() { # mode -> KIDS, report lines
    local mode=$1 i pids=() start
    rm -f "$WORK"/launch-*
    start=$(date +%s%N)
    for i in $(seq 1 "$COUNT"); do
        curl -s -o "$WORK/launch-$i.json" -w '%{http_code} %{time_total}' -X POST "$API/sandboxes" \
            -H "X-API-Key: $KEY" -H 'Content-Type: application/json' \
            -d "{\"templateID\":\"$SNAPSHOT\",\"timeout\":900,\"secure\":true}" > "$WORK/launch-$i.status" &
        pids+=($!)
    done
    wait "${pids[@]}"
    local wall=$((($(date +%s%N) - start) / 1000000))
    mapfile -t KIDS < <(jq -r '.sandboxID // empty' "$WORK"/launch-*.json)
    local ok=0 f
    for f in "$WORK"/launch-*.status; do [ "$(cut -d' ' -f1 "$f")" = 201 ] && ok=$((ok + 1)); done
    check "$mode: $COUNT launches succeed ($ok)" test "$ok" = "$COUNT" -a "${#KIDS[@]}" = "$COUNT"
    local times=$(cut -d' ' -f2 "$WORK"/launch-*.status | sort -n | tr '\n' ' ')
    echo "      $mode: launch HTTP seconds: $times(batch wall ${wall} ms)"
    echo "      $mode: restore_ms per launch: $(for id in "${KIDS[@]}"; do ready_field "$id" restore_ms; done | sort -n | tr '\n' ' ')"
}

run_mode() { # on|off
    local mode=$1 shared idle read10 full m0 m1 m2 m3 m4 n
    [ "$mode" = on ] && shared=true || shared=false
    m0=$(memory)
    launch_batch "$mode"
    local marked=0
    for id in "${KIDS[@]}"; do [ "$(ready_field "$id" shared_pages)" = "$shared" ] && marked=$((marked + 1)); done
    check "$mode: every launch reports shared_pages=$shared ($marked)" test "$marked" = "$COUNT"
    m1=$(memory)
    n=$(ask_all "$mode-read" USR1 "verify ok")
    check "$mode: every launch verifies the whole pattern ($n)" test "$n" = "$COUNT"
    m2=$(memory)
    # Isolation: the first launch writes; the second and the source do not see it.
    check "$mode: a launch writes 10% of the pattern" test "$(ask "${KIDS[0]}" "$mode-iso-write" USR2 | cut -d' ' -f1)" = wrote
    check "$mode: it now differs" test "$(ask "${KIDS[0]}" "$mode-iso-check" USR1 | cut -d' ' -f1-2)" = "verify bad"
    check "$mode: another launch is unaffected" test "$(ask "${KIDS[1]}" "$mode-iso-other" USR1 | cut -d' ' -f1-2)" = "verify ok"
    # The source only runs alongside the first batch.
    if [ "$mode" = on ]; then
        check "$mode: the source is unaffected" test "$(ask "$S" "$mode-iso-source" USR1 | cut -d' ' -f1-2)" = "verify ok"
    fi
    n=$(ask_all "$mode-write10" USR2 wrote)
    m3=$(memory)
    n=$(ask_all "$mode-write100" HUP wrote)
    m4=$(memory)
    echo "      $mode: per launch, idle:        $(per_launch "$m0" "$m1")"
    echo "      $mode: per launch, full read:   $(per_launch "$m0" "$m2")"
    echo "      $mode: per launch, 10% written: $(per_launch "$m0" "$m3")"
    echo "      $mode: per launch, all written: $(per_launch "$m0" "$m4")"
    local expect="zero 0"
    [ "$mode" = on ] && expect="refused 22"
    n=$(ask "${KIDS[1]}" "$mode-dontneed" ALRM | cut -d' ' -f2-3)
    check "$mode: MADV_DONTNEED gives $expect ($n)" test "$n" = "$expect"
    [ "$n" = "$expect" ] || in_box "${KIDS[1]}" "cat /proc/\$(awk '/^src ready/{print \$3; exit}' /root/pat/log)/maps" > "$WORK/../dontneed-maps-$mode.txt"
    n=$(ask "${KIDS[1]}" "$mode-straddle" URG | cut -d' ' -f2-3)
    check "$mode: MADV_DONTNEED starting before the pattern gives $expect ($n)" test "$n" = "$expect"
}

ARTIFACTS=$AENV_HOME_PATH/persisted-sandboxes/artifacts
# Pages 10% writes change (pattern.c writes every 10th page).
WRITTEN=$(( ((MIB << 8) + 9) / 10 ))
# What a sandbox that has L's 10% writes answers to a verify.
as_l() { test "$(ask "$1" "$2" USR1 | cut -d' ' -f1-3)" = "verify bad $WRITTEN"; }
# MiB of a sandbox's paused dump itself, without the parent it links.
pause_dump_mib() {
    find "$ARTIFACTS/$1" -path '*/criu/pages-*.img' -printf '%s\n' 2>/dev/null |
        awk '{s += $1} END {print int(s / 1048576)}'
}
launch() { # template -> ID
    call POST /sandboxes "{\"templateID\":\"$1\",\"timeout\":900,\"secure\":true}"
    ID=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
    [ "$STATUS" = 201 ] && [ -n "$ID" ]
}
fork() { # id count -> FORKED
    call POST "/sandboxes/$1/fork" "{\"count\":$2,\"mode\":\"full\"}"
    mapfile -t FORKED < <(jq -r 'arrays | .[] | .sandbox.sandboxID // empty' <<<"$BODY_OUT")
    [ "${#FORKED[@]}" = "$2" ]
}
resume() { call POST "/sandboxes/$1/resume" '{"timeout":900}'; [ "${STATUS:0:1}" = 2 ]; }
state_of() { call GET "/sandboxes/$1"; jq -r '.state // empty' <<<"$BODY_OUT"; }

# Pause, fork and snapshot of sandboxes whose memory maps a dump, from one
# launch L down two levels. Needs the server with shared pages on.
branching() {
    local L C1 C2 G1 G2 S2 R1 n
    launch "$SNAPSHOT"
    L=$ID
    check "branch: launch L (HTTP $STATUS)" test -n "$L"
    check "branch: L writes 10%" test "$(ask "$L" b-write USR2 | cut -d' ' -f1)" = wrote
    check "branch: L reads its writes" as_l "$L" b-l

    call POST "/sandboxes/$L/pause"
    check "branch: pause L (HTTP $STATUS)" test "${STATUS:0:1}" = 2
    n=$(pause_dump_mib "$L")
    check "branch: L's pause dump holds about what L wrote ($n MiB of $MIB)" test "$n" -lt $((MIB / 2))
    resume "$L"
    check "branch: resume L (HTTP $STATUS)" test "${STATUS:0:1}" = 2
    check "branch: L reads as before the pause" as_l "$L" b-l-resumed
    check "branch: L maps its dump again" test "$(ready_field "$L" shared_pages)" = true
    check "branch: L writes 1% more" test "$(ask "$L" b-write1 WINCH | cut -d' ' -f1)" = wrote
    call POST "/sandboxes/$L/pause"
    check "branch: pause L again (HTTP $STATUS)" test "${STATUS:0:1}" = 2
    n=$(pause_dump_mib "$L")
    check "branch: the second pause dump holds about that 1% ($n MiB)" test "$n" -lt 64
    resume "$L"
    check "branch: resume L again (HTTP $STATUS)" test "${STATUS:0:1}" = 2
    check "branch: L still reads as it wrote" as_l "$L" b-l-resumed2

    fork "$L" 2
    check "branch: fork L into 2 (HTTP $STATUS)" test "${#FORKED[@]}" = 2
    C1=${FORKED[0]} C2=${FORKED[1]}
    fork "$C1" 2
    check "branch: fork a child into 2 more (HTTP $STATUS)" test "${#FORKED[@]}" = 2
    G1=${FORKED[0]} G2=${FORKED[1]}
    n=$(sed 's/\x1b\[[0-9;]*m//g' "$LOG" | grep 'container captured for a full fork' | grep -c 'shared_parent=true')
    check "branch: both fork dumps build on their parents ($n)" test "$n" -ge 2
    n=0
    for id in "$C1" "$C2" "$G1" "$G2"; do
        as_l "$id" "b-$id" && [ "$(ready_field "$id" shared_pages)" = true ] && n=$((n + 1))
    done
    check "branch: children and grandchildren read L's memory, mapped ($n of 4)" test "$n" = 4
    check "branch: a grandchild writes everything" test "$(ask "$G1" b-g1-write HUP | cut -d' ' -f1)" = wrote
    check "branch: its sibling and parent are unaffected" eval 'as_l "$G2" b-g2-after && as_l "$C1" b-c1-after'
    # L's 10% writes interleave with the snapshot's pages in runs too short
    # to map, so its descendants may hold this page privately (zeroed) or
    # mapped (refused); never may it read the dump back.
    n=$(ask "$G2" b-g2-dontneed ALRM | cut -d' ' -f2-3)
    check "branch: a grandchild's MADV_DONTNEED is refused or zeroes ($n)" \
        test "$n" = "refused 22" -o "$n" = "zero 0"

    call POST "/sandboxes/$C2/snapshots" '{"name":"of-a-shared-child-0"}'
    local S1=$(jq -r '.snapshotID // empty' <<<"$BODY_OUT")
    check "branch: snapshot a child (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$S1"
    check "branch: the child writes 1% more" test "$(ask "$C2" b-c2-write1 WINCH | cut -d' ' -f1)" = wrote
    touch "$WORK/before-second-snapshot"
    call POST "/sandboxes/$C2/snapshots" '{"name":"of-a-shared-child"}'
    S2=$(jq -r '.snapshotID // empty' <<<"$BODY_OUT")
    check "branch: snapshot it again (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$S2"
    n=$(find "$AENV_HOME_PATH/container/dump-cache" -mindepth 2 -maxdepth 2 -name 'pages-*.img' \
        -newer "$WORK/before-second-snapshot" -printf '%s\n' | awk '{s += $1} END {print int(s / 1048576)}')
    check "branch: the second snapshot's dump holds about that 1% ($n MiB)" test "$n" -lt 64
    echo "      branch: snapshot frozen_ms: $(sed 's/\x1b\[[0-9;]*m//g' "$LOG" | grep 'captured for a snapshot' | grep -o 'frozen_ms=[0-9]*' | tail -2 | tr '\n' ' ')"
    echo "      branch: pause capture_ms: $(sed 's/\x1b\[[0-9;]*m//g' "$LOG" | grep 'container paused' | grep -o 'capture_ms=[0-9]*' | tail -3 | tr '\n' ' ')"
    call DELETE "/snapshots/$S1"
    launch "$S2"
    R1=$ID
    check "branch: a launch of it reads L's memory" eval 'test -n "$R1" && as_l "$R1" b-r1'
    call DELETE "/sandboxes/$R1"
    call POST "/sandboxes/$C1/pause"
    check "branch: pause a child before a restart (HTTP $STATUS)" test "${STATUS:0:1}" = 2
    for id in "$L" "$C2" "$G1" "$G2"; do call DELETE "/sandboxes/$id"; done

    stop_server
    start_server true
    launch "$S2"
    R1=$ID
    check "branch: after a restart, a launch unpacks the chain and reads L's memory" \
        eval 'test -n "$R1" && as_l "$R1" b-r1-restart'
    call DELETE "/sandboxes/$R1"
    resume "$C1"
    check "branch: after a restart, the paused child resumes (HTTP $STATUS)" test "${STATUS:0:1}" = 2
    check "branch: and reads L's memory" as_l "$C1" b-c1-restart
    call DELETE "/sandboxes/$C1"
    call POST /sandboxes "{\"templateID\":\"$SNAPSHOT\",\"timeout\":900,\"autoPause\":true}"
    check "branch: a launch asking for autoPause is accepted (HTTP $STATUS)" test "$STATUS" = 201
    call DELETE "/sandboxes/$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")"
    call DELETE "/snapshots/$S2"
    check "branch: delete the child's snapshot (HTTP $STATUS)" test "$STATUS" = 204
}

: > "$LOG"
gcc -O2 -Wall -Wextra -Werror -static -o "$WORK/pattern" "$HERE/pattern.c" || { echo "cannot build pattern"; exit 1; }
check "the patched CRIU shares pages" "$CRIU" check --share-pages

start_server true
call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"backend\":\"container\",\"timeout\":900,\"secure\":true,\"cpuCount\":2,\"memoryMB\":$((MIB + 512))}"
S=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
check "create the source (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$S"
"$AENV" upload --user root "$S" "$WORK/pattern" /root/pattern >/dev/null 2>&1
in_box "$S" "mkdir -p /root/pat && echo src > /root/pat/label && chmod 755 /root/pattern && nohup /root/pattern /root/pat $MIB </dev/null >/dev/null 2>&1 &" >/dev/null
for _ in $(seq 1 120); do in_box "$S" 'grep -q "^src ready" /root/pat/log' >/dev/null && break; sleep 0.5; done
check "the source holds the pattern" test "$(ask "$S" src-verify USR1 | cut -d' ' -f1-2)" = "verify ok"
call POST "/sandboxes/$S/snapshots" "{\"name\":\"sharedpages-$$\"}"
SNAPSHOT=$(jq -r '.snapshotID // empty' <<<"$BODY_OUT")
check "snapshot the source (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$SNAPSHOT"

run_mode on
check "on: the source's MADV_DONTNEED reads zero" test "$(ask "$S" src-dontneed ALRM | cut -d' ' -f2)" = zero
for id in "${KIDS[@]}"; do call DELETE "/sandboxes/$id"; done
call DELETE "/sandboxes/$S"
branching
stop_server

start_server false
run_mode off
for id in "${KIDS[@]}"; do call DELETE "/sandboxes/$id"; done
call DELETE "/snapshots/$SNAPSHOT"
check "delete the snapshot (HTTP $STATUS)" test "$STATUS" = 204 -o "$STATUS" = 200
check "no runtime containers left" test "$("$RUNTIME" --root "$RUNTIME_ROOT" list -q 2>/dev/null | grep -c '^aenv-')" = 0
check "no sandbox mounts left" test "$(grep -c /container/sandboxes/ /proc/self/mountinfo)" = 0
stop_server

echo
if [ "$FAILURES" -eq 0 ]; then echo "shared pages: all checks passed"; else echo "shared pages: $FAILURES check(s) failed"; exit 1; fi
