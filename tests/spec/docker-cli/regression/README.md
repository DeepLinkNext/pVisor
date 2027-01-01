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
CI runs `bats`, `go-0` and `go-1` separately; Go tests are assigned once by
name. Ignored hardware cases are not passing coverage.
`test_podman_contracts.py` checks the pinned inventory and upstream selection
in default Python discovery.

Local tests extend coverage to `exec`, logs, restart, TCP, volumes and build
cache. They do not prove cross-VM coherence of open mappings and locks, physical
deletion of anonymous backing files, registry fault recovery or host cgroup
quotas. Terminal signal forwarding and VM limits need native runtime tests.
