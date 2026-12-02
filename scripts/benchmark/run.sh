#!/usr/bin/env bash
# Runs ROUNDS rounds of an experiment for each profile, every round with its
# own server state, and checks the node is back to its baseline after each.
#
#   run.sh OUT EXP PROFILE[,PROFILE...] ROUNDS [-- bench.py options]
#   run.sh /state/bench/2026-11-28/E3 E3 FC,CT-runc,CT-share 3 -- --mib 1024
#
# Run as root inside yzd-aenv-ct-dev after building the workspace (server,
# CLI, ublk daemon). Data goes to OUT/<profile>/r<round>/. A round that leaves
# mounts, containers, netns or ublk devices behind keeps its state directory
# and stops the run (exit 125).
#
# Environment:
#   BENCH_TOOLS_VERSION, BENCH_TOOLS_URL  tools image override (as the smoke tests)
#   BENCH_CRIU                            patched CRIU (default /state/criu-shared/criu)
#   BENCH_COLD_IMAGES=1                   start each round with an empty image cache
#   BENCH_WORK_ROOT                       optional guarded scratch root under /state/bench/evo-*
#   REGCTL_CONFIG                         passed through to the server
set -euo pipefail

usage() { sed -n '2,8p' "$0" >&2; exit 2; }
[ "$#" -ge 4 ] || usage
out=$(realpath -m -- "$1"); exp=$2; profiles=$3; rounds=$4; shift 4
[ "${1:-}" = -- ] && shift
case "$out" in /state/bench/*) ;; *) echo "OUT must be under /state/bench" >&2; exit 2 ;; esac
[ "$EUID" = 0 ] || { echo "run as root" >&2; exit 2; }
[ -f /.dockerenv ] && [ -f /src/Cargo.toml ] && [ -d /state ] || { echo "run inside yzd-aenv-ct-dev" >&2; exit 2; }
HERE=$(cd "$(dirname "$0")" && pwd)
STATE_HOME=${AENV_HOME_PATH:-/state/home}
RUNTIME=${AENV_RUNTIME_PATH:-/run/yzd-aenv-ct}

idle() {
    ! pgrep -f '(^|/)target/debug/(server|uvm-ublk-daemon)( |$)' >/dev/null &&
        [ -z "$(ss -H -ltn 'sport = :18000')" ]
}
ublk() { find /dev -maxdepth 1 -name 'ublk*' -printf '%f\n' | sort; }

mkdir -p "$out"
exec 9>"$out/.lock"
flock -n 9 || { echo "another run uses $out" >&2; exit 2; }

IFS=, read -ra list <<<"$profiles"
for profile in "${list[@]}"; do
    for round in $(seq 1 "$rounds"); do
        dir=$out/$profile/r$round
        if [ -f "$dir/samples.jsonl" ]; then echo "skip $dir (exists)"; continue; fi
        idle || { echo "a server is running or port 18000 is taken" >&2; exit 2; }
        mkdir -p "$dir"
        work_root=$out
        if [ -n "${BENCH_WORK_ROOT:-}" ]; then
            work_root=$(realpath -e -- "$BENCH_WORK_ROOT")
            case "$work_root" in /state/bench/evo-*/*) ;; *) exit 2;; esac
        fi
        work=$(mktemp -d "$work_root/.work.XXXXXX")
        mkdir -p "$work"/{home,run,tmp,config}
        cp -a --reflink=auto "$STATE_HOME/deps" "$work/home/"
        [ "${BENCH_COLD_IMAGES:-0}" = 1 ] || cp -a --reflink=auto "$STATE_HOME/image-cache" "$work/home/"
        ublk > "$dir/ublk-before.txt"
        echo "=== $exp $profile round $round -> $dir ($(uptime))"
        status=0
        unshare --mount --propagation private bash -euc '
            work=$1 home=$2 runtime=$3; shift 3
            mount --bind "$work/home" "$home"
            mount --bind "$work/run" "$runtime"
            mount --bind "$work/tmp" /tmp
            export AENV_HOME_PATH=$home AENV_RUNTIME_PATH=$runtime XDG_CONFIG_HOME=$work/config TMPDIR=/tmp
            status=0
            python3 -B "$@" || status=$?
            left=$(grep -c /container/sandboxes/ /proc/self/mountinfo || true)
            oci=""
            if [ -d "$runtime/container/runtime" ]; then
                oci=$(runc --root "$runtime/container/runtime" list -q 2>/dev/null; crun --root "$runtime/container/runtime" list -q 2>/dev/null || true)
            fi
            netns=$(find "$runtime/netns" -mindepth 1 -maxdepth 1 2>/dev/null | head -5)
            echo "after: sandbox_mounts=$left oci=[$oci] netns=[$netns]"
            [ "$left" = 0 ] && [ -z "$oci" ] && [ -z "$netns" ] || exit 125
            exit "$status"
        ' bench "$work" "$STATE_HOME" "$RUNTIME" "$HERE/bench.py" --out "$dir" --exp "$exp" \
            --profile "$profile" --round "$round" "$@" || status=$?
        for _ in $(seq 1 40); do ublk > "$dir/ublk-after.txt"; cmp -s "$dir/ublk-before.txt" "$dir/ublk-after.txt" && break; sleep 0.5; done
        echo "$status" > "$dir/exit-status"
        if [ "$status" != 125 ] && idle && cmp -s "$dir/ublk-before.txt" "$dir/ublk-after.txt"; then
            if [ -n "${BENCH_WORK_ROOT:-}" ]; then
                : "${work:?}"
                case "$work" in /state/bench/evo-*/*/.work.*) ;; *) exit 1;; esac
                if mountpoint -q -- "$work"; then exit 1; fi
                echo "rm -rf --one-file-system -- $work"
            fi
            rm -rf --one-file-system -- "$work"
        else
            echo "round left state behind; kept in $work" >&2
            exit 125
        fi
    done
done
