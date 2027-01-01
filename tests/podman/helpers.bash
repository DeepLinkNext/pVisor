# The staged .bats files load this instead of Podman's host-wide reset fixture.
source "${PODMAN_SYSTEM:?}/helpers.bash"

basic_setup() {
    PODMAN_TMPDIR="$BATS_TEST_TMPDIR"
    PODMAN_CMD=("$PODMAN")
    IMAGE="$PVISOR_TEST_IMAGE"
    BATS_TEST_NAME_PREFIX="${BATS_TEST_FILENAME##*/} "
    export PVISOR_DOCKER_HOME="$PVISOR_CONTRACT_ROOT/store-$BATS_SUITE_TEST_NUMBER"
    export PVISOR_RUN_HOME="$PVISOR_CONTRACT_ROOT/runs-$BATS_SUITE_TEST_NUMBER"
    cp -R "$PVISOR_TEST_SEED_HOME" "$PVISOR_DOCKER_HOME"
}

basic_teardown() {
    # A foreground workload can exit before its background rm publishes removal.
    local ids id job failed=0
    for job in $(jobs -p); do
        wait "$job" || failed=1
    done
    ids=$(timeout -k 10 120 "$PODMAN" ps -aq --no-trunc) || return 1
    if [[ -n "$ids" ]]; then
        printf 'Leaked containers in %s:\n%s\n' "$PVISOR_DOCKER_HOME" "$ids" >&2
        while IFS= read -r id; do
            timeout -k 10 120 "$PODMAN" rm -fv -- "$id"
        done <<< "$ids"
        return 1
    fi
    immediate-assertion-failures || return 1
    return "$failed"
}
