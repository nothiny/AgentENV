#!/usr/bin/env bash
set -uo pipefail
ulimit -c 0
export TZ=Asia/Shanghai
out=${1:?output directory}
deadline=${2:?deadline epoch}
container=yzd-aenv-ct-dev
mkdir -p "$out"
exec > "$out/driver.log" 2>&1
printf '%s\n' "$$" > "$out/host.pid"
date -Is; uptime; df -h /var/tmp
status=0
run() {
    local name=$1 rc
    shift
    if (( $(date +%s) >= deadline )); then return 124; fi
    { date -Is; uptime; printf '%q ' "$@"; printf '\n'; } > "$out/$name.start"
    docker exec -u developer "$container" bash -c 'ulimit -c 0; cd /src; exec "$@"' phase-a "$@" > "$out/$name.log" 2>&1
    rc=$?
    { date -Is; uptime; printf 'exit=%s\n' "$rc"; } > "$out/$name.end"
    if ((rc)); then status=1; fi
}
run workspace-build cargo build --workspace
run rustfmt cargo fmt --all --check
run clippy cargo clippy --workspace --all-targets -- -D warnings
run agentenv-lib cargo test --lib -p agentenv -- --test-threads=8
run ublk-lib cargo test -p uvm-ublk-daemon --lib -- --test-threads=8
run go bash -c 'cd /src/services && export GOPATH=/tmp/aenv-8h-go-$(id -u) GOMODCACHE=/cargo/go/pkg/mod && make fmt-check vet test'
run debug-bins cargo build --bins
run release-bins cargo build --release -p agentenv -p aenv -p uvm-ublk-daemon
date -Is; uptime; printf '%s\n' "$status" > "$out/exit-status"
