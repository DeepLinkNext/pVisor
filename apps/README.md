# Host applications

| Directory | Cargo package | Executables |
| --- | --- | --- |
| [cli](cli/README.md) | `pvisor-cli` | `pvisor` |
| [replay](replay/README.md) | `pvisor-replay` | `pvisor-replay` |
| [shim](shim/README.md) | `pvisor-shim` | `containerd-shim-pvisor-v2` |

`apps/cli` is the default workspace member. Build both Unix commands with
`cargo build --locked -p pvisor-cli -p pvisor-replay`. The two applications
share private installation checks and option handling in `shared/`, not a
Cargo dependency on each other. On Unix, [daemon services](cli/DAEMON.md)
run in separate processes launched through `pvisor daemon`. Shared runtime libraries live under [`crates/`](../crates/).
The guest supervisor lives under [`guest/pvisor-init/`](../guest/pvisor-init/).
