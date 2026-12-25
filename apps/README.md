# Host applications

| Directory | Cargo package | Executables |
| --- | --- | --- |
| [cli](cli/README.md) | `pvisor-cli` | `pvisor`, `pvisor-replay` |
| [daemon](daemon/README.md) | `pvisor-daemon` | `pvisor-daemon` |
| [shim](shim/README.md) | `pvisor-shim` | `containerd-shim-pvisor-v2` |

`apps/cli` is the default workspace member. Select other applications by package
name, for example `cargo build -p pvisor-daemon`. Shared runtime libraries and
the guest supervisor live under [`crates/`](../crates/).
