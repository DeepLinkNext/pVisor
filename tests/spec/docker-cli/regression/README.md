# Docker basic command regressions

Executable regressions and feature-local fixtures live here. Follow the
[feature instructions](../README.md) and [specification](../spec.md).

Cargo targets retain their names: `docker_cli`, `docker_p0_cli`,
`docker_staged_cli` and `docker_staged_native`. Run from the repository root:

```sh
mise run test -- pvisor-cli -- --test docker_cli --test docker_p0_cli --test docker_staged_cli --test docker_staged_native
PVISOR_BINARY="$PWD/target/debug/pvisor" bats tests/spec/docker-cli/regression/system
PVISOR_BINARY="$PWD/target/debug/pvisor" go test -v tests/spec/docker-cli/regression/e2e/*.go
```

These are local regressions, not the [upstream Podman gate](../../../podman/README.md).
Use the same runtime preparation and Alpine fixture, plus Go for `e2e/`.
The image needs BusyBox netcat, `nobody`/`nogroup` and `/etc/alpine-release`.
Set `PVISOR_TEST_FAILURES` to retain failed Go stores and record their paths.
`test_podman_contracts.py` checks the pinned inventory and upstream selection
in default Python discovery.

## Linux/KVM contract gates

Run `mise run test-feature-contracts -- docker-cli SHARD` with `PVISOR_BINARY`
and a private `CONTRACT_LOGS` directory per attempt. The direct Bats and Go
commands above are useful for debugging but do not enforce these gates.

- `podman` preserves the [upstream selection](../../../podman/system.list)
  in file and title order, including spaces inside the quotes.
- `bats` checks `bats --count` against unique, literal quoted `@test` titles
  in `system/*.bats`. Both Bats shards require the matching TAP plan and
  numbered passes in order.
- `go-0` and `go-1` partition `go test -list '^Test'` by SHA-256 of the
  test name modulo two. Each selected top-level test must run and pass once.
  Every reported subtest and the package must also complete successfully.

An empty selection, skip, missing, duplicate, unexpected or malformed result,
or nonzero runner exit fails the gate. Inspect `selected.txt`, `bats.tap` or
`go.jsonl`, and the corresponding `.stderr` and `.status` files. The gate
writes `passed.txt` only after validation. Reusing a directory replaces the
previous attempt's evidence. `mise run test-task-routing` checks the gate
with fixtures, not a VM.

## Coverage limits

Ignored hardware cases are not passing coverage.
Local tests extend coverage to `exec`, logs, restart, TCP, volumes and build
cache. They do not prove cross-VM coherence of open mappings and locks, physical
deletion of anonymous backing files, registry fault recovery or host cgroup
quotas. Terminal signal forwarding and VM limits need native runtime tests.
