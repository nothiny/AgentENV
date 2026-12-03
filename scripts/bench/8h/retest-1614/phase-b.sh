#!/usr/bin/env bash
set -uo pipefail
ulimit -c 0
export TZ=Asia/Shanghai
base=${1:?}
day=${2:?}
deadline=$(cat "$base/deadline.epoch")
out=$base/B
mkdir -p "$out"
exec > "$out/driver.log" 2>&1
echo "$$" > "$out/host.pid"
while [ ! -f "$base/A/exit-status" ]; do
    (( $(date +%s) < deadline )) || exit 124
    sleep 5
done
date -Is; uptime; df -h /var/tmp
basecheck() { docker exec -u 0 -e HOME=/root yzd-aenv-ct-dev bash -c 'source /src/scripts/bench/8h/retest-1614/common.sh; preflight && baseline'; }
basecheck > "$out/baseline-before.txt" || exit 125
cmp "$base/A/baseline-before.txt" "$out/baseline-before.txt" || exit 125
suites=(c1 c2 c3-network c3-guest c3-drives c4 review c6 isolation crash
        snapshot-runc fork-runc pause-runc sharedpages-runc multinode-chain-runc
        snapshot-crun fork-crun pause-crun sharedpages-crun multinode-chain-crun criu consistency)
printf 'c2b\tSKIP\tsuite bind-mounts and opens /dev/kvm\n' > "$out/skipped.tsv"
final=0
for mode in userns default; do
    for suite in "${suites[@]}"; do
        for attempt in 1 2 3 4; do
            (( $(date +%s) < deadline )) || exit 124
            listeners=$(docker exec -u developer yzd-aenv-ct-dev ss -H -ltn 'sport = :18000') || exit 125
            [ -z "$listeners" ] || { echo "$listeners"; exit 125; }
            rel=B/$mode/$suite/r$attempt
            mkdir -p "$base/$rel"
            status=0
            docker exec -u 0 -e HOME=/root -e DEADLINE="$deadline" yzd-aenv-ct-dev \
                bash /src/scripts/bench/8h/retest-1614/run-suite.sh "/state/bench/8h-$day/$rel" "$mode" "$suite" \
                > "$base/$rel/suite.log" 2>&1 || status=$?
            printf '%s\t%s\t%s\t%s\n' "$mode" "$suite" "$attempt" "$status" | tee -a "$out/status.tsv"
            if [[ "$status" = 125 || "$status" = 124 ]]; then
                date -Is; uptime; echo "$status" > "$out/exit-status"; exit "$status"
            fi
            if [ "$status" = 0 ] && [ "$attempt" = 1 ]; then break; fi
            if [ "$status" != 0 ]; then final=1; fi
        done
    done
done
basecheck > "$out/baseline-after.txt" || exit 125
cmp "$out/baseline-before.txt" "$out/baseline-after.txt" || exit 125
date -Is; uptime; echo "$final" > "$out/exit-status"
