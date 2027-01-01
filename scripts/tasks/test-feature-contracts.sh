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
test -x "$PVISOR_BINARY"
[[ "$PVISOR_BINARY" = /* ]] || export PVISOR_BINARY="$PWD/$PVISOR_BINARY"
export PVISOR_TEST_IMAGE="${PVISOR_TEST_IMAGE:-docker.io/library/alpine:3.20}"
mkdir -p "$CONTRACT_LOGS"
{
  uname -a
  "$PVISOR_BINARY" --version
  printf 'suite=%s\nPVISOR_TEST_IMAGE=%s\n' "$suite" "$PVISOR_TEST_IMAGE"
} | tee "$CONTRACT_LOGS/environment.txt"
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
if [[ "$suite" == podman ]]; then
  test -s tests/podman/system.list
  bats --version | tee -a "$CONTRACT_LOGS/environment.txt"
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
  selection="$CONTRACT_LOGS/selected.txt"
  cp tests/podman/system.list "$selection"
  while read -r file; do
    cp "$PODMAN_SYSTEM/$file" "$fixture/system/"
  done < <(cut -d' ' -f1 "$selection" | sort -u)
  filter=$(cut -d'"' -f2 "$selection" | sed 's/[][\\.^$*+?(){}|]/\\&/g' | paste -sd '|' -)
  bats --tap --print-output-on-failure --filter "^($filter)$" "$fixture/system" 2>&1 | tee "$CONTRACT_LOGS/bats.tap"
  # Bats permits zero matches and skips. Require every requested file/title exactly once.
  sed -nE 's/^ok [0-9]+ ([^ ]+) (.*)$/\1 "\2"/p' "$CONTRACT_LOGS/bats.tap" > "$CONTRACT_LOGS/passed.txt"
  diff -u "$selection" "$CONTRACT_LOGS/passed.txt"
elif [[ "$suite" == bats ]]; then
  bats --version | tee -a "$CONTRACT_LOGS/environment.txt"
  bats --tap --print-output-on-failure tests/spec/docker-cli/regression/system 2>&1 | tee "$CONTRACT_LOGS/bats.tap"
else
  go version | tee -a "$CONTRACT_LOGS/environment.txt"
  go test -list '^Test' tests/spec/docker-cli/regression/e2e/*.go > "$CONTRACT_LOGS/discovered.txt"
  export CONTRACT_SHARD="${suite#go-}"
  python3 - <<'PY'
import hashlib
import os
import re
from pathlib import Path

logs = Path(os.environ["CONTRACT_LOGS"])
tests = [s for s in (logs / "discovered.txt").read_text().splitlines() if re.fullmatch(r"Test\w+", s)]
index = int(os.environ["CONTRACT_SHARD"])
selected = [s for s in tests if int.from_bytes(hashlib.sha256(s.encode()).digest(), "big") % 2 == index]
if not selected:
    raise SystemExit("empty contract shard")
(logs / "selected.txt").write_text("\n".join(selected) + "\n")
(logs / "filter.txt").write_text("^(" + "|".join(selected) + ")$")
PY
  go test -json -count=1 -timeout=20m -run "$(cat "$CONTRACT_LOGS/filter.txt")" tests/spec/docker-cli/regression/e2e/*.go 2>&1 | tee "$CONTRACT_LOGS/go.jsonl"
fi
