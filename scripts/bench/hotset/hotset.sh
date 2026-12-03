#!/bin/bash
# Week-1 check 5: does a snapshot's hot set predict what a cold node reads?
#
#   bash scripts/bench/hotset/hotset.sh OUT [MODES]
#
# Two nodes, one server at a time on :18000 (like multinode-chain.sh), with
# private homes and one posix_fs repository standing in for the object store
# (HOT_DELAY_MS, default 20, added to every ranged read as the network).
#
# For each mode, node a: a source runs hot.py (HOT_MIB, default 1024) and is
# snapshotted (S1); a launch L of S1 writes 1% (S2), writes 1% again, reads
# a working set, and is snapshotted (S3, which records L's hot set). Node b,
# with an empty cache, launches K from S3 and runs two steps reading phase
# 1's working set; then K is snapshotted (S3', K's own hot set).
#
# MODES (default "hot stale nohot eager"):
#   hot    lazy fetch; L read phase 1 before S3 (the hot set is current)
#   stale  lazy fetch; L read phase 0 before S3 (recorded once, out of date)
#   nohot  as hot, with container.dump_lazy_hotset = false on node b
#   eager  chain layout without lazy fetch: node b unpacks the chain first
#
# Writes OUT/results.jsonl (one line per mode) and OUT/<mode>/ (configs,
# logs, the repository). hotset_report.py OUT adds the hot set's recall and
# precision against S3' and prints the table.
#
# Environment: HOT_MIB, HOT_DELAY_MS, HOT_SERVER (/target/release/server),
# HOT_CLI (/target/release/aenv), HOT_CRIU (/state/criu-shared/criu),
# HOT_IMAGE (python:3.12), AENV_CONTAINER_USER_NAMESPACE (passed to the
# server). Run as root inside the dev container, with no server running.
set -uo pipefail

PORT=18000
RUNTIME_PATH=${AENV_RUNTIME_PATH:-/run/yzd-aenv-ct}
if [ "${1:-}" != --isolated ]; then
    OUT=${1:?usage: hotset.sh OUT [MODES]}
    MODES=${2:-hot stale nohot eager}
    [ "$EUID" = 0 ] || { echo "run as root inside the dev container" >&2; exit 2; }
    if pgrep -f '(^|/)target/(debug|release)/server( |$)' >/dev/null || [ -n "$(ss -H -ltn "sport = :$PORT")" ]; then
        echo "a server is running or port $PORT is taken; stop it first" >&2
        exit 2
    fi
    mkdir -p "$OUT"
    OUT=$(cd "$OUT" && pwd)
    ISO=$(mktemp -d /state/hotset-iso.XXXXXX)
    chmod 755 "$ISO"
    mkdir -p "$ISO"/{run,tmp,cli}
    rc=0
    unshare --mount --propagation private bash "$0" --isolated "$ISO" "$OUT" "$MODES" || rc=$?
    echo "state in $ISO (the repositories and node homes; delete it when done)"
    exit "$rc"
fi
ISO=$2
OUT=$3
MODES=$4
NODE_SEED=$AENV_HOME_PATH
mount --bind "$ISO/run" "$RUNTIME_PATH"
mount --bind "$ISO/tmp" /tmp
export TMPDIR=/tmp XDG_CONFIG_HOME=$ISO/cli
mkdir -p "$XDG_CONFIG_HOME/aenv"

HERE=$(cd "$(dirname "$0")" && pwd)
BASE=/src/scripts/tests/container-backend-c0/c0.toml
SERVER=${HOT_SERVER:-/target/release/server}
AENV=${HOT_CLI:-/target/release/aenv}
CRIU=${HOT_CRIU:-/state/criu-shared/criu}
IMAGE=${HOT_IMAGE:-docker.io/library/python:3.12}
MIB=${HOT_MIB:-1024}
DELAY_MS=${HOT_DELAY_MS:-20}
API=http://127.0.0.1:$PORT
SERVER_PID=
NODE_LOG=
FAILURES=0

pass() { echo "PASS  $*"; }
fail() { echo "FAIL  $*"; FAILURES=$((FAILURES + 1)); }
check() { local label=$1; shift; if "$@"; then pass "$label"; else fail "$label"; fi; }

start_node() { # node lazy hotset
    local dir=$ISO/$MODE/$1 home=$ISO/$MODE/$1/home
    mkdir -p "$home"
    cp -a --reflink=auto "$NODE_SEED/deps" "$NODE_SEED/image-cache" "$home/" 2>/dev/null
    sed -e 's/^enabled_backends = .*/enabled_backends = ["container"]/' \
        -e "s/^node_id = .*/node_id = \"hotset-$1\"/" \
        -e 's/^p2p_enabled = .*/p2p_enabled = false/' \
        -e "s|^# \[backend.posix_fs\]|[backend.posix_fs]|" \
        -e "s|^# snapshot_store = .*|snapshot_store = \"$REPO\"|" "$BASE" > "$dir/server.toml"
    grep -q "^snapshot_store = \"$REPO\"" "$dir/server.toml" ||
        { echo "cannot point node $1 at the repository"; exit 1; }
    printf '\n[container]\nruntime = "runc"\nshared_pages = true\ncriu_path = "%s"\nsnapshot_dump_layout = "chain"\ndump_compression = "none"\ndump_lazy_fetch = %s\ndump_lazy_hotset = %s\n' \
        "$CRIU" "$2" "$3" >> "$dir/server.toml"
    NODE_LOG=$dir/server.log
    local delay=0
    [ "$2" = true ] && delay=$DELAY_MS
    AENV_HOME_PATH=$home AENV_CONFIG_PATH=$dir/server.toml AENV_TEST_DUMP_RANGE_DELAY_MS=$delay \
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
plain() { sed 's/\x1b\[[0-9;]*m//g' "$NODE_LOG"; }
now_ms() { echo $(( $(date +%s%N) / 1000000 )); }

N=0
step() { # box op args... -> REPLY ("ok|bad ELAPSED_MS PAGES"), WALL_MS
    N=$((N + 1))
    local t0 line
    t0=$(now_ms)
    line=$(in_box "$1" "echo '$N ${*:2}' > /root/hot/cmd.tmp && mv /root/hot/cmd.tmp /root/hot/cmd &&
        for i in \$(seq 6000); do grep -q '^$N ' /root/hot/done 2>/dev/null && break; sleep 0.05; done;
        cat /root/hot/done")
    WALL_MS=$(( $(now_ms) - t0 ))
    REPLY=${line#"$N "}
    [ "${line%% *}" = "$N" ] || REPLY="none"
}
snapshot() { # box -> SNAP
    call POST "/sandboxes/$1/snapshots" "{\"name\":\"hotset-$$-$MODE-$2\"}"
    SNAP=$(jq -r '.snapshotID // empty' <<<"$BODY_OUT")
    check "$MODE: snapshot $2 (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$SNAP"
}
launch() { # template -> ID
    call POST /sandboxes "{\"templateID\":\"$1\",\"timeout\":1800,\"secure\":false}"
    ID=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
    [ "$STATUS" = 201 ] && [ -n "$ID" ]
}
sum_field() { # message field [from-line]
    plain | tail -n +"${3:-1}" | grep "$1" | grep -o "$2=[0-9]*" | cut -d= -f2 | awk '{s += $1} END {print s + 0}'
}

run_mode() {
    MODE=$1
    REPO=$ISO/$MODE/repository
    mkdir -p "$REPO" "$ISO/$MODE/a" "$ISO/$MODE/b"
    local lazy=true hotset=true record_phase=1 S L K S1 S2 S3 S3B
    case "$MODE" in
        hot) ;;
        stale) record_phase=0 ;;
        nohot) ;;
        eager) lazy=false ;;
        *) echo "unknown mode $MODE"; return ;;
    esac
    echo "=== $MODE"

    start_node a "$lazy" true
    call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"backend\":\"container\",\"timeout\":1800,\"secure\":false,\"cpuCount\":2,\"memoryMB\":$((MIB + 1024))}"
    S=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
    check "$MODE: create the source (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$S"
    "$AENV" upload --user root "$S" "$HERE/hot.py" /root/hot.py >/dev/null 2>&1
    in_box "$S" "mkdir -p /root/hot && nohup python3 /root/hot.py /root/hot $MIB </dev/null >/root/hot/out 2>&1 &" >/dev/null
    for _ in $(seq 1 600); do in_box "$S" 'test -s /root/hot/ready' >/dev/null && break; sleep 0.5; done
    check "$MODE: the source holds the image" in_box "$S" 'test -s /root/hot/ready'
    snapshot "$S" S1; S1=$SNAP
    call DELETE "/sandboxes/$S"
    launch "$S1"; L=$ID
    check "$MODE: launch L of S1" test -n "$L"
    step "$L" write 101 10
    snapshot "$L" S2; S2=$SNAP
    step "$L" write 102 10
    step "$L" touch "$record_phase" 7 20
    check "$MODE: L reads its working set ($REPLY)" test "${REPLY%% *}" = ok
    snapshot "$L" S3; S3=$SNAP
    local hot_pages
    hot_pages=$(plain | grep 'hot set recorded' | tail -1 | grep -o ' pages=[0-9]*' | cut -d= -f2)
    stop_node

    local b_hotset=true
    [ "$MODE" = nohot ] && b_hotset=false
    start_node b "$lazy" "$b_hotset"
    local from t0 ready_ms
    from=$(plain | wc -l)
    t0=$(now_ms)
    launch "$S3"; K=$ID
    ready_ms=$(( $(now_ms) - t0 ))
    check "$MODE: node b launches K of S3 (HTTP $STATUS, ${ready_ms} ms)" test -n "$K"
    local images lazy_ready unpacked
    images=$(sum_field 'dump level images fetched' fetched_bytes "$((from + 1))")
    lazy_ready=$(plain | grep 'container ready' | grep "aenv-$K" | tail -1 | grep -o 'lazy_fetched_bytes=[0-9]*' | cut -d= -f2)
    unpacked=$(sum_field 'snapshot dump unpacked' archive_bytes "$((from + 1))")
    step "$K" touch 1 8 20
    local first=$REPLY first_wall=$WALL_MS
    check "$MODE: K's first step reads the right pages ($first)" test "${first%% *}" = ok
    step "$K" touch 1 9 20
    local second=$REPLY second_wall=$WALL_MS
    # The background fetch: wait until every served level is fetched.
    local served done_levels
    for _ in $(seq 1 600); do
        served=$(plain | tail -n +"$((from + 1))" | grep -c 'lazy dump level served')
        done_levels=$(plain | tail -n +"$((from + 1))" | grep -c 'lazy dump level fetched')
        [ "$done_levels" -ge "$served" ] && break
        sleep 0.5
    done
    local demand prefetch
    demand=$(sum_field 'lazy dump level fetched' demand_bytes "$((from + 1))")
    prefetch=$(sum_field 'lazy dump level fetched' prefetch_bytes "$((from + 1))")
    snapshot "$K" S3b; S3B=$SNAP
    stop_node

    jq -cn --arg mode "$MODE" --arg s3 "$S3" --arg s3b "$S3B" --arg repo "$REPO" \
        --argjson mib "$MIB" --argjson delay "$DELAY_MS" --argjson ready_ms "$ready_ms" \
        --argjson images "${images:-0}" --argjson lazy_ready "${lazy_ready:-0}" \
        --argjson unpacked "${unpacked:-0}" --arg first "$first" --argjson first_wall "$first_wall" \
        --arg second "$second" --argjson second_wall "$second_wall" \
        --argjson demand "${demand:-0}" --argjson prefetch "${prefetch:-0}" \
        --argjson hot_pages "${hot_pages:-0}" \
        '{mode:$mode, mib:$mib, delay_ms:$delay, s3:$s3, s3b:$s3b, repository:$repo,
          s3_hot_pages:$hot_pages, ready_ms:$ready_ms,
          ready_bytes:($images + $lazy_ready), unpacked_bytes:$unpacked,
          first_step:$first, first_step_wall_ms:$first_wall,
          second_step:$second, second_step_wall_ms:$second_wall,
          demand_bytes:$demand, prefetch_bytes:$prefetch}' >> "$OUT/results.jsonl"
    cp "$ISO/$MODE/a/server.log" "$OUT/$MODE-a.log" 2>/dev/null
    cp "$ISO/$MODE/b/server.log" "$OUT/$MODE-b.log" 2>/dev/null
}

for mode in $MODES; do
    run_mode "$mode"
done
echo "hotset: $FAILURES check(s) failed; results in $OUT/results.jsonl"
[ "$FAILURES" = 0 ]
