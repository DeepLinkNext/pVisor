#!/usr/bin/env bash
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd -P)
task=$(dirname "$(realpath -e "$dir/task.json")")
backend=all
if [[ $# -gt 0 && $1 != --* ]]; then
    backend=$1
    shift
fi
case "$backend" in
    all|docker|linux-fw|rngk|prepare) ;;
    *) echo "Expected all, docker, linux-fw, rngk or prepare" >&2; exit 2 ;;
esac

case "${task##*/}" in
    git-multibranch|train-fasttext)
        if [[ $backend != prepare ]]; then
            echo "Skipped by safety review: ${task##*/} (prepare only)" >&2
            exit 2
        fi ;;
esac

case "${0##*/}" in
    test.sh)
        if [[ $# -ne 0 || $backend == prepare ]]; then
            echo "Usage: $0 [all|docker|linux-fw|rngk]" >&2
            exit 2
        fi
        if [[ -f "$task/solution.sh" ]]; then set -- --solution; fi ;;
    reproduce.sh)
        if [[ $# -gt 1 || ( $# -eq 1 && $1 != --all-trajectories && ( $1 != --compare-sync-commands || $backend != all ) ) ]]; then
            echo "Usage: $0 [all|docker|linux-fw|rngk|prepare] [--all-trajectories|--compare-sync-commands]" >&2
            exit 2
        fi ;;
    *) echo "Use a numbered test.sh or reproduce.sh" >&2; exit 2 ;;
esac

exec python3 -Bu "$task/../run.py" "$task" "$backend" "$@"
