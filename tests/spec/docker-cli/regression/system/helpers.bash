# Adapted from Podman test/system/helpers.bash; see ../../../../podman/UPSTREAM.md (Apache-2.0).
bats_require_minimum_version 1.5.0

setup() {
    export PVISOR_DOCKER_HOME="$BATS_TEST_TMPDIR/store"
    export PVISOR_RUN_HOME="$BATS_TEST_TMPDIR/runs"
    NAME="pv-contract-$BATS_SUITE_TEST_NUMBER"
    IMAGE="${PVISOR_TEST_IMAGE:-docker.io/library/alpine:3.20}"
    if [[ -n "${PVISOR_TEST_SEED_HOME:-}" ]]; then
        cp -R "$PVISOR_TEST_SEED_HOME" "$PVISOR_DOCKER_HOME"
    else
        run_cli 0 pull "$IMAGE"
    fi
}

teardown() {
    # Remove only this case's container in its private pVisor store.
    run timeout -s KILL 120 "${PVISOR_BINARY:-pvisor}" rm -f "$NAME"
    if [[ "$status" != 0 && "$output" != *"No such container"* && "$output" != *"no such container"* ]]; then
        printf 'cleanup failed: %s\n' "$output" >&2
        return 1
    fi
}

run_cli() {
    local expected="$1"
    shift
    if ! run "-$expected" timeout -s KILL 120 "${PVISOR_BINARY:-pvisor}" "$@"; then
        printf 'command: %s\nexpected exit %s; got %s\n%s\n' "$*" "$expected" "$status" "$output" >&2
        return 1
    fi
}
