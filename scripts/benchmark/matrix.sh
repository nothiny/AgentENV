#!/usr/bin/env bash
# The experiment matrix of AgentENV_Benchmark_Spec (section 5), one
# experiment after another, then a summary.
#
#   matrix.sh OUT [ROUNDS] [EXP ...]      e.g. matrix.sh /state/bench/2026-11-28/matrix 3 E1 E3
#
# Without EXP, every experiment runs (E11-E13 need BENCH_TASKS, a tasks JSONL;
# they are skipped without it). Sizes follow the spec; BENCH_QUICK=1 shrinks
# them for a smoke pass. A finished round is skipped on a rerun.
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: matrix.sh OUT [ROUNDS] [EXP ...]}; rounds=${2:-3}; shift $(( $# >= 2 ? 2 : 1 ))
exps=("$@")
[ "${#exps[@]}" -gt 0 ] || exps=(E1 E2 E3 E4 E5 E6 E7 E8 E9 E10 E11 E12 E13 E14)
quick=${BENCH_QUICK:-0}
q() { [ "$quick" = 1 ] && echo "$2" || echo "$1"; }

declare -A PROFILES=(
    [E1]=FC,CT-runc,CT-crun        [E2]=FC,CT-runc,CT-crun
    [E3]=FC,CT-runc,CT-share       [E4]=FC,CT-runc,CT-share
    [E5]=FC,CT-runc,CT-crun,CT-share
    [E6]=FC,CT-runc,CT-share,CT-nopre
    [E7]=FC,CT-runc,CT-share       [E8]=CT-runc,CT-share
    [E9]=FC,CT-runc,CT-crun,CT-share,CT-reread
    [E10]=FC,CT-runc,CT-share      [E11]=FC,CT-runc,CT-share
    [E12]=FC,CT-runc,CT-share      [E13]=FC,CT-runc,CT-share
    [E14]=CT-runc,CT-share
)
declare -A ARGS=(
    [E1]="--samples $(q 50 5)"
    [E2]="--levels $(q 1,8,32,64 1,8)"
    [E3]="--mib $(q 1024 128) --levels $(q 1,8,32 1,4)"
    [E4]="--mib $(q 1024 128) --levels $(q 1,4,16,32 1,4)"
    [E5]="--mib $(q 1024 128) --samples $(q 20 3)"
    [E6]="--mib $(q 1024 128) --levels $(q 0,10,100,500,1000 0,100) --samples $(q 5 2)"
    [E7]="--mib $(q 1024 128) --samples $(q 400 8)"
    [E8]="--mib $(q 1024 128) --levels $(q 2,10,100 10)"
    [E9]="--mib $(q 256 64) --samples $(q 200 20)"
    [E10]="--mib $(q 256 32)"
    [E11]="--levels $(q 8,16,32 4) --tasks ${BENCH_TASKS:-}"
    [E12]="--depth $(q 6 2) --tasks ${BENCH_TASKS:-}"
    [E13]="--samples $(q 300 6) --tasks ${BENCH_TASKS:-}"
    [E14]="--mib $(q 256 64) --duration-s $(q 3600 120) --concurrency $(q 16 4)"
)
status=0
for exp in "${exps[@]}"; do
    case $exp in E11|E12|E13) [ -n "${BENCH_TASKS:-}" ] || { echo "skip $exp: set BENCH_TASKS"; continue; } ;; esac
    # shellcheck disable=SC2086
    bash "$HERE/run.sh" "$out/$exp" "$exp" "${PROFILES[$exp]}" "$rounds" -- ${ARGS[$exp]} || status=$?
    [ "$status" = 125 ] && { echo "stopping: a round left state behind"; break; }
done
python3 -B "$HERE/analyze.py" "$out" --baseline CT-runc || true
exit "$status"
