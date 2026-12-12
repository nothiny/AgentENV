#!/bin/bash
# Builds CRIU with the patches in patches/ in a throwaway Debian container,
# so nothing is installed on the host or in the dev container.
#
#   images/criu/build.sh OUT_DIR
#   CRIU_LINUX_616_COMPAT=1 images/criu/build.sh OUT_DIR
#
# leaves OUT_DIR/criu, linked against the same Debian trixie libraries as
# its packaged criu. Large intermediate files go to OUT_DIR/build.
set -euo pipefail

VERSION=${CRIU_VERSION:-v4.1.1}
IMAGE=${CRIU_BUILD_IMAGE:-debian:trixie}
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${1:?usage: build.sh OUT_DIR}
mkdir -p "$OUT/build"
OUT=$(cd "$OUT" && pwd)

if [ ! -d "$OUT/build/criu" ]; then
    git clone -q --depth 1 --branch "$VERSION" https://github.com/checkpoint-restore/criu.git "$OUT/build/criu"
fi
git -C "$OUT/build/criu" checkout -q -- .
for patch in "$HERE"/patches/*.patch; do
    # A file the patch creates is still there from the last build.
    awk '/^--- \/dev\/null/ { getline; sub(/^\+\+\+ b\//, ""); print }' "$patch" |
        while read -r created; do rm -f -- "$OUT/build/criu/$created"; done
    git -C "$OUT/build/criu" apply "$patch"
done
if [ "${CRIU_LINUX_616_COMPAT:-0}" = 1 ]; then
    git -C "$OUT/build/criu" apply "$HERE/compat/linux-6.16-socket-options.patch"
fi

docker run --rm -e OWNER="$(id -u)" -e GROUP="$(id -g)" \
    -v "$OUT/build/criu:/criu" -w /criu "$IMAGE" bash -c '
    set -e
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
        build-essential pkg-config python3 python3-protobuf protobuf-compiler \
        protobuf-c-compiler libprotobuf-dev libprotobuf-c-dev libcap-dev \
        libnl-3-dev libnet1-dev libbsd-dev libnftables-dev libgnutls28-dev \
        uuid-dev >/dev/null
    setpriv --reuid="$OWNER" --regid="$GROUP" --clear-groups \
        make -j"$(nproc)" criu >/dev/null
'
cp "$OUT/build/criu/criu/criu" "$OUT/criu"
# It runs where the packaged criu does (the dev container), not on the host.
echo "built $OUT/criu"
