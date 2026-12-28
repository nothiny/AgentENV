#!/bin/bash
# Isolation of container sandboxes, checked from inside and from the host.
#
#   1. The sandbox runs in its own user namespace (container.user_namespace):
#      its uid_map is not the identity, its init is a host id from its own
#      range, and two sandboxes get different ranges.
#   2. Files it writes as root are stored as uid 0 on its rootfs (idmapped),
#      and setuid/chown inside work.
#   3. The seccomp filter and capability set refuse io_uring, rare socket
#      families (AF_ALG, AF_VSOCK, AF_TIPC), mknod, mount and unshare; the
#      usual socket families work.
#   4. The network works (envd answers; the default route is the slot's).
#   5. container.io_write_bps caps what it writes to its rootfs.
#   6. container.dump_share_label: launches of one snapshot map the same
#      dump files only when their tenant is the same.
#   7. container.trusted_label and isolation: unlabelled sandboxes are
#      refused from the container backend, and isolation must agree with the
#      backend.
#   8. Deleting the sandboxes leaves no mount, idmapped clone or container.
#
# ISO_USERNS=false runs the seccomp and capability checks without a user
# namespace. ISO_APPARMOR=aenv-container also runs the sandboxes under that
# AppArmor profile (load config/apparmor/aenv-container on the host first)
# and checks they are confined by it. Needs a debug build and cc. Run as root inside the dev
# container:
#   docker exec -u 0 aenv-ct-dev bash /src/scripts/tests/container-backend-isolation/isolation.sh
set -uo pipefail

BASE=/src/scripts/tests/container-backend-c0/c0.toml
SERVER=/target/debug/server
AENV=/target/debug/aenv
PORT=18000
API=http://127.0.0.1:$PORT
IMAGE=${ISO_IMAGE:-docker.io/library/ubuntu:22.04}
USERNS=${ISO_USERNS:-true}
APPARMOR=${ISO_APPARMOR:-}
USERNS_BASE=268435456
IO_WRITE_BPS=$((20 * 1024 * 1024))
TRUSTED='"metadata":{"trusted":"true"}'
CGROUPS=/sys/fs/cgroup/aenv-container
CRIU=${ISO_CRIU:-/state/criu-shared/criu}
LOG=/state/isolation-server.log
RUNTIME_ROOT="${AENV_RUNTIME_PATH:-/run/aenv-ct}/container/runtime"
WORK=$AENV_HOME_PATH/container/sandboxes
HERE=$(cd "$(dirname "$0")" && pwd)
PROBE=/tmp/aenv-isolation-probe
FAILURES=0
SERVER_PID=

pass() { echo "PASS  $*"; }
fail() { echo "FAIL  $*"; FAILURES=$((FAILURES + 1)); }
check() { local label=$1; shift; if "$@"; then pass "$label"; else fail "$label"; fi; }

start_server() {
    sed 's/^enabled_backends = .*/enabled_backends = ["container"]/' "$BASE" > /tmp/isolation.toml
    printf '\n[container]\nruntime = "runc"\nuser_namespace = %s\nuserns_base = %d\ncriu_path = "%s"\n' \
        "$USERNS" "$USERNS_BASE" "$CRIU" >> /tmp/isolation.toml
    printf 'shared_pages = true\nio_write_bps = %d\ndump_share_label = "tenant"\ntrusted_label = "trusted"\n' \
        "$IO_WRITE_BPS" >> /tmp/isolation.toml
    [ -n "$APPARMOR" ] && printf 'apparmor_profile = "%s"\n' "$APPARMOR" >> /tmp/isolation.toml
    mkdir -p "${AENV_RUNTIME_PATH:-/run/aenv-ct}"
    AENV_CONFIG_PATH=/tmp/isolation.toml API_ADDR=127.0.0.1:$PORT "$SERVER" >> "$LOG" 2>&1 &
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
in_box() { "$AENV" exec "$1" -- sh -c "$2" 2>&1; }
create() { # -> ID
    call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"backend\":\"container\",\"timeout\":600,$TRUSTED}"
    ID=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
}
launch() { # tenant -> ID
    call POST /sandboxes "{\"templateID\":\"$SNAP\",\"timeout\":600,\"metadata\":{\"trusted\":\"true\",\"tenant\":\"$1\"}}"
    ID=$(jq -r '.sandboxID // empty' <<<"$BODY_OUT")
}
# The inode of the dump file a sandbox's memory hog maps its memory from.
hog_mapping() {
    local pid
    for pid in $(cat "$CGROUPS/aenv-$1/cgroup.procs" 2>/dev/null); do
        tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null | grep -q 'probe hog' || continue
        awk '/pages-[0-9]+\.img/ {print $4 ":" $5; exit}' "/proc/$pid/maps"
        return
    done
}
reason() { jq -r '.reason // empty' <<<"$BODY_OUT"; }
init_pid() { runc --root "$RUNTIME_ROOT" state "aenv-$1" 2>/dev/null | jq -r .pid; }
host_uid() { awk '/^Uid:/ {print $2}' "/proc/$(init_pid "$1")/status"; }
probe() { # id name -> its result ("ok" or "errno=N")
    grep "^$2 " <<<"$(eval "echo \"\$PROBE_$1\"")" | cut -d' ' -f2
}
sandbox_mounts() { grep -c "/container/sandboxes/" /proc/self/mountinfo; }
runtime_containers() { runc --root "$RUNTIME_ROOT" list -q 2>/dev/null | grep -c '^aenv-'; }

cc -static -O2 -o "$PROBE" "$HERE/probe.c" || { echo "cannot build the probe"; exit 1; }
: > "$LOG"
start_server
MOUNTS_BEFORE=$(sandbox_mounts)

create; A=$ID
check "create sandbox A" test "$STATUS" = 201 -a -n "$A"
create; B=$ID
check "create sandbox B" test "$STATUS" = 201 -a -n "$B"

# --- 1. user namespace -------------------------------------------------------
MAP_A=$(in_box "$A" 'cat /proc/self/uid_map' | tr -s ' ' | sed 's/^ //')
UID_A=$(host_uid "$A")
UID_B=$(host_uid "$B")
if [ "$USERNS" = true ]; then
    check "A's uid_map maps root to its range ($MAP_A)" test "${MAP_A%% *}" = 0 -a "$(cut -d' ' -f2 <<<"$MAP_A")" = "$UID_A"
    check "A's init is an unprivileged host id ($UID_A)" test "$UID_A" -ge "$USERNS_BASE"
    check "B has its own range ($UID_B, not $UID_A)" test "$UID_B" -ge "$USERNS_BASE" -a "$UID_B" != "$UID_A"
    check "A's root is uid 0 inside" test "$(in_box "$A" 'id -u')" = 0
else
    check "without a user namespace the init is host root" test "$UID_A" = 0
fi

if [ -n "$APPARMOR" ]; then
    check "A's init runs under $APPARMOR" \
        test "$(cat "/proc/$(init_pid "$A")/attr/current" 2>/dev/null)" = "$APPARMOR (enforce)"
    check "a process A starts is confined too" \
        test "$(in_box "$A" 'cat /proc/self/attr/current')" = "$APPARMOR (enforce)"
fi

# --- 2. files and ids ----------------------------------------------------------
in_box "$A" 'echo hi > /root/iso-file && useradd -M -s /bin/sh isouser && touch /tmp/iso-owned && chown isouser /tmp/iso-owned' >/dev/null
check "a file A writes as root is stored as uid 0" \
    test "$(stat -c %u "$WORK/$A/rootfs/root/iso-file" 2>/dev/null)" = 0
ISOUSER=$(in_box "$A" 'id -u isouser')
numeric() { [[ $1 =~ ^[0-9]+$ ]]; }
check "chown to a new user inside is stored as that uid ($ISOUSER)" \
    eval 'numeric "$ISOUSER" && test "$(stat -c %u "$WORK/$A/rootfs/tmp/iso-owned" 2>/dev/null)" = "$ISOUSER"'
check "su to that user works inside" \
    eval 'numeric "$ISOUSER" && test "$(in_box "$A" "su -s /bin/sh isouser -c \"id -u\"")" = "$ISOUSER"'


# --- 3. seccomp and capabilities -------------------------------------------------
"$AENV" upload "$A" "$PROBE" /tmp/probe >/dev/null 2>&1
PROBE_A=$(in_box "$A" 'chmod +x /tmp/probe && /tmp/probe')
echo "$PROBE_A" | sed 's/^/      /'
check "io_uring is reported missing" test "$(probe A io_uring_setup)" = errno=38
for family in alg vsock tipc; do
    check "AF_${family^^} is refused" test "$(probe A socket_$family)" = errno=97
done
for family in inet inet6 unix netlink; do
    check "AF_${family^^} works" test "$(probe A socket_$family)" = ok
done
check "mknod is refused" test "$(probe A mknod)" = errno=1
check "mount is refused" test "$(probe A mount)" = errno=1
check "unshare(CLONE_NEWUSER) is refused" test "$(probe A unshare_user)" = errno=1
check "setuid inside works" test "$(probe A setuid_nobody)" = ok

# --- 4. network ------------------------------------------------------------------
check "A has a default route via eth0" \
    test "$(in_box "$A" 'awk "\$2 == \"00000000\" {print \$1}" /proc/net/route')" = eth0
check "A and B answer exec (envd over the slot)" test "$(in_box "$B" 'echo up')" = up

# --- 5. io limits -----------------------------------------------------------------
check "A's cgroup caps writes to its rootfs" \
    grep -q "wbps=$IO_WRITE_BPS" "$CGROUPS/aenv-$A/io.max"
io_wbytes() {
    awk '{for (i = 2; i <= NF; i++) if ($i ~ /^wbytes=/) {sub(/^wbytes=/, "", $i); s += $i}} END {print s + 0}' \
        "$CGROUPS/aenv-$A/io.stat" 2>/dev/null
}
WBYTES_BEFORE=$(io_wbytes)
START=$(date +%s%N)
DD_OUT=$(in_box "$A" 'dd if=/dev/zero of=/root/io-test bs=1M count=60 oflag=direct && rm -f /root/io-test')
DD_RC=$?
IO_MS=$((($(date +%s%N) - START) / 1000000))
WBYTES_DELTA=$(( $(io_wbytes) - WBYTES_BEFORE ))
[ "$DD_RC" = 0 ] || echo "      dd failed (rc=$DD_RC): $DD_OUT"
check "direct write of 60 MiB succeeds and charges io.stat (${WBYTES_DELTA} bytes)" \
    test "$DD_RC" = 0 -a "$WBYTES_DELTA" -ge $((60 * 1024 * 1024))
check "writing 60 MiB direct takes at least 2.5 s at 20 MiB/s (${IO_MS} ms)" test "$IO_MS" -ge 2500

# --- 6. dump sharing by tenant --------------------------------------------------------
in_box "$A" 'nohup /tmp/probe hog 64 >/dev/null 2>&1 &' >/dev/null
sleep 1
call POST "/sandboxes/$A/snapshots" "{\"name\":\"iso-$$\"}"
SNAP=$(jq -r '.snapshotID // empty' <<<"$BODY_OUT")
check "snapshot A (with a 64 MiB hog)" test -n "$SNAP"
launch a; T1=$ID
launch b; T2=$ID
launch a; T3=$ID
check "three launches of it, tenants a, b, a" test -n "$T1" -a -n "$T2" -a -n "$T3"
M1=$(hog_mapping "$T1") M2=$(hog_mapping "$T2") M3=$(hog_mapping "$T3")
echo "      mapped dump files (dev:inode): a=$M1 b=$M2 a=$M3"
check "launches of one tenant map the same dump file" test -n "$M1" -a "$M1" = "$M3"
check "another tenant maps its own copy" test -n "$M2" -a "$M2" != "$M1"

# --- 7. admission and isolation -------------------------------------------------------
call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"backend\":\"container\"}"
check "an unlabelled cold start is refused from the container backend" test "$STATUS" = 400 -a "$(reason)" = container_not_admitted
call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"isolation\":\"container\",\"metadata\":{\"trusted\":\"false\"}}"
check "isolation container without the label is refused too" test "$STATUS" = 400 -a "$(reason)" = container_not_admitted
call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"backend\":\"container\",\"isolation\":\"vm\",$TRUSTED}"
check "isolation vm with backend container conflicts" test "$STATUS" = 400 -a "$(reason)" = isolation_conflict
call POST /sandboxes-cold "{\"image\":\"$IMAGE\",\"isolation\":\"vm\",$TRUSTED}"
check "isolation vm on a container-only node is not enabled" test "$STATUS" = 400 -a "$(reason)" = backend_not_enabled
call POST /sandboxes "{\"templateID\":\"$SNAP\",\"timeout\":600}"
check "an unlabelled launch of a container snapshot is refused" test "$STATUS" = 400 -a "$(reason)" = container_not_admitted
call POST /sandboxes "{\"templateID\":\"$SNAP\",\"isolation\":\"vm\",$TRUSTED}"
check "isolation vm for a container snapshot conflicts" test "$STATUS" = 400 -a "$(reason)" = isolation_conflict

# --- 8. cleanup ------------------------------------------------------------------
for id in "$T1" "$T2" "$T3"; do
    [ -n "$id" ] && call DELETE "/sandboxes/$id"
done
[ -n "$SNAP" ] && call DELETE "/snapshots/$SNAP"
for id in "$A" "$B"; do
    call DELETE "/sandboxes/$id"
    check "delete $id" test "$STATUS" = 204
done
sleep 1
check "no sandbox mounts left (idmapped clones included)" test "$(sandbox_mounts)" = "$MOUNTS_BEFORE"
check "no runtime container left" test "$(runtime_containers)" = 0
stop_server
rm -f "$PROBE"

echo
if [ "$FAILURES" -eq 0 ]; then echo "Isolation: all checks passed"; else echo "Isolation: $FAILURES check(s) failed"; exit 1; fi
