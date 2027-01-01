#!/usr/bin/env bash
set -euo pipefail
if [[ $# -ne 2 || "$1" != docker-cli ]]; then
  echo "expected docker-cli podman|bats|go-0|go-1" >&2
  exit 2
fi
suite="$2"
case "$suite" in
  podman|bats|go-0|go-1) ;;
  *) echo "unknown contract shard: $suite" >&2; exit 2 ;;
esac
: "${PVISOR_BINARY:?set PVISOR_BINARY to a frozen runtime}"
: "${CONTRACT_LOGS:?set CONTRACT_LOGS to a private evidence directory}"
logs=$CONTRACT_LOGS
unset CONTRACT_LOGS
[[ "$logs" = /* ]] || logs="$PWD/$logs"
mkdir -p "$logs"
# Never reuse a previous attempt's selection or pass evidence.
rm -f -- "$logs"/{environment,selected,passed,filter}.txt "$logs"/{discovered.txt,bats.tap,go.jsonl}{,.stderr,.status}
test -x "$PVISOR_BINARY"
[[ "$PVISOR_BINARY" = /* ]] || export PVISOR_BINARY="$PWD/$PVISOR_BINARY"
export PVISOR_TEST_IMAGE="${PVISOR_TEST_IMAGE:-docker.io/library/alpine:3.20}"

results() {
  python3 scripts/tasks/contract_results.py "$suite" "$logs" "$@"
}
capture() {
  local report="$logs/$1" status=0
  shift
  "$@" 2>"$report.stderr" | tee "$report" || status=$?
  printf '%s\n' "$status" > "$report.status"
  cat "$report.stderr" >&2
  return "$status"
}

{
  uname -a
  "$PVISOR_BINARY" --version
  printf 'suite=%s\nPVISOR_TEST_IMAGE=%s\n' "$suite" "$PVISOR_TEST_IMAGE"
} | tee "$logs/environment.txt"
fixture=$(mktemp -d)
cleanup() {
  if [[ $? == 0 ]]; then
    rm -rf "$fixture"
  else
    echo "Retained contract fixture: $fixture" >&2
  fi
}
trap cleanup EXIT
export PVISOR_TEST_SEED_HOME="$fixture/seed" PVISOR_IMAGE_STORE="$fixture/images"
export PVISOR_DOCKER_HOME="$fixture/store" PVISOR_RUN_HOME="$fixture/runs"
PVISOR_DOCKER_HOME="$PVISOR_TEST_SEED_HOME" timeout -k 10 120 "$PVISOR_BINARY" pull "$PVISOR_TEST_IMAGE"
if [[ "$suite" == podman || "$suite" == bats ]]; then
  unset BATS_FILE_EXTENSION
  bats --version | tee -a "$logs/environment.txt"
fi
if [[ "$suite" == podman ]]; then
  test -s tests/podman/system.list
  export PODMAN_SYSTEM="$PWD/tests/podman/upstream/test/system"
  export PVISOR_CONTRACT_ROOT="$fixture" TMPDIR="$fixture"
  # Upstream expands $PODMAN and $IMAGE unquoted.
  if [[ "$fixture$PVISOR_TEST_IMAGE" == *[[:space:]\*\?\[]* ]]; then
    echo 'Podman tests need single-word temporary paths and image references' >&2
    exit 2
  fi
  export PODMAN="$fixture/pvisor" PODMAN_TIMEOUT=120
  unset _PODMAN_TEST_OPTS
  ln -s "$PVISOR_BINARY" "$PODMAN"
  mkdir "$fixture/system"
  cp tests/podman/helpers.bash "$PODMAN_SYSTEM"/helpers.{network,registry}.bash "$fixture/system/"
  results select tests/podman/system.list
  selection="$logs/selected.txt"
  while read -r file; do
    cp "$PODMAN_SYSTEM/$file" "$fixture/system/"
  done < <(cut -d' ' -f1 "$selection" | sort -u)
  filter=$(cut -d'"' -f2 "$selection" | sed 's/[][\\.^$*+?(){}|]/\\&/g' | paste -sd '|' -)
  capture bats.tap bats --tap --print-output-on-failure --filter "^($filter)$" "$fixture/system"
elif [[ "$suite" == bats ]]; then
  system=tests/spec/docker-cli/regression/system
  capture discovered.txt bats --count "$system"
  results select "$system"
  capture bats.tap bats --tap --print-output-on-failure "$system"
else
  go version | tee -a "$logs/environment.txt"
  files=(tests/spec/docker-cli/regression/e2e/*.go)
  capture discovered.txt go test -list '^Test' "${files[@]}"
  results select
  filter=$(cat "$logs/filter.txt")
  capture go.jsonl go test -json -count=1 -timeout=20m -run "$filter" "${files[@]}"
fi
results verify
