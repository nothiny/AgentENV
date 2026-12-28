#!/bin/bash
# Memory snapshots of container sandboxes: the processes, rootfs and volumes
# are captured in one frozen window and stored as a snapshot; sandboxes
# launched from it restore the processes as new containers.
#
#   1. A secure source with a volume is snapshotted and keeps running; no
#      capture is left behind.
#   2. A secure launch from the snapshot runs the source's process (same PID,
#      counting on), has the rootfs and volume as captured (not the source's
#      later writes), and its envd takes only its own token.
#   3. A non-secure launch from the same snapshot works without a token.
#   4. The snapshot outlives its source.
#   5. A launch that mounts other volumes is refused.
#   6. Concurrent launches take turns at the node's restore bound (4 here)
#      and all restore from the dump the capture kept unpacked.
#   7. A restart clears the dump cache; the next launch unpacks the stored
#      dump.
#
# Needs a debug build, criu, and a tools image with the access-token-hash-file
# envd patch. Run as root inside the dev container after building the server,
# ublk daemon and CLI, e.g. with a patched tools image imported as an OCI
# layout:
#   docker exec -e SNAP_TOOLS_VERSION=0.1.2-dev.3 \
#     -e 'SNAP_TOOLS_URL=ocidir:///state/tools-oci:{version}' \
#     aenv-ct-dev bash /src/scripts/tests/container-backend-snapshot/snapshot.sh
# SNAP_RUNTIME=crun runs it under crun (default runc). SNAP_PRE_DUMP_MIN_MB
# (e.g. 0: always pre-dump) and SNAP_DUMP_COMPRESSION (none or zstd) set
# the node's container.pre_dump_min_mb and container.dump_compression.
set -uo pipefail

BASE=/src/scripts/tests/container-backend-c0/c0.toml
SERVER=/target/debug/server
AENV=/target/debug/aenv
PORT=18000
API=http://127.0.0.1:$PORT
ENVD_PORT=49983
IMAGE=${SNAP_IMAGE:-docker.io/library/ubuntu:22.04}
RUNTIME=${SNAP_RUNTIME:-runc}
LOG=/state/snapshot-server.log
RUNTIME_ROOT="${AENV_RUNTIME_PATH:-/run/aenv-ct}/container/runtime"
CAPTURES=$AENV_HOME_PATH/container/fork-captures
DUMPS=$AENV_HOME_PATH/container/dump-cache
RESTORE_CONCURRENCY=4
CONCURRENT=12
VOLUME=snap-vol-$$
FAILURES=0
SERVER_PID=

pass() { echo "PASS  $*"; }
fail() { echo "FAIL  $*"; FAILURES=$((FAILURES + 1)); }
check() { local label=$1; shift; if "$@"; then pass "$label"; else fail "$label"; fi; }

start_server() {
    sed 's/^enabled_backends = .*/enabled_backends = ["container"]/' "$BASE" > /tmp/snapshot.toml
    printf '\n[container]\nruntime = "%s"\nrestore_concurrency = %d\n' "$RUNTIME" "$RESTORE_CONCURRENCY" >> /tmp/snapshot.toml
    [ -n "${SNAP_PRE_DUMP_MIN_MB:-}" ] && printf 'pre_dump_min_mb = %d\n' "$SNAP_PRE_DUMP_MIN_MB" >> /tmp/snapshot.toml
    [ -n "${SNAP_DUMP_COMPRESSION:-}" ] && printf 'dump_compression = "%s"\n' "$SNAP_DUMP_COMPRESSION" >> /tmp/snapshot.toml
    if [ -n "${SNAP_TOOLS_VERSION:-}" ]; then
        sed -i "/^\[tools\]/a version = \"$SNAP_TOOLS_VERSION\"\nurl = \"$SNAP_TOOLS_URL\"" /tmp/snapshot.toml
    fi
    mkdir -p "${AENV_RUNTIME_PATH:-/run/aenv-ct}"
    AENV_CONFIG_PATH=/tmp/snapshot.toml API_ADDR=127.0.0.1:$PORT "$SERVER" >> "$LOG" 2>&1 &
    SERVER_PID=$!
    for _ in $(seq 1 240); do
        curl -sf -o /dev/null "$API/health" && break
        kill -0 "$SERVER_PID" 2>/dev/null || { echo "server exited; see $LOG"; exit 1; }
        sleep 0.5
    done
    KEY=$(cat "$AENV_HOME_PATH/secrets/api-key")
    mkdir -p /root/.config/aenv
    printf 'url = "%s"\napi_key = "%s"\n' "$API" "$KEY" > /root/.config/aenv/credentials
}
stop_server() {
    [ -n "$SERVER_PID" ] && kill -TERM "$SERVER_PID" 2>/dev/null && wait "$SERVER_PID" 2>/dev/null
    SERVER_PID=
}
trap stop_server EXIT

call() {
    local out
    out=$(curl -s -w '\n%{http_code}' -X "$1" "$API$2" -H "X-API-Key: $KEY" \
        -H 'Content-Type: application/json' ${3:+-d "$3"})
    STATUS=${out##*$'\n'}
    BODY_OUT=${out%$'\n'*}
}
launch() { # extra-json -> ID, TOKEN, LAUNCH_MS
    local start=$(date +%s%N)
    call POST /sandboxes "{\"templateID\":\"$SNAPSHOT\",\"timeout\":600$1}"
    LAUNCH_MS=$((($(date +%s%N) - start) / 1000000))
    ID=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
    TOKEN=$(jq -r '.envdAccessToken // empty' <<<"$BODY_OUT")
}
state_of() { call GET "/sandboxes/$1"; jq -r '.state // empty' <<<"$BODY_OUT"; }
in_box() { "$AENV" exec "$1" -- sh -c "$2" 2>&1; }
start_counter() {
    in_box "$1" 'nohup sh -c "echo \$\$ > /root/counter.pid; i=0; while true; do i=\$((i+1)); echo \$i > /root/count.new; mv /root/count.new /root/count; sleep 0.2; done" >/dev/null 2>&1 &' >/dev/null
}
count_of() { in_box "$1" 'cat /root/count' | grep -E '^[0-9]+$'; }
counter_pid() { in_box "$1" 'p=$(cat /root/counter.pid) && grep -q "while true" /proc/$p/cmdline && echo $p' | grep -E '^[0-9]+$'; }
# Whether envd itself takes a token, asked from inside the sandbox.
envd_accepts() { # id token -> yes/no
    in_box "$1" "/agentenv/bin/busybox wget -q -O /dev/null --header 'X-Access-Token: $2' http://127.0.0.1:$ENVD_PORT/envs && echo yes || echo no" | tail -1
}
captures() { find "$CAPTURES" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l; }
dumps() { find "$DUMPS" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l; }
# The server's "container ready" lines, without colours.
log_lines() { sed 's/\x1b\[[0-9;]*m//g' "$LOG" | grep "$1"; }
ready_lines() { log_lines 'container ready'; }
field() { grep -o " $1=[^ ]*" | cut -d= -f2 | tr -d '"'; }
sandbox_mounts() { grep -c "/container/sandboxes/" /proc/self/mountinfo; }
runtime_containers() { "$RUNTIME" --root "$RUNTIME_ROOT" list -q 2>/dev/null | grep -c '^aenv-'; }
# Every volume, following the list's pages: "<id> <name>" lines, sorted.
all_volumes() {
    local token= headers body
    headers=$(mktemp) body=$(mktemp)
    while :; do
        curl -s -D "$headers" -o "$body" "$API/volumes?limit=100${token:+&nextToken=$token}" -H "X-API-Key: $KEY"
        jq -r '(arrays // .volumes // [])[] | "\(.volumeID) \(.name)"' "$body"
        token=$(tr -d '\r' < "$headers" | awk 'tolower($1) == "x-next-token:" {print $2}')
        [ -n "$token" ] || break
    done | sort
    rm -f "$headers" "$body"
}
volume_ids() { all_volumes | cut -d' ' -f1; }

: > "$LOG"
start_server
VOLUMES_BEFORE=$(volume_ids)

# --- 1. capture ---------------------------------------------------------------
call POST /volumes "{\"name\":\"$VOLUME\",\"sizeMB\":256}"
check "create volume" test "$STATUS" = 201
call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"backend\":\"container\",\"timeout\":600,\"secure\":true,\"volumeMounts\":[{\"name\":\"$VOLUME\",\"path\":\"/data\"}]}"
S=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
S_TOKEN=$(jq -r '.envdAccessToken // empty' <<<"$BODY_OUT")
check "create a secure source with a volume" test "$STATUS" = 201 -a -n "$S_TOKEN"
in_box "$S" 'echo before > /root/marker && echo before > /data/v && sync' >/dev/null
start_counter "$S"
sleep 1
S_PID=$(counter_pid "$S")
S_COUNT=$(count_of "$S")
START=$(date +%s%N)
call POST "/sandboxes/$S/snapshots" "{\"name\":\"ctsnap-$$\"}"
SNAP_MS=$((($(date +%s%N) - START) / 1000000))
SNAPSHOT=$(jq -r '.snapshotID // empty' <<<"$BODY_OUT")
check "snapshot the source (HTTP $STATUS, ${SNAP_MS} ms)" test "$STATUS" = 201 -a -n "$SNAPSHOT"
[ "$STATUS" = 201 ] || echo "      $BODY_OUT"
check "no capture left behind" test "$(captures)" = 0
CAPTURED=$(log_lines 'container captured for a snapshot' | tail -1)
echo "      capture:$(grep -o ' \(pre_dump\|pre_dump_ms\|frozen_ms\|dump_ms\|seal_ms\)=[^ ]*' <<<"$CAPTURED" | tr -d '\n')"
echo "      archive:$(log_lines 'snapshot dump archived' | tail -1 | grep -o ' \(pack_ms\|archive_bytes\|compression\)=[^ ]*' | tr -d '\n')"
if [ "${SNAP_PRE_DUMP_MIN_MB:-}" = 0 ]; then
    check "the capture pre-dumped" test "$(field pre_dump <<<"$CAPTURED")" = true
fi
check "the node kept the captured dump for launches" test "$(dumps)" = 1
check "the source is running" test "$(state_of "$S")" = running
C1=$(count_of "$S"); sleep 0.5; C2=$(count_of "$S")
check "its process runs on ($C1 -> $C2)" test "${C2:-0}" -gt "${C1:-0}"
in_box "$S" 'echo after > /root/marker && echo after > /data/v && sync' >/dev/null

# --- 2. a secure launch ----------------------------------------------------------
launch ',"secure":true'
A=$ID; A_TOKEN=$TOKEN
check "launch from the snapshot (HTTP $STATUS, ${LAUNCH_MS} ms)" test "$STATUS" = 201 -a -n "$A"
[ "$STATUS" = 201 ] || echo "      $BODY_OUT"
check "it is a container" test "$(jq -r .backend <<<"$BODY_OUT")" = container
check "it runs the source's process (pid $S_PID)" test -n "$S_PID" -a "$(counter_pid "$A")" = "$S_PID"
C1=$(count_of "$A"); sleep 0.5; C2=$(count_of "$A")
check "it counts on from the snapshot ($S_COUNT, then $C1 -> $C2)" \
    test "${C1:-0}" -ge "${S_COUNT:-1}" -a "${C2:-0}" -gt "${C1:-0}"
check "its rootfs is as captured" test "$(in_box "$A" 'cat /root/marker')" = before
check "its volume is as captured" test "$(in_box "$A" 'cat /data/v')" = before
check "its envd takes its own token" test "$(envd_accepts "$A" "$A_TOKEN")" = yes
check "and refuses the source's" test "$(envd_accepts "$A" "$S_TOKEN")" = no
check "the source's envd refuses the launch's token" test "$(envd_accepts "$S" "$A_TOKEN")" = no
check "it unpacked no dump of its own" test ! -e "$AENV_HOME_PATH/container/sandboxes/$A/criu-images"
check "it restored from the captured dump" test "$(ready_lines | grep "aenv-$A" | field dump_cache)" = hit
check "the node keeps one unpacked dump" test "$(dumps)" = 1
in_box "$A" 'echo launched > /data/v && sync' >/dev/null
check "its volume writes stay out of the source" test "$(in_box "$S" 'cat /data/v')" = after

# --- 3. a non-secure launch -----------------------------------------------------
launch ',"secure":false'
B=$ID
check "launch without a token (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$B" -a -z "$TOKEN"
check "it runs the source's process" test "$(counter_pid "$B")" = "$S_PID"
check "its envd takes no token" test "$(envd_accepts "$B" "")" = yes
check "and its volume is its own copy as captured" test "$(in_box "$B" 'cat /data/v')" = before
check "it reused the unpacked dump" test "$(ready_lines | grep "aenv-$B" | field dump_cache)" = hit

# --- 4. the snapshot outlives its source ------------------------------------------
call DELETE "/sandboxes/$S"
check "delete the source (HTTP $STATUS)" test "$STATUS" = 204
launch ',"secure":true'
C=$ID
check "launch after the source is gone (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$C"
check "it runs the source's process" test "$(counter_pid "$C")" = "$S_PID"

# --- 5. a launch cannot change the mounts ---------------------------------------------
launch ",\"volumeMounts\":[{\"name\":\"$VOLUME\",\"path\":\"/other\"}]"
check "a launch with other volumes is refused (HTTP $STATUS)" test "$STATUS" = 400

# --- 6. concurrent launches ---------------------------------------------------------
PAR=$(mktemp -d /state/snapshot-par.XXXXXX)
CURLS=()
for i in $(seq 1 "$CONCURRENT"); do
    curl -s -o "$PAR/$i.json" -w '%{http_code}' -X POST "$API/sandboxes" -H "X-API-Key: $KEY" \
        -H 'Content-Type: application/json' \
        -d "{\"templateID\":\"$SNAPSHOT\",\"timeout\":600,\"secure\":true}" > "$PAR/$i.status" &
    CURLS+=($!)
done
# Not a bare `wait`: that would wait for the server too.
wait "${CURLS[@]}"
OK=0
for f in "$PAR"/*.status; do [ "$(cat "$f")" = 201 ] && OK=$((OK + 1)); done
mapfile -t PAR_IDS < <(jq -r '.sandboxID // empty' "$PAR"/*.json)
check "$CONCURRENT concurrent launches all succeed ($OK)" test "$OK" = "$CONCURRENT" -a "${#PAR_IDS[@]}" = "$CONCURRENT"
SAME=0
for id in "${PAR_IDS[@]}"; do [ "$(counter_pid "$id")" = "$S_PID" ] && SAME=$((SAME + 1)); done
check "each runs the source's process ($SAME)" test "$SAME" = "$CONCURRENT"
MAX_QUEUED=0
for id in "${PAR_IDS[@]}"; do
    q=$(ready_lines | grep "aenv-$id" | field queued_ms)
    [ "${q:-0}" -gt "$MAX_QUEUED" ] && MAX_QUEUED=$q
done
check "some waited their turn at the bound of $RESTORE_CONCURRENCY (longest ${MAX_QUEUED} ms)" test "$MAX_QUEUED" -gt 50
UNPACKS=$(log_lines 'snapshot dump unpacked' | wc -l)
MISSES=$(ready_lines | field dump_cache | grep -c '^miss$')
check "all $((CONCURRENT + 3)) launches used the captured dump ($UNPACKS unpacked, $MISSES misses)" \
    test "$UNPACKS" = 0 -a "$MISSES" = 0
echo "      phases of the concurrent launches (ms):"
for id in "${PAR_IDS[@]}"; do
    ready_lines | grep "aenv-$id" | grep -o ' \(queued\|storage\|network\|dump\|spawn\|restore\|envd\|init\)_ms=[^ ]*\| dump_cache=[^ ]*' | tr -d '\n' | sed 's/^/       /'
    echo
done
rm -rf "$PAR"

# --- 7. after a restart, a launch unpacks the stored dump -----------------------------
for id in "$A" "$B" "$C" "${PAR_IDS[@]}"; do call DELETE "/sandboxes/$id"; done
stop_server
# The idle dump stays until it is evicted or the server restarts.
start_server
check "a restart clears the dump cache" test "$(dumps)" = 0
launch ',"secure":true'
D=$ID
check "launch after the restart (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$D"
check "it unpacked the stored dump" test "$(ready_lines | grep "aenv-$D" | field dump_cache)" = miss
check "it runs the source's process" test "$(counter_pid "$D")" = "$S_PID"
check "its rootfs is as captured" test "$(in_box "$D" 'cat /root/marker')" = before
call DELETE "/sandboxes/$D"

# --- cleanup ---------------------------------------------------------------------
call DELETE "/snapshots/$SNAPSHOT"
check "delete the snapshot (HTTP $STATUS)" test "$STATUS" = 204 -o "$STATUS" = 200
for volume in $(comm -13 <(echo "$VOLUMES_BEFORE") <(volume_ids)); do
    call DELETE "/volumes/$volume"
done
check "no runtime containers left" test "$(runtime_containers)" = 0
check "no sandbox mounts left" test "$(sandbox_mounts)" = 0
check "no capture left" test "$(captures)" = 0
stop_server

echo
if [ "$FAILURES" -eq 0 ]; then echo "container snapshot: all checks passed"; else echo "container snapshot: $FAILURES check(s) failed"; exit 1; fi
