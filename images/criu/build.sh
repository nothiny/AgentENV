#!/bin/bash
# Builds AgentENV's CRIU 4.3.1 fork (nothiny/criu, branch agentenv) in a
# throwaway Debian container, so nothing is installed on the host or in the
# dev container.
#
#   images/criu/build.sh OUT_DIR
#
# leaves OUT_DIR/criu, linked against the same Debian trixie libraries as
# its packaged criu. Large intermediate files go to OUT_DIR/build.
set -euo pipefail

REPO=${CRIU_REPO:-https://github.com/nothiny/criu.git}
REF=${CRIU_VERSION:-agentenv}
IMAGE=${CRIU_BUILD_IMAGE:-debian:trixie}
OUT=${1:?usage: build.sh OUT_DIR}
mkdir -p "$OUT/build"
OUT=$(cd "$OUT" && pwd)

if [ ! -d "$OUT/build/criu/.git" ]; then
    rm -rf "$OUT/build/criu"
    git clone -q --depth 1 --branch "$REF" "$REPO" "$OUT/build/criu"
else
    git -C "$OUT/build/criu" remote set-url origin "$REPO"
    git -C "$OUT/build/criu" fetch -q --depth 1 origin "$REF"
    git -C "$OUT/build/criu" checkout -q --detach FETCH_HEAD
    git -C "$OUT/build/criu" clean -fdx -q
fi

docker run --rm -e OWNER="$(id -u)" -e GROUP="$(id -g)" \
    -v "$OUT/build/criu:/criu" -w /criu "$IMAGE" bash -c '
    set -e
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
        build-essential git pkg-config python3 python3-protobuf protobuf-compiler \
        protobuf-c-compiler libprotobuf-dev libprotobuf-c-dev libcap-dev \
        libnl-3-dev libnet1-dev libbsd-dev libnftables-dev libgnutls28-dev \
        uuid-dev >/dev/null
    setpriv --reuid="$OWNER" --regid="$GROUP" --clear-groups \
        make -j"$(nproc)" criu >/dev/null
'
cp "$OUT/build/criu/criu/criu" "$OUT/criu"
# It runs where the packaged criu does (the dev container), not on the host.
echo "built $OUT/criu ($(git -C "$OUT/build/criu" rev-parse --short HEAD))"
