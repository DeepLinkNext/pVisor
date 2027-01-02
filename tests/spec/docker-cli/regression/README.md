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

## Staged billing repair on Linux/KVM

Use a dedicated local x86_64 rootfs with `/bin/sh`, `cat` and `sleep`, not
the host `/`. The host needs `python3`, `timeout`, `diff`, KVM access and
a temporary directory that supports the CLI's owner and filesystem checks.
For dynamic builds, point `PVISOR_TEST_LIBRARY_DIR` at matching firmware.

```sh
unset PVISOR_DOCKER_TEST_IMAGE
export PVISOR_DOCKER_TEST_ROOTFS=/absolute/path/to/rootfs
mise run test -- pvisor-cli -- --test docker_staged_native \
  --run-ignored only -E 'test(=native_staged_billing_repair)' --no-tests fail
```

The host reproduces a negative invoice. An offline VM edits `invoice.py`
and creates `debug.log` through a staged bind. The test reviews both paths,
previews and approves only the fix, discards the log with a fresh review ID,
removes the container and reruns the unchanged Python checks on the host.
The guest needs no Python interpreter or model account.

## Shared database and rootless bind regressions on Linux/KVM

Use a dedicated Linux rootfs with `/usr/bin/python3` (3.11 or later), `fcntl`
and `sqlite3`. Supply matching firmware as above. The fixture exercises both
named volumes and directory binds, including an idle WAL connection, writer
contention, the WAL conflict diagnostic and reopening the database in a fresh
VM to verify committed rows. A separate rootless case checks rejection of
unmapped owners and restores a private checkpoint with `--user @host` after
exit 42. Run as a non-root user with a guest root traversable by non-root
accounts. The Linux `feature-native` Docker CLI job runs all five cases.
On a Linux runner with GNU tools and system Python, prepare a
new directory using the same fixture as CI:

```sh
export PVISOR_DOCKER_TEST_ROOTFS="$(mktemp -d)/rootfs"
bash tests/spec/docker-cli/regression/python-rootfs.sh "$PVISOR_DOCKER_TEST_ROOTFS"
```

Run from the repository root with that fixture or your own Python rootfs:

```sh
unset PVISOR_DOCKER_TEST_IMAGE
PVISOR_GUEST_KERNEL=linux mise run test -- pvisor-cli -- --test docker_cli \
  --run-ignored only -E 'test(docker_native_shared_database) | test(docker_native_rootless_bind_checkpoint)' \
  --no-tests fail --test-threads 2
```

## Coverage limits

Ignored hardware cases are not passing coverage.
Local tests extend coverage to `exec`, logs, restart, TCP, volumes and build
cache. They do not prove cross-VM coherence of open mappings and locks, physical
deletion of anonymous backing files, registry fault recovery or host cgroup
quotas. Terminal signal forwarding and VM limits need native runtime tests.
