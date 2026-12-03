#!/usr/bin/env bash
set -eu
orig=/state/home/deps/regctl/v0.11.5/regctl
digest=sha256:44085b551578963fb7c40f6ed85800e374e9841ba873dfc7855ed2e7ba62fbff
layout=/state/bench/8h-2026-12-02-r1614/E/rl-input/python-oci
if [[ "$#" = 6 && "$1" = image && "$2" = copy && "$3" = --platform && "$4" = local && "$5" = "docker.io/library/python@$digest" ]]; then
    printf '%s %s\n' "$(date -Is)" "$digest" >> "${BENCH_OCI_SETUP_LOG:?}"
    exec "$orig" image copy --platform local "ocidir://$layout:sample-calc" "$6"
fi
exec "$orig" "$@"
