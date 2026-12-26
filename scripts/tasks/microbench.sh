#!/usr/bin/env bash
set -euo pipefail
cd "$MISE_PROJECT_ROOT"
selector=all
quick=()
if [[ $# -gt 0 && $1 != --quick ]]; then selector=$1; shift; fi
if [[ ${1:-} == --quick ]]; then quick=(--quick); shift; fi
if (( $# )); then echo 'usage: mise run microbench -- [all|list|core|io|DOMAIN|METRIC] [--quick]' >&2; exit 2; fi
if [[ "$selector" == list ]]; then
  exec mise run benchmark -- vm-micro --list
fi
mkdir -p benchmark/vm/.data
batch=$(mktemp -d "$PWD/benchmark/vm/.data/micro.XXXXXX")
git rev-parse HEAD > "$batch/source-revision"
unset PVISOR_BENCH_GUEST PVISOR_BENCH_STARTUP_GUEST
exec mise run benchmark -- vm-micro --case "$selector" "${quick[@]}" --output "$batch/result"
