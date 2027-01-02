# Linux guest compatibility profile

The [kit](../README.md) checks selected Linux interfaces on disposable
x86-64 guests with 4 KiB pages. Linux defines the ABI. The [Rust probes](../src/linux/)
define which inputs and observations we check, not a claim of complete
syscall or application support. [Product contracts](../../../specs/README.md)
cover what pVisor does with an execution and its effects.

## Targets and fixtures

| Scope | Stock Linux | Linux FW | RNGK | Purpose |
| --- | --- | --- | --- | --- |
| `Portable` | yes | yes | yes | Shared Linux expectations |
| `Ipv6` | yes | yes | yes | Mapped IPv4 TCP on IPv6 sockets |
| `GuestPair` | no | yes | yes | Additional guest guarantees |
| `Staged` | no | yes | yes | Guest filesystem checks requiring `--staged` |
| `Rngk` | no | no | yes | Native guest limits and implementation-specific checks |

`/work` normally uses tmpfs. With `--staged`, stock Linux keeps tmpfs,
Linux FW uses writeback and RNGK uses root WAL. `/tmp` and `/dev/shm`
are separate mounts. Staged runs also select matching non-staged cases.
Network checks use loopback and local sockets, not OverlayNet policy.

## Find a check

Run `mise run linux-compat -- list` for current IDs, scopes and CPU ranges.
Search the [historical crosswalk](legacy-ids.tsv) by rule or full case ID
for the original 120 groups and 418 cases. This snapshot is not a registry;
do not extend it for new probes.

| Area | Probe entry points |
| --- | --- |
| Filesystems and staging | [tmpfs](../src/linux/tmpfs.rs), [VFS](../src/linux/vfs.rs) |
| File I/O and processes | [syscalls](../src/linux/syscall.rs), [resources](../src/linux/resources.rs) |
| Devices and terminals | [devfs](../src/linux/devfs.rs), [TTY](../src/linux/tty.rs) |
| Signals and scheduling | [signals](../src/linux/signal.rs), [scheduler](../src/linux/scheduler.rs) |
| Networking and IPC | [sockets](../src/linux/syscall/socket.rs), [System V shared memory](../src/linux/syscall/shm.rs) |
| System views | [procfs](../src/linux/procfs.rs), [sysfs](../src/linux/sysfs.rs) |

See [differences and limits](deviations.md) for exclusions and
[verification methodology](methodology.md) for interpreting results.
