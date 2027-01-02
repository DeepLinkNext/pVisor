# Linux compatibility kit

`pvisor-linux-compat` is a test binary, not a product dependency. It runs
the **same static Rust executable** in a stock Linux VM, Linux FW and RNGK.
No C probes are compiled or invoked by the kit. The reference boots a
distribution kernel in QEMU/KVM without a host disk, network device or
shared directory. This avoids treating host seccomp policy as Linux ABI.
Both pVisor guests use `vm_api_case` with their own temporary root and
loopback only. Never run the internal `probe` action on a host or persistent VM.

[Compatibility profile](docs/profile.md) · [Differences and limits](docs/deviations.md) ·
[Verification methodology](docs/methodology.md)

## Run

From the repository root on x86-64 Linux, use the project toolchain, GNU
`cpio`, `timeout`, `qemu-system-x86_64`, access to `/dev/kvm`, and a readable
stock Linux bzImage with built-in serial console, initramfs, devtmpfs, devpts,
tmpfs, procfs, sysfs, cgroup v2 with pids, IPv4 and Unix sockets. Use a recent
distribution kernel (6.14 or newer) for `RWF_NOAPPEND` and `pids.peak`.
The default image is `/boot/vmlinuz-$(uname -r)`. Set `PVISOR_REFERENCE_KERNEL`
to select a different one. No host root privileges are required to run the kit.

```sh
mise exec -- rustup target add x86_64-unknown-linux-musl
mise run test -- pvisor-linux-compat
mise run linux-compat -- list
mise run linux-compat -- check --cpus 2 --report target/compat.json
mise run linux-compat -- check --filter procfs
mise run linux-compat -- check --filter syscall/seccomp
mise run linux-compat -- check --filter syscall/membarrier --cpus 2
mise run linux-compat -- check --filter syscall/openat2
mise run linux-compat -- check --filter syscall/openat2/short-how
mise run linux-compat -- check --staged --filter vfs
mise run linux-compat -- check --staged --filter virtiofs
```

`list` needs neither KVM nor firmware. `check` builds both guests unless
`PVISOR_CASE_VM_FIRMWARE_PATH` and `PVISOR_BUILD_NATIVE_KERNEL_BUNDLE`
point to existing artifacts. On a fresh checkout prepare the native
toolchain with `mise run kernel -- build --prepare-toolchain`. A staged
run requires a writable overlay workspace with extended attributes. See
[fixture modes and target scopes](docs/profile.md#targets-and-fixtures).

## Reading results

Exit 0 means every selected check passed, 1 means a contract or comparison
failed, and 2 means the run could not be validated. `Ok` is an observation,
not a pass verdict. See [how to read a report](docs/methodology.md#read-a-report)
and [known differences](docs/deviations.md) before interpreting a mismatch.

## Adding a case

For ordinary Linux behavior, add a probe, not a Markdown specification.
Only update the docs when scope, a deviation, a pVisor guarantee or a
non-obvious comparison rule changes. No separate case catalog is required.

Use an existing `register` function under `src/linux`. Register parameters
as distinct IDs so failures can be reproduced independently. For example:

```rust
s.case("syscall/close/negative-fd", -libc::EBADF, || {
    Ok(json!(unsafe { rc(libc::close(-1).into()) }))
});
```

Use `s.contract(id, Scope::Portable, check)` for stateful assertions that
must share a fixture; return `Result<()>` and include the observed values
on failure. Reuse `support.rs` for descriptor ownership, guard pages, child
processes, polling and privilege changes. Keep direct syscall requests at
the ABI boundary when libc might validate, retry or emulate them.
`src/linux/tests.rs` tests the registry and comparison protocol without KVM.

## Coverage boundaries

Use `mise run linux-compat -- list` for the current inventory and the
[profile](docs/profile.md) for which targets and fixtures it describes.
The kit checks kernel behavior, not Bash readline or shell handoff. Those
application checks and the platform, stress, peer, profiling and generated-input
probes have [separate runners](../../guest/kernel/README.md#tests-and-hardware-acceptance).
