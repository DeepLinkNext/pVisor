# Host applications

| Directory | Cargo package | Executables |
| --- | --- | --- |
| [cli](cli/README.md) | `pvisor-cli` | `pvisor` |
| [agent](agent/README.md) | `pvisor-agent` | `pvisor-agent` |
| [replay](replay/README.md) | `pvisor-replay` | `pvisor-replay` |
| [shim](shim/README.md) | `pvisor-shim` | `containerd-shim-pvisor-v2` |

`apps/cli` is the default workspace member. Build the three Unix commands with
`cargo build --locked -p pvisor-cli -p pvisor-agent -p pvisor-replay`. The applications
share private installation checks in `shared/`, not a
Cargo dependency on each other. On Unix, [daemon services](cli/DAEMON.md)
run in separate processes launched through `pvisor daemon`. Shared runtime libraries live under [`crates/`](../crates/).
The guest supervisor lives under [`guest/pvisor-init/`](../guest/pvisor-init/).
