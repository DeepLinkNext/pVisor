#!/usr/bin/env bash
set -euo pipefail
task=$(cd "$(dirname "$0")" && pwd -P)
case ${0##*/} in
    test.sh) exec python3 -Bu "$task/../../run.py" "${task##*/}" "$@" ;;
    verify.sh) exec python3 -Bu "$task/../../run.py" "${task##*/}" verify "$@" ;;
    *) exit 2 ;;
esac
