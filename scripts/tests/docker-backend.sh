#!/usr/bin/env bash
# Run on a disposable Linux VM with a dedicated rootful Docker Engine.
set -euo pipefail

socket=${AENV_TEST_DOCKER_SOCKET:?set AENV_TEST_DOCKER_SOCKET to a dedicated Engine socket}
socket=$(realpath -e "$socket")
if [[ ! -S "$socket" || "$socket" == "$(realpath -m /var/run/docker.sock)" ]]; then
    echo "A dedicated Docker Engine socket is required" >&2
    exit 1
fi
if (( EUID == 0 )); then
    echo "Run AgentENV tests as a non-root user with access to the test socket" >&2
    exit 1
fi
: "${AENV_TEST_DOCKER_NETWORK:?set the isolated Docker network}"
: "${AENV_TEST_DOCKER_IMAGE:?set a digest-pinned envd image}"

state=$(mktemp -d "${TMPDIR:-/tmp}/agentenv-docker-test.XXXXXXXX")
trap 'rm -rf -- "$state"' EXIT
export AENV_TEST_DOCKER_SOCKET="$socket"
export AENV_TEST_STATE_DIR="$state"
export AENV_HOME_PATH="$state/home"
export AENV_RUNTIME_PATH="$state/run"
export AENV_TEST_DEPS_PATH="$state/deps"
export AENV_DEPS_PATH="$state/deps"
unset AENV_CONFIG_PATH
mkdir -p "$AENV_HOME_PATH" "$AENV_RUNTIME_PATH" "$AENV_DEPS_PATH"

if (( $# )); then
    # Use a prebuilt lib test binary when the disposable VM has no toolchain.
    "$1" --ignored --exact sandbox::docker::tests::real_docker_envd_resumes_the_same_process
else
    "${CARGO:-cargo}" test -p agentenv --lib -- \
        --ignored --exact sandbox::docker::tests::real_docker_envd_resumes_the_same_process
fi
