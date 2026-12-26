# Host applications

| Directory | Cargo package | Executables |
| --- | --- | --- |
| [cli](cli/README.md) | `pvisor-cli` | `pvisor`, `pvisor-replay` |
| [shim](shim/README.md) | `pvisor-shim` | `containerd-shim-pvisor-v2` |

`apps/cli` is the default workspace member. On Unix, [daemon services](cli/DAEMON.md)
run in separate processes launched through `pvisor daemon`. Shared runtime libraries and
the guest supervisor live under [`crates/`](../crates/).
