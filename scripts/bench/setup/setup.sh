#!/bin/bash
# Sets up a machine for the container-backend experiments, the way yzd_106
# is set up: a dev container named yzd-aenv-ct-dev, not privileged, with
# /src, /state, /target and /cargo bound in, so every bench script and test
# prompt runs unchanged (paper/prompts/M0-new-machine-setup.md, scripted).
#
#   SRC=... DATA=... bash scripts/bench/setup/setup.sh STEP...
#
# Steps, each safe to run again (it skips what is already there):
#   check      print the host facts the experiments depend on; changes nothing
#   container  start the dev container (the image must be loaded, see IMAGE)
#   deps       copy the server's dependencies from DEPS_FROM
#   criu       build CRIU with images/criu/patches into DATA/state/criu-shared
#   build      cargo build --release server and aenv, as developer
#   smoke      image warm-up and the M0 smoke runs; prints a pass/fail table
#   manifest   write DATA/state/machine.json
#   all        container deps criu build smoke manifest
#
# Environment:
#   SRC         the checkout (default: this script's repository)
#   DATA        where target, cargo and state live (required for most steps)
#   C           container name (yzd-aenv-ct-dev)
#   IMAGE       dev image (yzd-aenv-ct-dev:np; load it with docker load first)
#   UBLK_MAJOR  ublk-char major (default: read from /proc/devices)
#   DEV_UID, DEV_GID   the image's developer user (1052, 1058)
#   DEPS_FROM   rsync source of state/ (e.g. yzd_106:/var/tmp/i_yinzida/aenv-ct/state)
#
# It never changes sysctls, kernel modules or the CPU governor: check prints
# what to change and the commands, for you to run.
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
SRC=${SRC:-$(cd "$HERE/../../.." && pwd)}
C=${C:-yzd-aenv-ct-dev}
IMAGE=${IMAGE:-yzd-aenv-ct-dev:np}
DEV_UID=${DEV_UID:-1052}
DEV_GID=${DEV_GID:-1058}

need_data() { [ -n "${DATA:-}" ] || { echo "set DATA (where target, cargo and state go)" >&2; exit 2; }; }
running() { [ "$(docker inspect -f '{{.State.Running}}' "$C" 2>/dev/null)" = true ]; }
say() { printf '%-28s %s\n' "$1" "$2"; }

step_check() {
    echo "== host"
    say kernel "$(uname -r)"
    say cpus "$(nproc)"
    say memory "$(free -g | awk '/^Mem:/ {print $2 " GiB, available " $7 " GiB"}')"
    say cgroup "$(stat -fc %T /sys/fs/cgroup) (needs cgroup2fs)"
    for dev in /dev/kvm /dev/fuse /dev/net/tun /dev/ublk-control; do
        if [ -e "$dev" ]; then say "$dev" present; else say "$dev" "MISSING"; fi
    done
    say "ublk-char major" "$(awk '$2 == "ublk-char" {print $1}' /proc/devices)"
    say "loaded modules" "$(lsmod | awk 'NR > 1 && $1 ~ /^(ublk_drv|fuse|kvm|kvm_intel|kvm_amd|tun)$/ {printf "%s ", $1}')"
    say unprivileged_userfaultfd "$(cat /proc/sys/vm/unprivileged_userfaultfd)"
    say "cpu governor" "$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo n/a)"
    say docker "$(docker version --format '{{.Server.Version}}' 2>/dev/null || echo MISSING)"
    say perf "$(command -v perf || echo 'missing (V3 profiling needs it)')"
    say "dev image $IMAGE" "$(docker image inspect -f '{{.Id}}' "$IMAGE" 2>/dev/null || echo 'not loaded')"
    say "container $C" "$(running && echo running || echo 'not running')"
    if [ -n "${DATA:-}" ]; then
        say DATA "$DATA ($(df -h "$DATA" 2>/dev/null | awk 'NR == 2 {print $4 " free"}'))"
        for f in state/home/deps state/criu-spike/regctl.json state/aenv-ct-root-setup.sh state/criu-shared/criu; do
            if [ -e "$DATA/$f" ]; then say "$f" present; else say "$f" MISSING; fi
        done
    fi
    say SRC "$SRC ($(git -C "$SRC" rev-parse --abbrev-ref HEAD 2>/dev/null) $(git -C "$SRC" rev-parse --short HEAD 2>/dev/null))"
    echo
    echo "If anything is missing (run these yourself; this script changes nothing on the host):"
    echo "  sudo modprobe ublk_drv fuse tun"
    echo "  sudo apt-get install -y linux-tools-\$(uname -r) linux-tools-common   # perf"
    echo "  docker load: zstd -dc yzd-aenv-ct-dev-np.tar.zst | docker load"
}

step_container() {
    need_data
    if running; then echo "container $C is running"; return; fi
    docker image inspect "$IMAGE" >/dev/null 2>&1 || { echo "load $IMAGE first (docker load)" >&2; exit 1; }
    local major=${UBLK_MAJOR:-$(awk '$2 == "ublk-char" {print $1}' /proc/devices)}
    [ -n "$major" ] || { echo "no ublk-char in /proc/devices: modprobe ublk_drv, or set UBLK_MAJOR" >&2; exit 1; }
    mkdir -p "$DATA"/{target,cargo,state}
    for d in "$DATA" "$DATA/target" "$DATA/cargo" "$DATA/state" "$SRC"; do
        [ "$(stat -c %u "$d")" = "$DEV_UID" ] || echo "warning: $d is not owned by uid $DEV_UID (sudo chown -R $DEV_UID:$DEV_GID $d)"
    done
    docker run -d --name "$C" --init --user "$DEV_UID:$DEV_GID" --cgroupns private \
        --cap-add SYS_ADMIN --cap-add NET_ADMIN --cap-add SYS_PTRACE \
        --cap-add CHECKPOINT_RESTORE --cap-add SYS_RESOURCE --cap-add IPC_LOCK \
        --cap-add SYS_NICE --cap-add DAC_READ_SEARCH \
        --security-opt seccomp=unconfined --security-opt apparmor=unconfined \
        --security-opt systempaths=unconfined --security-opt label=disable \
        --device-cgroup-rule 'c 10:262 rwm' --device-cgroup-rule "c $major:* rwm" \
        --device-cgroup-rule 'b 259:* rwm' --device-cgroup-rule 'c 10:229 rwm' \
        --device-cgroup-rule 'c 10:232 rwm' --device-cgroup-rule 'c 10:200 rwm' \
        --device-cgroup-rule 'c 10:257 rwm' \
        -v /dev:/dev:ro --tmpfs /dev/shm:rw,nosuid,nodev,size=64m \
        -v "$SRC":/src -v "$DATA/target":/target -v "$DATA/cargo":/cargo -v "$DATA/state":/state \
        -e HOME=/home/developer -e AENV_HOME_PATH=/state/home -e AENV_RUNTIME_PATH=/run/yzd-aenv-ct \
        "$IMAGE" sleep infinity
}

step_deps() {
    need_data
    if [ -d "$DATA/state/home/deps/firecracker" ] && [ -f "$DATA/state/criu-spike/regctl.json" ] &&
        [ -f "$DATA/state/aenv-ct-root-setup.sh" ]; then
        echo "deps are there"
        return
    fi
    [ -n "${DEPS_FROM:-}" ] || { echo "set DEPS_FROM (rsync source of yzd_106's state/)" >&2; exit 2; }
    mkdir -p "$DATA/state/home" "$DATA/state/criu-spike"
    rsync -a "$DEPS_FROM/home/deps/" "$DATA/state/home/deps/"
    rsync -a "$DEPS_FROM/criu-spike/regctl.json" "$DATA/state/criu-spike/"   # registry config: keep it out of documents
    rsync -a "$DEPS_FROM/aenv-ct-root-setup.sh" "$DATA/state/"
    du -sh "$DATA/state/home/deps"
}

step_criu() {
    need_data
    if [ -x "$DATA/state/criu-shared/criu" ]; then
        echo "CRIU is there: $(sha256sum "$DATA/state/criu-shared/criu" | cut -c1-16) (delete it to rebuild)"
        return
    fi
    bash "$SRC/images/criu/build.sh" "$DATA/state/criu-shared" || exit 1
    sha256sum "$DATA/state/criu-shared/criu"
}

step_build() {
    running || { echo "start the container first (setup.sh container)" >&2; exit 1; }
    docker exec -u 0 "$C" bash /state/aenv-ct-root-setup.sh || exit 1
    docker exec -u developer "$C" bash -c 'cd /src && cargo build --release -p agentenv --bin server && cargo build --release --bin aenv' || exit 1
    docker exec "$C" ls -l /target/release/server /target/release/aenv
    [ "$(docker exec "$C" grep -c -a dump_lazy_hotset /target/release/server)" -ge 1 ] ||
        { echo "the server lacks dump_lazy_hotset: is SRC on the atc branch?" >&2; exit 1; }
}

step_smoke() {
    running || { echo "start the container first" >&2; exit 1; }
    docker exec -u 0 "$C" bash /state/aenv-ct-root-setup.sh >/dev/null || exit 1
    local b=(docker exec -u 0 -e HOME=/root -e REGCTL_CONFIG=/state/criu-spike/regctl.json
             -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv "$C" bash -c)
    local img
    for img in docker.io/library/ubuntu:22.04 docker.io/library/python:3.12 docker.io/library/golang:1.22; do
        "${b[@]}" "ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/week1/warm E0 CT-share-u 1 -- --image $img" | tail -2
    done
    "${b[@]}" 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/m0/E1 E1 CT-share-u,CT-runc-u,FC 1 -- --samples 10' | tail -3
    "${b[@]}" 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/m0/E3 E3 CT-share-u,CT-runc-u,FC 1 -- --mib 256 --levels 1,8' | tail -3
    "${b[@]}" 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/m0/E4 E4 CT-share-u,FC 1 -- --mib 256 --levels 1,4' | tail -3
    "${b[@]}" 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/m0/E5 E5 CT-share-u 1 -- --mib 256 --samples 5' | tail -3
    "${b[@]}" 'ulimit -c 0; bash /src/scripts/benchmark/run.sh /state/bench/m0/E18 E18 CT-share-u 1 -- --mib 128 --samples 2' | tail -3
    docker exec -u 0 -e AENV_CONTAINER_USER_NAMESPACE=true -e HOT_MIB=256 "$C" \
        bash -c 'ulimit -c 0; bash /src/scripts/bench/hotset/hotset.sh /state/bench/m0/hotset hot' | tail -3
    echo
    echo "== smoke: every round"
    docker exec "$C" bash -c '
        for d in /state/bench/m0/*/*/r* /state/bench/week1/warm/.warm/*/*; do
            [ -d "$d" ] || continue
            s=$(cat "$d/exit-status" 2>/dev/null || echo "?")
            f=$(grep -c "\"ok\": false" "$d/checks.jsonl" 2>/dev/null || echo 0)
            printf "%-60s exit=%s failed_checks=%s\n" "${d#/state/bench/}" "$s" "$f"
        done'
    echo "hotset leaves /state/hotset-iso.* (printed above): delete it once checked"
}

step_manifest() {
    need_data
    running || { echo "start the container first" >&2; exit 1; }
    docker exec -e BENCH_SERVER=/target/release/server -e BENCH_CLI=/target/release/aenv "$C" \
        python3 -B -c '
import json, sys
sys.path.insert(0, "/src/scripts/benchmark")
from aenvbench.record import machine
print(json.dumps(machine(), indent=2))' > "$DATA/state/machine.json.tmp" || exit 1
    python3 - "$DATA/state/machine.json.tmp" "$IMAGE" <<'EOF' > "$DATA/state/machine.json"
import json, subprocess, sys
d = json.load(open(sys.argv[1]))
run = lambda *a: subprocess.run(a, capture_output=True, text=True).stdout.strip()
d["host"] = {"uname": run("uname", "-a"), "lscpu": run("lscpu"), "free": run("free", "-g"),
             "dev_image": run("docker", "image", "inspect", "-f", "{{.Id}}", sys.argv[2])}
print(json.dumps(d, indent=2))
EOF
    rm -f "$DATA/state/machine.json.tmp"
    echo "wrote $DATA/state/machine.json"
}

[ $# -gt 0 ] || { sed -n '2,30p' "$0"; exit 2; }
for s in "$@"; do
    case "$s" in
        check) step_check ;;
        container) step_container ;;
        deps) step_deps ;;
        criu) step_criu ;;
        build) step_build ;;
        smoke) step_smoke ;;
        manifest) step_manifest ;;
        all) for t in container deps criu build smoke manifest; do echo "##### $t"; "step_$t" || exit 1; done ;;
        *) echo "unknown step $s" >&2; exit 2 ;;
    esac
done
