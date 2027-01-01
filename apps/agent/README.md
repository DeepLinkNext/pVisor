# pVisor agent companion

Build the Unix pair with `cargo build --locked -p pvisor-cli -p pvisor-agent`
or use `mise run build -- debug product` for the full product. Keep the
executables together. `pvisor agent --help` checks dispatch without launching a VM.

| Command | Execution and project writes |
| --- | --- |
| `pvisor agent codex` | Starts native Codex in a Linux VM. The current directory is mounted read-write. Use a trusted project. |
| `pvisor agent delegate codex "Fix the tests"` | Uses signed-in host Codex and Node.js 22.19+. Delegated operations run in an offline VM. Review staged changes before accepting them. |

Native Codex builds its versioned image on first use and keeps its login in
`pvisor-codex-home`. Use `pvisor agent codex -- login --device-auth` to sign in.
`pvisor agent codex --help` is local; `pvisor agent codex -- --help` runs the
image's CLI. Native execution does not use the staged adapter.

For staged work, put `--image IMAGE`, `--review [ID]`, `--resume [ID]` or
`--history` after `pvisor agent delegate codex`. The former top-level `codex`
command has been removed. Do not use the native command as a substitute for
staging. See the [Codex guide](../../docs/src/en/guides/agents/codex.md).

## Implementation

`pvisor_agent::api` exposes `Application` and its process-entry trait
`CommandLine`. The companion checks the adjacent `pvisor` using
`apps/shared/installation.rs`. Neither application links the other. Native
launch replaces the process with `pvisor run`; delegation unpacks the matching
[adapter](../../plugins/README.md) and sets `PVISOR_PLUGIN_BINARY` for Node.

The private `project-image` command serves `pvisor onboard`. On success its
stdout is JSON: `null` for no inferred profile or missing Node.js, otherwise
`{"image":"rust:slim","store":null}` with an optional cache directory in
`store`. Other failures stop setup. The CLI can run the Alpine demo without
the companion; `onboard --demo` skips discovery.

Run `mise run test -- pvisor-agent`, `mise run test-doc -- pvisor-agent` and
`mise run test-agent-plugins`. The command fixtures check routing, not guest
execution or model access.
