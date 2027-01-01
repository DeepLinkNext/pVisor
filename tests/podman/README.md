# Podman CLI compatibility

[system.list](system.list) selects complete tests from Podman's pinned
[system suite](upstream/test/system/). Bats runs the original files against
`pvisor`. Podman's `run_podman`, `assert` and `is` check the actual arguments,
exit codes and output. No Docker daemon, Podman installation or Go toolchain
is needed for this gate.

## Run

Run the full profile as a non-root Linux user with KVM, a private
`/run/user/$(id -u)` for the networking case, matching firmware, Bash 4.3+,
Bats 1.8+ and GNU coreutils. From the repository root:

```sh
mise run build
export PVISOR_BINARY="$PWD/target/debug/pvisor"
export CONTRACT_LOGS="$(mktemp -d)"
mise run test-feature-contracts -- docker-cli podman
```

`PVISOR_BINARY` is one executable path. `PVISOR_TEST_IMAGE` selects an Alpine
fixture (default `docker.io/library/alpine:3.20`); prefer a native manifest
digest. Use a temporary directory without spaces: Podman's helpers expand
temporary paths without quoting.

On Apple Silicon/HVF, use the [local regressions](../spec/docker-cli/regression/README.md)
with GNU `timeout` on `PATH`. Sign a private binary copy with adjacent firmware:

```sh
runtime_dir=$(mktemp -d)
cp target/debug/pvisor "$runtime_dir/pvisor"
ln -s "$PWD/target/debug/libkrunfw.5.dylib" "$runtime_dir/libkrunfw.5.dylib"
codesign --force --sign - --entitlements crates/pvisor/macos-hypervisor.entitlements "$runtime_dir/pvisor"
export PVISOR_BINARY="$runtime_dir/pvisor"
```

Remove that owned directory after the suite finishes.

## Isolation and evidence

The task stages the selected `.bats` files byte-for-byte in a private
directory, without Podman's registry, service and host reset setup. The
[fixture](helpers.bash) loads the original helpers, supplies the image and
gives each case its own catalog and Session store. The shard pulls the image
once. Commands have a 120-second timeout. A leaked container fails the case;
cleanup targets only IDs in the case's store. Check the reported fixture path
before deleting a failed run.

[`podman-contracts`](../../.github/workflows/ci-product.yml) runs the `podman`
shard on Linux/KVM with both Linux and RNGK guests. Compare `selected.txt`
and `passed.txt` under `CONTRACT_LOGS`; `bats.tap` contains the native result.
An empty selection, missing case, skip, failure or unexpected result fails
the gate. For a new case, add the source basename and exact quoted test name
in source order to `system.list`, including any spaces inside the quotes.
Review its setup and cleanup as well as the test body. Keep the
[upstream snapshot and license](UPSTREAM.md) intact.

## Coverage and limits

This profile checks `run` errors, stdin and user defaults, `ps` and `inspect`
templates, stop/restart and removal, live `cp`, `exec` stdin and TTY, rootless
bridge startup, tags, concurrent image removal, build contexts, ignore rules,
parallel builds, `COPY` hard links and ownership. It does not certify all of
Podman. The vendored Go suite depends on
Podman internals and is not run. [Local Docker CLI regressions](../spec/docker-cli/regression/README.md)
and [fault campaigns](../hardware/container/README.md) are separate evidence.
