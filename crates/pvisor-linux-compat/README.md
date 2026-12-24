# Linux compatibility kit

`pvisor-linux-compat` is a test binary, not a product dependency. It runs
the **same static Rust executable** in a stock Linux VM, Linux FW and RNGK.
No C probes are compiled or invoked by the kit. The reference boots a
distribution kernel in QEMU/KVM without a host disk, network device or
shared directory. This avoids treating host seccomp policy as Linux ABI.
Both pVisor guests use `vm_api_case` with their own temporary root and
loopback only. Never run the internal `probe` action on a host or persistent VM.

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
mise run linux-compat -- check --filter syscall/openat2
mise run linux-compat -- check --filter syscall/openat2/short-how
mise run linux-compat -- check --staged --filter vfs
mise run linux-compat -- check --staged --filter virtiofs
```

`list` needs neither KVM nor firmware. `check` builds both guests unless
`PVISOR_CASE_VM_FIRMWARE_PATH` and `PVISOR_BUILD_NATIVE_KERNEL_BUNDLE`
point to existing artifacts. On a fresh checkout prepare the native
toolchain with `mise run kernel -- build --prepare-toolchain`. A staged
run requires a writable overlay workspace with extended attributes.
`--staged` exercises `/work` on Linux FW writeback and RNGK root WAL;
otherwise `/work` is tmpfs. `/tmp` and `/dev/shm` are separate mounts.

## Reading results

The [compatibility gate](../../.github/workflows/linux-compat.yml) runs once
through the product CI workflow, and can also be dispatched manually. It
checks 1, 2 and 4 vCPUs plus staged filesystem cases. The CI summary shows
each kernel separately. The `linux-compat` artifact contains the full JSON
reports. A failure on either guest, an invalid reference or an incomplete
run fails the job. No branch protection settings are managed by this kit.

The inventory uses exact `category/subject/case` IDs. A filter matches one,
two or three complete components. Unknown filters, duplicate IDs, wrong
kernel identity, missing, reordered or extra rows, and VM failures are errors.
`list` prints the applicable CPU range. For example, run `syscall/fork`
with `--cpus 4` and single-CPU scheduling order checks with `--cpus 1`.
Each case runs in a child with a 10-second alarm; each VM has a 45-second
host deadline. Children isolate credentials, FDs, signals, limits and cwd,
not global kernel state. Fixtures must release mounts and shared resources.

| Scope | What runs |
| --- | --- |
| `Portable` | Stock Linux, Linux FW and RNGK, each checked against the fixed contract and each guest compared with stock Linux |
| `Ipv6` | Stock Linux and RNGK; the x86-64 Linux FW config disables `CONFIG_IPV6`. IPv4 remains three-way. |
| `GuestPair` | Both pVisor guests: separate virtio-fs devices and preserving sparse holes on failed writes |
| `Rngk` | Native limits (`rseq`, `clone3`, socket rights cycles), directory cookies, scheduling and process-group stress |
| `Staged` | Both pVisor guests with `--staged`: eviction after `POSIX_FADV_DONTNEED` and first nonroot write to a lower directory |

The failed-write case checks errno, file size and zero data on all three
kernels. Allocation is a separate product contract: stock Fedora 6.14 and
7.3 can charge a zero-filled page on `EFAULT` while both guests retain a hole.

Exit 0 means every selected check passed, 1 means a contract or comparison
failed, and 2 means the run could not be validated. `--report` records kernel
releases, CPU count, fixture mode, IDs, scopes, expected and actual results,
`contract_failures` and `differs_from_linux`. `Ok` is an observation, not
a pass verdict. A wrong baseline also fails the run. Compare facts such as
errno, byte sequences and relationships, not random UUIDs, PIDs or clock values.

## Adding a case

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

## Migration inventory

Former `pvisor-kernel/tests/*.c` sources and their Rust replacements:

| Former probes | Modules under `src/linux/` |
| --- | --- |
| `clone3_contract`, `set_tid_address`, `syscall_compat`, `process_edges` | `syscall/process.rs`, `syscall/namespace.rs` |
| `credentials_edges`, `exec_vectors`, `exec_argv_scan` | `syscall/exec.rs` |
| `affinity`, `fork_cow`, `kill_fork`, `sync_priority` | `scheduler.rs`, `scheduler/sync.rs` |
| `fd_publication`, `openat2` | `syscall/fd.rs`, `syscall/openat2.rs` |
| `syscall_edges`, `udp_wildcard` | `syscall.rs`, `syscall/socket.rs` |
| `io_edges`, `syscall_abi_edges`, `vectored_io_edges` | `syscall/files.rs`, `syscall/process.rs`, `syscall/vectored.rs` |
| `futex_edges`, `signal_return` | `syscall/futex.rs`, `signal.rs` |
| `maps_fault`, `proc_accounting`, `special_files` | `procfs.rs`, `devfs.rs`, `sysfs.rs`, `syscall.rs` |
| `device_permissions`, `terminal_edges` | `tmpfs.rs`, `tty.rs`, `tty/signals.rs` |
| `tmpfs_copy_cursor`, `resource_limits` | `tmpfs.rs`, `tmpfs/directory.rs`, `resources.rs` |
| `fifo`, `mincore`, `virtiofs_device_ids`, `wal_attributes` | `vfs.rs` |

The former `terminal_compat.py` kernel cases are now in `syscall/socket/`,
`syscall/exec.rs`, `signal.rs`, `procfs.rs`, `vfs.rs` and `tty/signals.rs`.
Bash readline and shell handoff remain application tests in `interactive_apps.py`.

Not yet fully migrated: `runtime_edges` (ARM64 clock and key assumptions),
`cpu_runtime`, `deadline_scheduler` (timer checks), `wall_deadline`,
`clock_refresh`, `vdso_redirect`, `arm_cache_maintenance`, `rcu_idle`,
`idle_handoff`, `free_report_guest`, `immutable_lower`, `stat_visibility`,
`readv`, `inet_peer`, `vsock_peer`, `fs_trace`, `syscall_profile`,
`syscall_cost`, `syscall_chaos` and `syscall_sequences`. These retain
their existing platform, stress, peer, profiling or generated-input runners.
