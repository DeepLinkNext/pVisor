#!/usr/bin/env bash
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd -P)
task=$(dirname "$(realpath -e "$dir/task.json")")
backend=${1-all}
if [[ $# -gt 1 || ${0##*/} != test.sh ]]; then
    echo "Usage: test.sh [all|docker|linux-fw|rngk|prepare]" >&2
    exit 2
fi
case "$backend" in
    prepare) exec python3 -Bu "$dir/../../run.py" "$task" prepare --all-trajectories ;;
    all|docker|linux-fw|rngk) ;;
    *) echo "Expected all, docker, linux-fw, rngk or prepare" >&2; exit 2 ;;
esac

case "${task##*/}" in
    git-multibranch|train-fasttext|db-wal-recovery)
        echo "Skipped by safety review: ${task##*/} (prepare only)" >&2
        exit 2 ;;
esac

mode=()
if [[ -f "$task/solution.sh" ]]; then
    mode=(--solution)
elif [[ -f "$task/probe.json" ]]; then
    mode=(--check-probe)
fi
exec python3 -Bu "$dir/../../run.py" "$task" "$backend" "${mode[@]}"
