#!/bin/bash
# Manage the container-backend dev container on a shared host (no sudo).
# Heavy data lives under /var/tmp; source stays in the repo worktree.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
NAME=${AENV_CT_DEV_NAME:-aenv-ct-dev}
IMAGE=${AENV_CT_DEV_IMAGE:-aenv-ct-dev:latest}
SRC=${AENV_CT_DEV_SRC:-$(cd "$HERE/../../.." && pwd)}
DATA=${AENV_CT_DEV_DATA:-/var/tmp/aenv-ct}
RUNTIME_PATH=${AENV_RUNTIME_PATH:-/run/aenv-ct}

case "${1:-}" in
  build) docker build -t "$IMAGE" "$HERE" ;;
  up)
    mkdir -p "$DATA"/{target,cargo,state}
    docker run -d --name "$NAME" --hostname "$NAME" \
      --privileged --cgroupns=private --init \
      -v /dev:/dev \
      -v "$SRC":/src \
      -v "$DATA/target":/target \
      -v "$DATA/cargo":/cargo \
      -v "$DATA/state":/state \
      -e AENV_HOME_PATH=/state/home \
      -e AENV_RUNTIME_PATH="$RUNTIME_PATH" \
      -w /src "$IMAGE" ;;
  sh)   docker exec -it -u developer "$NAME" bash ;;
  root) docker exec -it "$NAME" bash ;;
  down) docker rm -f "$NAME" ;;
  *) echo "usage: $0 build|up|sh|root|down" >&2; exit 2 ;;
esac
