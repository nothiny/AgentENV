#!/bin/bash
# Shared-pages restore (container.shared_pages, a CRIU built by
# images/criu/build.sh): launches of one container snapshot map its dump's
# memory copy-on-write instead of copying it.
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
#   - MADV_DONTNEED then read: zero on a copy, the snapshot's data on a
#     shared mapping (the documented difference);
#   - with shared pages on: a launch cannot be snapshotted, forked or
#     paused, and autoPause is refused.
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
    local expect=zero
    [ "$mode" = on ] && expect=snapshot
    check "$mode: MADV_DONTNEED then read gives $expect" \
        test "$(ask "${KIDS[1]}" "$mode-dontneed" ALRM | cut -d' ' -f2)" = "$expect"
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
call POST "/sandboxes/${KIDS[0]}/snapshots" '{"name":"of-a-shared-launch"}'
check "on: a launch cannot be snapshotted (HTTP $STATUS)" test "$STATUS" = 400
call POST "/sandboxes/${KIDS[0]}/fork" '{"count":1,"mode":"full"}'
check "on: nor fully forked (HTTP $STATUS)" test "$STATUS" = 400
call POST "/sandboxes/${KIDS[0]}/pause"
check "on: nor paused (HTTP $STATUS)" test "${STATUS:0:1}" != 2
call POST /sandboxes "{\"templateID\":\"$SNAPSHOT\",\"timeout\":900,\"autoPause\":true}"
check "on: a launch asking for autoPause is refused (HTTP $STATUS)" test "$STATUS" = 400
check "on: the source's MADV_DONTNEED reads zero" test "$(ask "$S" src-dontneed ALRM | cut -d' ' -f2)" = zero
for id in "${KIDS[@]}"; do call DELETE "/sandboxes/$id"; done
call DELETE "/sandboxes/$S"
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
