#!/usr/bin/env bash
set -uo pipefail
ulimit -c 0
here=/src/scripts/bench/8h/retest-1614
source "$here/common.sh"
out=${1:?}
mode=${2:?}
suite=${3:?}
case "$out" in /state/bench/8h-2026-12-02-r1614/X/lazy-b[1-4]-d[04]|/state/bench/8h-2026-12-02-r1614/X/small-lazy-b[1-4]-d4|/state/bench/8h-2026-12-02-r1614/X/debug-lazy-b[1-4]-plain-d4|/state/bench/8h-2026-12-02-r1614/X/debug-lazy-b[1-4]-gdb-d4|/state/bench/8h-*/B/*|/state/bench/8h-*/F/lazy|/state/bench/8h-*/F/lazy-small|/state/bench/8h-*/F/lazy-old) ;; *) exit 2;; esac
case "$suite" in
    c1|c2|c4) rel=$suite/smoke.sh ;;
    c3-*) rel=c3/${suite#c3-}.sh ;;
    review) rel=review/regressions.sh ;;
    isolation) rel=isolation/isolation.sh ;;
    c6) rel=c6/multinode.sh ;;
    crash) rel=recovery/crash.sh ;;
    snapshot-*) rel=snapshot/snapshot.sh; export SNAP_RUNTIME=${suite##*-};;
    fork-*) rel=fullfork/fork.sh; export FORK_RUNTIME=${suite##*-};;
    pause-*) rel=pause/pause.sh; export PAUSE_RUNTIME=${suite##*-};;
    sharedpages-*) rel=sharedpages/sharedpages.sh; export SHARED_RUNTIME=${suite##*-};;
    multinode-chain-*) rel=sharedpages/multinode-chain.sh; export CHAIN_RUNTIME=${suite##*-};;
    criu) rel=sharedpages/criu.sh ;;
    consistency) rel=fullfork/consistency.sh ;;
    *) exit 2 ;;
esac
case "$mode" in
    userns) export AENV_CONTAINER_USER_NAMESPACE=true AENV_CONTAINER_CRIU_PATH=$BENCH_CRIU ;;
    default) unset AENV_CONTAINER_USER_NAMESPACE AENV_CONTAINER_CRIU_PATH ;;
    *) exit 2 ;;
esac
case "$out" in
    */F/lazy-old) export AENV_CONTAINER_CRIU_PATH=/state/criu-shared/criu.pre0003 CHAIN_CRIU=/state/criu-shared/criu.pre0003 ;;
    */F/lazy|*/F/lazy-small|*/X/debug-lazy-b[1-4]-gdb-d4)
        export LAZY_SYMBOL LAZY_GDB=$here/lazy-trace.gdb
        LAZY_SYMBOL=$(nm /target/debug/server | awk '$3 ~ /^_RNv.*DumpLease15has_lazy_levels$/ {print $3}')
        ;;
esac
for prefix in SNAP FORK SHARED CHAIN; do
    export "${prefix}_TOOLS_VERSION=$BENCH_TOOLS_VERSION" "${prefix}_TOOLS_URL=$BENCH_TOOLS_URL"
done
mkdir -p "$out"
preflight || exit $?
date -Is; uptime; df -h /state
before=$(baseline)
echo "outside before: $before"
work=$(mktemp -d "$out/.work.XXXXXX")
chmod 755 "$work"
mkdir -p "$work"/{home,run,tmp,cli,suite}
cp -a --reflink=auto /state/home/{deps,image-cache} "$work/home/" || exit
original=/src/scripts/tests/container-backend-$rel
copy=$work/suite/${rel##*/}
python3 -B "$here/suite-copy.py" "$original" "$copy" "$out" || exit
export WORK_8H=$work SUITE_OUTPUT_8H=$out GOFLAGS=-buildvcs=false
rm() {
    local arg resolved
    local -a targets=() options=()
    for arg; do
        case "$arg" in
            --) ;;
            -f|-r|-rf|-fr) options+=("$arg") ;;
            -*) echo "unsupported cleanup option: $arg"; return 1 ;;
            *)
                case "$arg" in /tmp/*) arg=$WORK_8H/tmp/${arg#/tmp/};; esac
                resolved=$(realpath -m -- "$arg") || return 1
                : "${resolved:?}"
                case "$resolved" in
                    "$SUITE_OUTPUT_8H"/*) ;;
                    *) echo "refusing cleanup: $resolved"; return 1;;
                esac
                if mountpoint -q -- "$resolved"; then echo "refusing mount cleanup: $resolved"; return 1; fi
                targets+=("$resolved")
                ;;
        esac
    done
    [ "${#targets[@]}" -gt 0 ] || return 0
    if findmnt -rn -o TARGET | awk -v root="$SUITE_OUTPUT_8H" 'index($0,root "/")==1 {print}' |
        awk -v paths="$(printf '%s\n' "${targets[@]}")" '
        BEGIN {split(paths,a,"\n")}
        {for (i in a) if ($0==a[i] || index($0,a[i] "/")==1) hit=1}
        END {exit !hit}'; then
        echo "refusing cleanup beneath a mount"; return 1
    fi
    { printf 'rm --one-file-system '; printf '%q ' "${options[@]}" -- "${targets[@]}"; printf '\n'; } >&2
    for arg in "${targets[@]}"; do
        case "$arg" in
            "$SUITE_OUTPUT_8H"/sharedpages-criu.*)
                [ -d "$arg" ] && [ "${arg%/*}" = "$SUITE_OUTPUT_8H" ] || continue
                mkdir -p "$SUITE_OUTPUT_8H/criu-logs"
                (cd "$arg" && find . -xdev -type f \( -name '*.log' -o -name log \) -size -20M -exec cp --parents -t "$SUITE_OUTPUT_8H/criu-logs" -- {} +) ;;
        esac
    done
    command rm --one-file-system "${options[@]}" -- "${targets[@]}"
}
export -f rm
status=0
unshare --mount --propagation private bash -c '
    source "$1/common.sh"
    script=$2; suite=$3; work=$WORK_8H
    set -e
    case "$suite" in
        sharedpages-*|multinode-chain-*) args=(--isolated "$work");;
        *)
            mount --bind "$work/home" /state/home
            mount --bind "$work/run" /run/yzd-aenv-ct
            mount --bind "$work/tmp" /tmp
            args=()
            ;;
    esac
    export XDG_CONFIG_HOME=$work/cli TMPDIR=/tmp
    set +e
    if [ "$suite" = criu ]; then
        unshare --pid --fork --mount-proc bash "$script" "${args[@]}"
    elif [[ "$SUITE_OUTPUT_8H" = */F/* || "$SUITE_OUTPUT_8H" = */X/* ]]; then
        python3 -B "$1/suite-deadline.py" bash "$script" "${args[@]}"
    else
        bash "$script" "${args[@]}"
    fi
    status=$?
    baseline > "$SUITE_OUTPUT_8H/inside-after.txt"
    exit "$status"
' suite "$here" "$copy" "$suite" || status=$?
after=$(baseline)
echo "outside after: $after"
date -Is; uptime
printf '%s\n' "$status" > "$out/exit-status"
if [ "$before" != "$after" ]; then echo "STOP: baseline changed, kept $work"; exit 125; fi
# Preserve diagnostics before reclaiming the private filesystem.
mkdir -p "$out/diagnostics"
(cd "$work" && find . -xdev -type f \( -name '*.log' -o -name 'log' \) -size -20M -exec cp --parents -t "$out/diagnostics" -- {} +)
safe_remove_dir "$work" || exit 125
exit "$status"
