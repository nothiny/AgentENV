#!/usr/bin/env bash
set -eu
ulimit -c 0
base=${1:?}
case "$base" in /state/bench/8h-????-??-??) ;; *) exit 2;; esac
listen=$(ss -H -ltn 'sport = :18000')
[ -z "$listen" ] || { echo "$listen"; exit 125; }
mkdir "$base"
chown --reference=/src "$base"
