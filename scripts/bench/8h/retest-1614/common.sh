# Shared by the test drivers inside yzd-aenv-ct-dev.
ulimit -c 0
export AENV_8H_RUN=r1614
export TZ=Asia/Shanghai REGCTL_CONFIG=/state/criu-spike/regctl.json
export BENCH_TOOLS_VERSION=0.1.2-dev.3 BENCH_TOOLS_URL='ocidir:///state/tools-oci:{version}'
export BENCH_SERVER=/target/release/server BENCH_CLI=/target/release/aenv BENCH_UBLK=/target/release/uvm-ublk-daemon
export BENCH_CRIU=/state/criu-shared/criu
export BENCH_COMMIT=1363145
baseline() {
    local pids ublk mounts fuse runc crun ips
    pids=$(ps -eo pid=,comm= | awk '$2=="server" {print $1}' | xargs)
    ublk=$(find /dev -maxdepth 1 -name 'ublkb*' -printf '%f\n' | sort | xargs)
    mounts=$(awk '/\/container\/sandboxes\//{n++} END{print n+0}' /proc/self/mountinfo)
    fuse=$(awk '/ - fuse/{n++} END{print n+0}' /proc/self/mountinfo)
    runc=$(command runc --root /run/yzd-aenv-ct/container/runtime list -q 2>/dev/null | awk '/^aenv-/{print}' | xargs)
    crun=$(command crun --root /run/yzd-aenv-ct/container/runtime list -q 2>/dev/null | awk '/^aenv-/{print}' | xargs)
    ips=$(iptables-save | awk '/veth-\+/{n++} END{print n+0}')
    printf 'mounts=%s runc=[%s] crun=[%s] servers=[%s] ublk=[%s] fuse=%s iptables=%s\n' "$mounts" "$runc" "$crun" "$pids" "$ublk" "$fuse" "$ips"
}
preflight() {
    local listeners available
    listeners=$(ss -H -ltn 'sport = :18000') || return 125
    if [ -n "$listeners" ] || ps -eo comm=,args= | awk '
        $1=="server" || $2 ~ /\/server\.pre-nonblock$/ ||
        ($1 ~ /^python([0-9.]*)?$/ && ($0 ~ /scripts\/benchmark\/bench\.py/ ||
         $0 ~ /\/retest-[^ ]+\/deadline_entry\.py/)) {bad=1}
        END {exit !bad}'; then
        echo "STOP: server or benchmark is already running"
        return 125
    fi
    if [ -n "${DEADLINE:-}" ] && [ "$(date +%s)" -ge "$((DEADLINE - 310))" ]; then return 124; fi
    available=$(df -PB1 /state | awk 'NR==2 {print $4}')
    if [ "$available" -lt 53687091200 ]; then echo "STOP: less than 50 GiB available"; return 125; fi
}
safe_remove_dir() {
    local p
    p=$(realpath -e -- "${1:?}") || return 1
    : "${p:?}"
    case "$p" in /state/bench/8h-*/*) ;; *) return 1;; esac
    if findmnt -rn -o TARGET | awk -v p="$p" '$0==p || index($0,p "/")==1 {hit=1} END {exit !hit}'; then
        echo "refusing to remove mounted path $p"
        return 1
    fi
    printf 'rm -rf --one-file-system -- %q\n' "$p"
    command rm -rf --one-file-system -- "$p"
}
