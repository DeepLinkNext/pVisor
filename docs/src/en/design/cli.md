# pVisor command model

On Unix, `pvisor run IMAGE` creates a container-profile Session with its own VM and `pvisor spawn` creates a task-profile Session. `status`, `kill --session`, `inspect --files`, `fork`, `apply` and `drop` operate on Sessions directly; `replay` creates a Session from a trajectory. Docker resource lookup never falls back to a task. See [Execution model](execution-model.md) for Session, Run and Execution. Internal records still use Run and configuration still uses `RunConfig`. Configuration files must be passed explicitly; they are not implicit project policies.

## Start with spawn

The bare command form selects the same offline, staged VM as `run @root` on Linux x86_64/KVM. Both use a live host root, including readable credentials. Neither falls back to host execution:

```bash
pvisor -- /bin/pwd
pvisor run @root /bin/pwd
```

Use `pvisor spawn -- COMMAND` for a native task. The legacy form with native task options before `--` still selects `spawn`. Global `--feature` alone does not select a native task.

`--stage PATH` retains the changeset in that directory. An ordinary host Session without staging writes directly to the workspace. `--safe` retains staged workspace changes by default; see [Staging and storage](../reference/cli.md#暂存与存储). The selected host, container or VM provider records actual capabilities and limits in the Run Bundle.

Common controls grouped by purpose:

| Purpose | Options | Result |
| --- | --- | --- |
| Filesystem | `--safe`, `--stage`, `--mount SOURCE[:TARGET]:read\|stage\|write`, `--access PATH-GLOB:deny\|warn` | Stage changes when requested and declare path permissions |
| Runtime | `--executor host\|container\|vm`, `--rootfs`, `--container-image` | Select provider and rootfs |
| Network | `--overlaynet-deny-all`, `--overlaynet-allow`, `--overlaynet-limit` | Request deny, allowlist or rate limits |
| Gateway | `--gateway-mode`, `--gateway-route`, `--gateway-level` | Configure routes and optionally capture model traffic |
| Limits | `--timeout`, `--memory`, `--max-processes`, `--max-open-files` | Limit an Execution where supported by its provider |
| Configuration | `--config`, `--spec`, `--name`, `--pass-env` | Supply RunConfig/prepared RunSpec, identity and explicit environment variables |

Provider selection preserves the Run contract while changing each capability's enforcement mechanism. Final evidence records dimensions separately.

## Inspect and decide

A completed Session remains a record. Staged effects require explicit acceptance or discard:

```bash
pvisor review last
# Compatibility entry: pvisor status --review last
pvisor inspect --files last -- git status --short
pvisor apply last --path src
pvisor apply last --include 'tests/**' --exclude 'tests/generated/**'
pvisor apply last --all
# 或：pvisor drop last
```

`review` and `status --review` explain the historical Run Bundle's execution evidence and reread staged changes in the selected workspace; `inspect --files` runs a command in the read-only Session view; `apply` commits selected paths and retains the rest; `drop` discards remaining file changes while preserving the Session and checkpoints. Both require an explicit Session and a confirmed stopped terminal state. Reset creates a new stage generation so old metadata cannot overwrite a new decision.

## Checkpoint and fork

By default, `fork` creates a logical filesystem checkpoint of a stopped Session before launching the child; see [Execution model](execution-model.md) for scope:

```bash
pvisor checkpoint create last --request-id before-refactor --json
pvisor checkpoint list last --json
pvisor fork last --state workspace --stage ./stage/branch -- codex
```

Embedded callers can use the cooperative AgentCtl protocol to quiesce participating sessions before checkpointing.

## Configuration precedence

`--config` loads a TOML `RunConfig` instead of personal Agent defaults. The command
after `--` replaces `run.command`. The CLI resolves the program, executor and
Gateway routes before applying the safe preset directly to `RunConfig`. Explicit
CLI settings override preset and file defaults. File rules append unless cleared.
Only `--executor` or its VM shorthand `--vm` overrides `run.executor` (default
`host`). Image, rootfs and resource options configure the selected executor.

`--spec` takes a prepared JSON `RunSpec` and bypasses configuration merging.
It requires `--result-file` and permits only `--stage` and `--executor host` in addition.

The public workflow is simple: start a Session, inspect evidence, then decide what to do with staged effects. See [Executors](../guides/executors/index.md) for provider behavior and [CLI reference](../reference/cli.md) for all options.

## Core commands and service boundaries

Root help separates Docker-compatible commands from Agent Commands. The latter include Session operations, the built-in `pvisor daemon` command and the installed `replay` companion. The manager, memory pool, cache worker and VM supervisors run as separate processes using the same `pvisor` executable. Ordinary Sessions do not require a running daemon. See the [CLI reference](../reference/cli.md) for the command list and `pvisor help COMMAND` for options.

| Responsibility | Entry |
|---|---|
| Session lifecycle and branches | `spawn`, `status`, `kill --session`, `suspend`, `resume`, `fork` |
| Inspect, review and accept file changes | `inspect --files`, `review`, `apply`, `drop` |
| Immutable Session checkpoints | `checkpoint` |
| Trajectory replay | `replay` |
| Local sandbox lifecycle | `pvisor pull` / `daemon start --sandbox-server --sandbox-image` and partial OpenSandbox/E2B APIs |
| Immutable image cache | Rust CacheClient; `pvisor daemon start --cache-server` |
| Optional daemon-owned shared pages | `pvisor daemon start --memory-pool` for local runs; `pvisor daemon start --sandbox-server --memory-pool` for sandbox deployments |

`status --review` is a shortcut; `review` is the detailed review entry. Session operations are top-level commands, without a `session` command layer.

Native execution capture, restoration and storage management use Session commands, with support determined by the VM profile. Unknown command names fail during parsing. `pvisor ctrl`, `pvisor ctrl --help` and `pvisor help ctrl` are rejected. To run a workload named `ctrl`, use `pvisor spawn -- ctrl`.

```bash
pvisor daemon --help
pvisor image publish --help
pvisor daemon start --help
```

Use `pvisor daemon` directly for sandbox lifecycle and optional pool ownership. Cache and replay remain separate from Session commands; replay companion lookup reports missing tools explicitly. The daemon CLI constructs the native VM runtime and dispatches supervisors, with synchronous internal VM dispatch before Tokio. The separate pressure service requires explicit enrollment for caller-owned VMs. See [managed container memory](../guides/infrastructure/lifecycle.md#container-memory). Packaging does not expose staging/checkpoint APIs or automatically acquire node resources.

Tools come from a static table and only a trusted installation directory; discovery neither searches PATH nor executes companions. The directory/executables belong to the current user or root, must not be group/world writable, and reject symlinks. Unix `exec` preserves argv, stdio, signals and exit codes. Tool `--help`/`--version` arguments pass through unchanged, and tools cannot shadow Session commands. See the [daemon architecture](daemon/index.md) and [operations](daemon/operations.md) for sandbox deployment and native resource budgets.

The default core build excludes Gateway. Use `--features gateway` for capture; wheel builds enable it. Without capture, OverlayNet still authorizes and forwards ordinary explicit proxy traffic. Requesting uncompiled capture or Gateway debug capabilities returns an error.

`spawn` starts a terminal frontend and one Session owner. Live controls execute in that
owner through its recorded private socket; stopped operations execute in the
caller under `session.lock`. Ordinary commands discover endpoints from the Session.
`--vm-socket` is a debug override and requires the two explicit identity flags.
Live VM flags remain command-local; pause/offload conflict and `--vm-ram-file`
requires offload. Live resume continues the same Execution, while stopped resume
restores a sealed checkpoint. See the [CLI reference](../reference/cli.md#vm-instance-control).

Embedded callers use `RunHandle::execution()` for status and cancellation, and `RunHandle` for checkpoints and Event subscriptions. Session owns Execution lifecycle; Guest AgentCtl retains workload cooperation duties, isolated from Host authority. See [Host and Guest AgentCtl](architecture.md#host-agentctl) for protocol compatibility, cancellation and upgrade limits. See [Core architecture](architecture.md) for execution/terminal handling and [Operation and Event](operations-events.md) for records/failures.

See [Session checkpoint support](session-checkpoint-cli.md#10-当前实现与验收边界) for workspace and native VM capture and restoration. [Environment snapshots](environment-snapshot.md) explains the storage SDK.

Help, version and feature queries return without startup logs. Execution
commands emit `process.entry` and `cli.parsed` only after parsing, before Session
request dispatch. The marker names do not establish a measurement of complete
process-entry or argument-parsing overhead.

## Implementation ownership {#implementation-ownership}

In `apps/cli/src/`, `host/protocol.rs` defines typed bootstrap messages and
`session/live_vm.rs` validates live VM options. `host/frontend.rs` routes requests
and launches the owner in `host/owner.rs`. `host/process.rs` manages process
trees and terminal handoff; `host/executable.rs` verifies executable identity
with `host/macho.rs` checking loaded and on-disk Mach-O UUIDs on macOS.
`runtime/host_transport.rs` shares private paths, bounded newline JSON and peer
checks. Instance control uses `pvisor-instance-control-3`, independently of caller
binary digest. Only `spawn`, `fork` and `resume` bootstrap the same-binary owner;
other commands execute directly or send
instance-protocol commands to it.
Core owns shared Host envelopes and supervisor definitions.
See [owner lifecycle](architecture.md#host-session-service) and
[owner control](architecture.md#owner-internal-control).

`session/args.rs` and `session/config.rs` parse and merge launch options. `session/spawn.rs` starts configured Sessions; `session/spec.rs` runs prepared JSON without reapplying defaults. `session/layout.rs` resolves workspace and storage paths. `session/execution.rs` wires drivers, reports executor outcomes and waits for completion. `session/fork.rs` handles workspace branches and native execution restoration. `runtime/session_execution.rs` owns durable Session state, request receipts and native terminal acknowledgement; it does not infer suspension from a saved filesystem.

Lazy image ownership separates host FUSE mounts from VM direct backend attachments. VM preparation returns a direct attachment; host mount teardown cannot run on that attachment. Gateway persists canonical events and excludes drafts before actor dispatch.
