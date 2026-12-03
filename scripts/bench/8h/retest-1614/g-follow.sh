#!/usr/bin/env bash
set -eu
b=${1:?}
test "$b" = /var/tmp/i_yinzida/aenv-ct/state/bench/8h-2026-12-02-r1614
echo "$$" > "$b/G/driver.pid"
end=$(cat "$b/deadline.epoch")
while [ ! -f "$b/D/baseline-before.txt" ]; do
    [ "$(date +%s)" -lt "$((end-300))" ] || exit 124
    sleep 10
done
docker exec -u developer yzd-aenv-ct-dev bash /src/scripts/bench/8h/retest-1614/g-read.sh /state/bench/8h-2026-12-02-r1614/G
