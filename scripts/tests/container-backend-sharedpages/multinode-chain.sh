#!/bin/bash
# Snapshot dump layouts across nodes (container.snapshot_dump_layout).
#
# Two nodes are simulated on this machine, one server at a time. Each has
# its own home (dump cache, artifact cache, image cache, sandbox records,
# API key); they share only a posix_fs snapshot repository, which stands
# for the object store and the network between them.
#
# For each layout, chain and then self-contained (the control), with
# shared pages on:
#   node A: a source holds MIB MiB of a known pattern (pattern.c) and is
#     snapshotted (S1); a launch L of S1 writes 1% and is snapshotted (S2),
#     writes 1% again and is snapshotted (S3). Every snapshot reports how
#     much the repository grew.
#   node B: launches S3 and S2 (both read the pattern as L left it, and
#     MADV_DONTNEED on mapped memory is refused); reports the dump bytes it
#     unpacked for each. The launch K of S3 writes 10% and is snapshotted
#     (S4).
#   node A again: launches S4, which reads the pattern as K left it.
# With chain, the repository grows by about S1 and then about 1% per
# snapshot (10% for S4), S2 unpacks nothing on B after S3, and S3 and S4
# each store one new layer;
# self-contained stores and unpacks the whole chain every time. At the
# end, a summary table compares the two.
#
# Run as root inside the dev container after building the server, ublk
# daemon and CLI, and the patched CRIU (images/criu/build.sh):
#   docker exec -e CHAIN_TOOLS_VERSION=0.1.2-dev.3 \
#     -e 'CHAIN_TOOLS_URL=ocidir:///state/tools-oci:{version}' \
#     yzd-aenv-ct-dev bash /src/scripts/tests/container-backend-sharedpages/multinode-chain.sh
# CHAIN_MIB (default 256), CHAIN_RUNTIME (runc), CHAIN_CRIU
# (/state/criu-shared/criu), CHAIN_IMAGE (ubuntu:22.04).
#
# It refuses to run beside another server, and runs in a private mount
# namespace on fresh state directories, so it cannot touch an existing
# development environment.
set -uo pipefail

PORT=18000
RUNTIME_PATH=${AENV_RUNTIME_PATH:-/run/yzd-aenv-ct}
if [ "${1:-}" != --isolated ]; then
    [ "$EUID" = 0 ] || { echo "run as root inside the dev container" >&2; exit 2; }
    if pgrep -f '(^|/)target/debug/server( |$)' >/dev/null || [ -n "$(ss -H -ltn "sport = :$PORT")" ]; then
        echo "a server is running or port $PORT is taken; stop it first" >&2
        exit 2
    fi
    ISO=$(mktemp -d /state/multinode-chain-iso.XXXXXX)
    mkdir -p "$ISO"/{run,tmp,cli}
    rc=0
    unshare --mount --propagation private bash "$0" --isolated "$ISO" || rc=$?
    if [ "$rc" = 0 ]; then rm -rf "$ISO"; else echo "state kept in $ISO"; fi
    exit "$rc"
fi
ISO=$2
NODE_SEED=$AENV_HOME_PATH
mount --bind "$ISO/run" "$RUNTIME_PATH"
mount --bind "$ISO/tmp" /tmp
export TMPDIR=/tmp XDG_CONFIG_HOME=$ISO/cli
mkdir -p "$XDG_CONFIG_HOME/aenv"

HERE=$(cd "$(dirname "$0")" && pwd)
BASE=/src/scripts/tests/container-backend-c0/c0.toml
SERVER=/target/debug/server
AENV=/target/debug/aenv
API=http://127.0.0.1:$PORT
IMAGE=${CHAIN_IMAGE:-docker.io/library/ubuntu:22.04}
RUNTIME=${CHAIN_RUNTIME:-runc}
CRIU=${CHAIN_CRIU:-/state/criu-shared/criu}
MIB=${CHAIN_MIB:-256}
LOG=$ISO/server.log
RUNTIME_ROOT=$RUNTIME_PATH/container/runtime
FAILURES=0
SERVER_PID=
NODE=
LAYOUT=
declare -A REPO_MIB UNPACK_MIB HTTP_S

pass() { echo "PASS  $*"; }
fail() { echo "FAIL  $*"; FAILURES=$((FAILURES + 1)); }
check() { local label=$1; shift; if "$@"; then pass "$label"; else fail "$label"; fi; }

# A node's home, made on first use from this node's deps and image cache.
node_home() { # node
    local home=$ISO/$LAYOUT/$1/home
    if [ ! -d "$home" ]; then
        mkdir -p "$home"
        cp -a --reflink=auto "$NODE_SEED/deps" "$NODE_SEED/image-cache" "$home/" 2>/dev/null
    fi
    echo "$home"
}
start_node() { # node
    NODE=$1
    local home dir=$ISO/$LAYOUT/$1
    home=$(node_home "$1")
    sed -e 's/^enabled_backends = .*/enabled_backends = ["container"]/' \
        -e "s/^node_id = .*/node_id = \"chain-$1\"/" "$BASE" > "$dir/server.toml"
    # P2P off: the repository is the only way between the nodes.
    sed -i -e 's/^p2p_enabled = .*/p2p_enabled = false/' \
        -e "s|^# \[backend.posix_fs\]|[backend.posix_fs]|" \
        -e "s|^# snapshot_store = .*|snapshot_store = \"$REPO\"|" "$dir/server.toml"
    grep -q "^snapshot_store = \"$REPO\"" "$dir/server.toml" ||
        { echo "cannot point node $1 at the shared repository"; exit 1; }
    printf '\n[container]\nruntime = "%s"\nshared_pages = true\ncriu_path = "%s"\nsnapshot_dump_layout = "%s"\n' \
        "$RUNTIME" "$CRIU" "$LAYOUT" >> "$dir/server.toml"
    if [ -n "${CHAIN_TOOLS_VERSION:-}" ]; then
        sed -i "/^\[tools\]/a version = \"$CHAIN_TOOLS_VERSION\"\nurl = \"$CHAIN_TOOLS_URL\"" "$dir/server.toml"
    fi
    echo "=== $LAYOUT node $1" >> "$LOG"
    NODE_LOG=$dir/server.log
    AENV_HOME_PATH=$home AENV_CONFIG_PATH=$dir/server.toml \
        API_ADDR=127.0.0.1:$PORT "$SERVER" >> "$NODE_LOG" 2>&1 &
    SERVER_PID=$!
    local ready=no
    for _ in $(seq 1 240); do
        kill -0 "$SERVER_PID" 2>/dev/null || break
        if curl -sf -o /dev/null --max-time 1 "$API/health" &&
            ss -H -ltnp "sport = :$PORT" | grep -q "pid=$SERVER_PID,"; then
            ready=yes
            break
        fi
        sleep 0.5
    done
    [ "$ready" = yes ] || { echo "node $1 did not start; see $NODE_LOG"; exit 1; }
    KEY=$(cat "$home/secrets/api-key")
    (umask 077; printf 'url = "%s"\napi_key = "%s"\n' "$API" "$KEY" > "$XDG_CONFIG_HOME/aenv/credentials")
}
stop_node() {
    [ -n "$SERVER_PID" ] && kill -TERM "$SERVER_PID" 2>/dev/null && wait "$SERVER_PID" 2>/dev/null
    SERVER_PID=
    [ -n "${NODE_LOG:-}" ] && cat "$NODE_LOG" >> "$LOG"
}
trap stop_node EXIT

call() {
    local out
    out=$(curl -s -w '\n%{http_code} %{time_total}' -X "$1" "$API$2" -H "X-API-Key: $KEY" \
        -H 'Content-Type: application/json' ${3:+-d "$3"})
    local tail=${out##*$'\n'}
    STATUS=${tail% *}
    SECONDS_TAKEN=${tail#* }
    BODY_OUT=${out%$'\n'*}
}
in_box() { "$AENV" exec "$1" -- sh -c "$2" 2>&1; }
ask() { # box label signal -> the answer's words after the label
    in_box "$1" "echo $2 > /root/pat/label; kill -$3 \$(awk '/ ready /{print \$3; exit}' /root/pat/log)" >/dev/null
    for _ in $(seq 1 300); do
        local line
        line=$(in_box "$1" "grep '^$2 ' /root/pat/log | tail -1")
        if [ -n "$line" ]; then echo "${line#"$2 "}"; return; fi
        sleep 0.2
    done
    echo "no answer"
}
plain() { sed 's/\x1b\[[0-9;]*m//g' "$NODE_LOG"; }
repo_bytes() { du -sb "$REPO" | cut -f1; }
mib() { echo $(( ($1 + 524287) >> 20 )); }
# Bytes of dump archives this node has unpacked so far.
unpacked_bytes() {
    plain | grep 'snapshot dump unpacked' | grep -o 'archive_bytes=[0-9]*' | cut -d= -f2 |
        awk '{s += $1} END {print s + 0}'
}
launch() { # template -> ID
    call POST /sandboxes "{\"templateID\":\"$1\",\"timeout\":900,\"secure\":true}"
    ID=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
    [ "$STATUS" = 201 ] && [ -n "$ID" ]
}
snapshot() { # box name -> SNAP; records how much the repository grew
    local before after
    before=$(repo_bytes)
    call POST "/sandboxes/$1/snapshots" "{\"name\":\"chain-$$-$LAYOUT-$2\"}"
    SNAP=$(jq -r '.snapshotID // empty' <<<"$BODY_OUT")
    after=$(repo_bytes)
    REPO_MIB[$LAYOUT,$2]=$(mib $((after - before)))
    HTTP_S[$LAYOUT,$2]=$SECONDS_TAKEN
    check "$LAYOUT: snapshot $2 on node $NODE (HTTP $STATUS, repository +${REPO_MIB[$LAYOUT,$2]} MiB)" \
        test "$STATUS" = 201 -a -n "$SNAP"
}
launch_counted() { # template name -> ID; records the dump bytes it unpacked
    local before
    before=$(unpacked_bytes)
    launch "$1"
    UNPACK_MIB[$LAYOUT,$2]=$(mib $(( $(unpacked_bytes) - before )))
    HTTP_S[$LAYOUT,launch-$2]=$SECONDS_TAKEN
    check "$LAYOUT: node $NODE launches $2 (HTTP $STATUS, unpacked ${UNPACK_MIB[$LAYOUT,$2]} MiB)" \
        test -n "$ID"
}
# Pages a 1% write (pattern.c's SIGWINCH: every 100th page) changes.
ONE_PERCENT=$(( ((MIB << 8) + 99) / 100 ))
verifies_as() { # box label expected-answer ("verify ok" or "verify bad N")
    local got words
    words=$(wc -w <<<"$3")
    got=$(ask "$1" "$2" USR1 | cut -d' ' -f1-"$words")
    [ "$got" = "$3" ] || echo "      $2: got '$got', expected '$3'"
    [ "$got" = "$3" ]
}

run_layout() { # chain|self-contained
    LAYOUT=$1
    REPO=$ISO/$LAYOUT/repository
    mkdir -p "$REPO" "$ISO/$LAYOUT/a" "$ISO/$LAYOUT/b"
    local S L K S1 S2 S3 S4 n

    start_node a
    call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"backend\":\"container\",\"timeout\":900,\"secure\":true,\"cpuCount\":2,\"memoryMB\":$((MIB + 512))}"
    S=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
    check "$LAYOUT: create the source on node a (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$S"
    "$AENV" upload --user root "$S" "$ISO/pattern" /root/pattern >/dev/null 2>&1
    in_box "$S" "mkdir -p /root/pat && echo src > /root/pat/label && chmod 755 /root/pattern && nohup /root/pattern /root/pat $MIB </dev/null >/dev/null 2>&1 &" >/dev/null
    for _ in $(seq 1 120); do in_box "$S" 'grep -q " ready " /root/pat/log' >/dev/null && break; sleep 0.5; done
    check "$LAYOUT: the source holds the pattern" verifies_as "$S" src-verify "verify ok"
    snapshot "$S" S1
    S1=$SNAP
    launch "$S1"
    L=$ID
    check "$LAYOUT: launch L of S1 (HTTP $STATUS)" test -n "$L"
    check "$LAYOUT: L writes 1%" test "$(ask "$L" l-write1 WINCH | cut -d' ' -f1)" = wrote
    snapshot "$L" S2
    S2=$SNAP
    check "$LAYOUT: L writes 1% again" test "$(ask "$L" l-write2 WINCH | cut -d' ' -f1)" = wrote
    snapshot "$L" S3
    S3=$SNAP
    if [ "$LAYOUT" = chain ]; then
        n=$(plain | grep 'snapshot dump layers stored' | tail -1 | grep -o 'layers_stored=[0-9]*' | cut -d= -f2)
        check "chain: S3 stores one new layer (${n:-none})" test "${n:-0}" = 1
        call POST "/sandboxes/$L/snapshots" '{"dumpLayout":"sideways"}'
        check "chain: an unknown dumpLayout is refused (HTTP $STATUS)" test "$STATUS" = 400
    fi
    for id in "$S" "$L"; do call DELETE "/sandboxes/$id"; done
    stop_node

    start_node b
    launch_counted "$S3" S3
    K=$ID
    check "$LAYOUT: node b's S3 reads L's writes" verifies_as "$K" b-s3 "verify bad $ONE_PERCENT"
    launch_counted "$S2" S2
    local K2=$ID
    check "$LAYOUT: node b's S2 reads L's writes" verifies_as "$K2" b-s2 "verify bad $ONE_PERCENT"
    if [ "$LAYOUT" = chain ]; then
        check "chain: S2 unpacks nothing after S3 on node b (${UNPACK_MIB[$LAYOUT,S2]} MiB)" \
            test "${UNPACK_MIB[$LAYOUT,S2]}" = 0
    fi
    check "$LAYOUT: K writes 10%" test "$(ask "$K" k-write USR2 | cut -d' ' -f1)" = wrote
    snapshot "$K" S4
    S4=$SNAP
    if [ "$LAYOUT" = chain ]; then
        n=$(plain | grep 'snapshot dump layers stored' | tail -1 | grep -o 'layers_stored=[0-9]*' | cut -d= -f2)
        check "chain: S4 on node b stores one new layer (${n:-none})" test "${n:-0}" = 1
    fi
    n=$(ask "$K2" b-dontneed ALRM | cut -d' ' -f2-3)
    check "$LAYOUT: MADV_DONTNEED on node b's mapped memory is refused ($n)" test "$n" = "refused 22"
    for id in "$K" "$K2"; do call DELETE "/sandboxes/$id"; done
    stop_node

    start_node a
    launch_counted "$S4" S4
    # K wrote every 10th page, which covers L's 1%.
    local tenth=$(( ((MIB << 8) + 9) / 10 ))
    check "$LAYOUT: node a's S4 reads K's writes" verifies_as "$ID" a-s4 "verify bad $tenth"
    call DELETE "/sandboxes/$ID"
    for snap in "$S1" "$S2" "$S3" "$S4"; do call DELETE "/snapshots/$snap"; done
    check "$LAYOUT: no runtime containers left" \
        test "$("$RUNTIME" --root "$RUNTIME_ROOT" list -q 2>/dev/null | grep -c '^aenv-')" = 0
    check "$LAYOUT: no sandbox mounts left" test "$(grep -c /container/sandboxes/ /proc/self/mountinfo)" = 0
    stop_node
}

: > "$LOG"
gcc -O2 -Wall -Wextra -Werror -static -o "$ISO/pattern" "$HERE/pattern.c" || { echo "cannot build pattern"; exit 1; }
check "the patched CRIU shares pages" "$CRIU" check --share-pages
ublk_before=$(ls /dev/ | grep -c '^ublkb')

run_layout chain
run_layout self-contained

ublk_after=$(ls /dev/ | grep -c '^ublkb')
check "no ublk block devices left ($ublk_before before, $ublk_after after)" test "$ublk_after" -le "$ublk_before"

# The chain must cost a fraction of the whole chain per incremental snapshot.
for s in S2 S3 S4; do
    check "chain: $s grows the repository by under a quarter of S1 (${REPO_MIB[chain,$s]} of ${REPO_MIB[chain,S1]} MiB)" \
        test "$(( ${REPO_MIB[chain,$s]} * 4 ))" -lt "${REPO_MIB[chain,S1]}"
done

echo
echo "MiB of repository growth per snapshot, and of dumps unpacked per launch (MIB=$MIB, $RUNTIME):"
printf '  %-15s %8s %8s %8s %8s | %10s %10s %10s\n' layout S1 S2 S3 S4 "B:S3" "B:S2" "A:S4"
for layout in chain self-contained; do
    printf '  %-15s %8s %8s %8s %8s | %10s %10s %10s\n' "$layout" \
        "${REPO_MIB[$layout,S1]:-}" "${REPO_MIB[$layout,S2]:-}" "${REPO_MIB[$layout,S3]:-}" "${REPO_MIB[$layout,S4]:-}" \
        "${UNPACK_MIB[$layout,S3]:-}" "${UNPACK_MIB[$layout,S2]:-}" "${UNPACK_MIB[$layout,S4]:-}"
done
echo "Seconds per snapshot request and per launch:"
for layout in chain self-contained; do
    echo "  $layout: snapshot S1 ${HTTP_S[$layout,S1]:-} S2 ${HTTP_S[$layout,S2]:-} S3 ${HTTP_S[$layout,S3]:-} S4 ${HTTP_S[$layout,S4]:-}; launch B:S3 ${HTTP_S[$layout,launch-S3]:-} B:S2 ${HTTP_S[$layout,launch-S2]:-} A:S4 ${HTTP_S[$layout,launch-S4]:-}"
done
cp "$LOG" /state/multinode-chain-server.log 2>/dev/null
echo
if [ "$FAILURES" -eq 0 ]; then echo "multinode chain: all checks passed"; else echo "multinode chain: $FAILURES check(s) failed"; exit 1; fi
