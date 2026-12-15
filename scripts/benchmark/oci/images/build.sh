#!/usr/bin/env bash
# Build reproducible OCI image layouts for the multi-process benchmark workloads.
# Usage: REGCTL=/path/to/regctl images/build.sh OUT_DIR [python|coding|jupyter|chromium ...]
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${1:?usage: build.sh OUT_DIR [targets...]}
shift || true
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)

REGCTL=${REGCTL:-$(command -v regctl || echo /var/tmp/i_yinzida/aenv-ct-bench/data/deps/regctl/v0.11.5/regctl)}
[[ -x "$REGCTL" ]] || { echo "regctl not found: $REGCTL" >&2; exit 2; }

if (( $# == 0 )); then
    set -- python coding jupyter chromium
fi

export_oci() {
    local image="$1"
    local dir="$2"
    local tarfile="$OUT/.export-$(basename "$dir").tar"
    rm -rf "$dir" "$tarfile"
    docker save -o "$tarfile" "$image"
    "$REGCTL" image import "ocidir://$dir:latest" "$tarfile"
    rm -f "$tarfile"
    echo "exported $image -> ocidir://$dir:latest"
}

for target in "$@"; do
    case "$target" in
        python)
            docker image inspect python:3.12-slim >/dev/null 2>&1 || docker pull python:3.12-slim
            export_oci "python:3.12-slim" "$OUT/oci-python"
            ;;
        coding|jupyter|chromium)
            tag="aenv-bench-$target:latest"
            docker build -t "$tag" -f "$HERE/Dockerfile.$target" "$HERE"
            export_oci "$tag" "$OUT/oci-$target"
            ;;
        *)
            echo "unknown target: $target" >&2
            exit 2
            ;;
    esac
done
