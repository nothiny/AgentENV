#!/bin/bash
# Crash recovery: a server killed with SIGKILL while it runs sandboxes leaves
# nothing behind that the next start does not clean up.
#
# The server runs both backends with the Firecracker warm pool on. Each round
# holds a volume in a container sandbox and runs a Firecracker sandbox, then
# kills the server with SIGKILL and starts it again. After every restart:
#   - it starts without waiting on the previous ublk daemon for long;
#   - the previous run's firecracker processes are gone;
#   - the volume the dead sandbox held can be deleted;
#   - the global iptables rules are not duplicated;
#   - a container sandbox starts.
# After the last round and a clean stop, iptables rules, host veths, ublk
# devices, firecracker processes and firecracker work dirs are back to what
# they were before the first start.
#
# Run as root inside the dev container after building the server, ublk
# daemon and CLI:
#   docker exec yzd-aenv-ct-dev bash /src/scripts/tests/container-backend-recovery/crash.sh
# CRASH_ROUNDS (default 2).
set -uo pipefail

BASE=/src/scripts/tests/container-backend-c0/c0.toml
SERVER=/target/debug/server
PORT=18000
API=http://127.0.0.1:$PORT
IMAGE=${CRASH_IMAGE:-docker.io/library/ubuntu:22.04}
ROUNDS=${CRASH_ROUNDS:-2}
LOG=/state/crash-server.log
WORK=$(mktemp -d /state/crash.XXXXXX)
FC_WORK=$AENV_HOME_PATH/firecracker-work
FAILURES=0
SERVER_PID=

pass() { echo "PASS  $*"; }
fail() { echo "FAIL  $*"; FAILURES=$((FAILURES + 1)); }
check() { local label=$1; shift; if "$@"; then pass "$label"; else fail "$label"; fi; }

if pgrep -f '(^|/)target/debug/server( |$)' >/dev/null || [ -n "$(ss -H -ltn "sport = :$PORT")" ]; then
    echo "a server is running or port $PORT is taken; stop it first" >&2
    exit 2
fi

iptables_rules() { iptables-save 2>/dev/null | grep -c -- '-i veth-+\|-o veth-+'; }
nat_rules() { iptables-save -t nat 2>/dev/null | grep -c -- '-j MASQUERADE'; }
host_veths() { ip -o link 2>/dev/null | grep -c ' veth-[0-9]*@'; }
ublk_devices() { find /dev -maxdepth 1 -name 'ublkb*' | wc -l; }
fc_pids() { for p in $(pgrep -x firecracker); do grep -q "$FC_WORK" "/proc/$p/cmdline" 2>/dev/null && echo "$p"; done | sort; }
fc_work_dirs() { find "$FC_WORK" -mindepth 1 -maxdepth 1 -name 'agentenv-fc-*' 2>/dev/null | wc -l; }

start_server() {
    sed -e 's/^enabled_backends = .*/enabled_backends = ["firecracker", "container"]/' "$BASE" > "$WORK/server.toml"
    echo "=== start $(date +%T)" >> "$LOG"
    local started=$(date +%s)
    AENV_CONFIG_PATH=$WORK/server.toml API_ADDR=127.0.0.1:$PORT NO_COLOR=1 "$SERVER" >> "$LOG" 2>&1 &
    SERVER_PID=$!
    for _ in $(seq 1 480); do
        kill -0 "$SERVER_PID" 2>/dev/null || return 1
        curl -sf -o /dev/null --max-time 1 "$API/health" &&
            ss -H -ltnp "sport = :$PORT" | grep -q "pid=$SERVER_PID," && break
        sleep 0.5
    done
    STARTUP_SECS=$(($(date +%s) - started))
    KEY=$(cat "$AENV_HOME_PATH/secrets/api-key")
}
stop_server() {
    [ -n "$SERVER_PID" ] && kill -TERM "$SERVER_PID" 2>/dev/null && wait "$SERVER_PID" 2>/dev/null
    SERVER_PID=
}
cleanup() {
    stop_server
    rm -rf "$WORK"
}
trap cleanup EXIT

call() {
    local out
    out=$(curl -s --max-time 300 -w '\n%{http_code}' -X "$1" "$API$2" -H "X-API-Key: $KEY" \
        -H 'Content-Type: application/json' ${3:+-d "$3"})
    STATUS=${out##*$'\n'}
    BODY_OUT=${out%$'\n'*}
}

BASE_RULES=$(iptables_rules)
BASE_NAT=$(nat_rules)
BASE_VETHS=$(host_veths)
BASE_UBLK=$(ublk_devices)
BASE_FC=$(fc_pids | grep -c .)
BASE_FC_DIRS=$(fc_work_dirs)
echo "baseline: rules=$BASE_RULES nat=$BASE_NAT veths=$BASE_VETHS ublk=$BASE_UBLK firecracker=$BASE_FC fc-work-dirs=$BASE_FC_DIRS"

: > "$LOG"
start_server || { echo "server did not start; see $LOG"; exit 1; }
RUNNING_RULES=$(iptables_rules)
RUNNING_NAT=$(nat_rules)
for round in $(seq 1 "$ROUNDS"); do
    VOLUME=crash-vol-$$-$round
    call POST /volumes "{\"name\":\"$VOLUME\",\"sizeMB\":256}"
    VOLUME_ID=$(jq -r '.volumeID // empty' <<<"$BODY_OUT")
    check "round $round: create a volume (HTTP $STATUS)" test "$STATUS" = 201 -a -n "$VOLUME_ID"
    call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"backend\":\"container\",\"timeout\":600,\"volumeMounts\":[{\"name\":\"$VOLUME\",\"path\":\"/data\"}]}"
    check "round $round: a container sandbox holds it (HTTP $STATUS)" test "$STATUS" = 201
    call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"backend\":\"firecracker\",\"timeout\":600}"
    check "round $round: a firecracker sandbox runs (HTTP $STATUS)" test "$STATUS" = 201
    OLD_FC=$(fc_pids)
    check "round $round: firecracker processes are up ($(grep -c . <<<"$OLD_FC"))" test -n "$OLD_FC"

    kill -KILL "$SERVER_PID"
    wait "$SERVER_PID" 2>/dev/null
    SERVER_PID=

    start_server || { fail "round $round: the server restarts"; tail -20 "$LOG"; break; }
    pass "round $round: the server restarts after SIGKILL (${STARTUP_SECS}s)"
    check "round $round: no long wait on the previous ublk daemon" test "$STARTUP_SECS" -lt 60
    LEFT=$(comm -12 <(echo "$OLD_FC") <(fc_pids) | grep -c .)
    check "round $round: the killed run's firecracker processes are gone ($LEFT left)" test "$LEFT" = 0
    call DELETE "/volumes/$VOLUME_ID"
    check "round $round: the dead sandbox's volume can be deleted (HTTP $STATUS)" test "$STATUS" = 204
    check "round $round: global iptables rules are not duplicated ($(iptables_rules) vs $RUNNING_RULES)" \
        test "$(iptables_rules)" = "$RUNNING_RULES"
    check "round $round: nat rules are not duplicated ($(nat_rules) vs $RUNNING_NAT)" test "$(nat_rules)" = "$RUNNING_NAT"
    call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"backend\":\"container\",\"timeout\":120}"
    ID=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
    check "round $round: a container sandbox starts after the restart (HTTP $STATUS)" test "$STATUS" = 201
    call DELETE "/sandboxes/$ID"
done

# Only the sandboxes still running: the clean stop deletes or pauses them.
call GET /sandboxes
for id in $(jq -r '(arrays // [])[] | .sandboxID' <<<"$BODY_OUT"); do call DELETE "/sandboxes/$id"; done
stop_server
sleep 2
check "iptables rules back to baseline ($(iptables_rules) vs $BASE_RULES)" test "$(iptables_rules)" = "$BASE_RULES"
check "nat rules back to baseline ($(nat_rules) vs $BASE_NAT)" test "$(nat_rules)" = "$BASE_NAT"
check "host veths back to baseline ($(host_veths) vs $BASE_VETHS)" test "$(host_veths)" = "$BASE_VETHS"
check "ublk devices back to baseline ($(ublk_devices) vs $BASE_UBLK)" test "$(ublk_devices)" -le "$BASE_UBLK"
check "no firecracker processes left ($(fc_pids | grep -c .) vs $BASE_FC)" test "$(fc_pids | grep -c .)" -le "$BASE_FC"
check "no firecracker work dirs left ($(fc_work_dirs) vs $BASE_FC_DIRS)" test "$(fc_work_dirs)" -le "$BASE_FC_DIRS"
if grep -q "still served by pid\|still in use after" "$LOG"; then fail "a start gave up waiting on the previous ublk daemon"; fi

echo
if [ "$FAILURES" -eq 0 ]; then echo "crash recovery: all checks passed"; else echo "crash recovery: $FAILURES check(s) failed; log in $LOG"; exit 1; fi
