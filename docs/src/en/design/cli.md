# pVisor command model

`pvisor run [OPTIONS] IMAGE [COMMAND] [ARG...]` follows Docker's argument order. Each image container has its own VM. On Unix, the same parser accepts `@host`, `@root` and [file inputs](../reference/cli.md#run-task). A target ends option parsing. Missing containers never trigger a Host launch. See the [execution model](execution-model.md) for identity and ownership.

## Selecting an execution path

`SessionConfig.task` maps to the `[run]` TOML table. Configuration files must be passed explicitly.

The bare command form selects the same offline, staged VM as `run @root` on Linux x86_64/KVM. Both use a live host root, including readable credentials. Neither falls back to host execution:

```bash
pvisor -- /bin/pwd
pvisor run @root /bin/pwd
```

Use `pvisor run --config FILE -- COMMAND` for a native task. Task options before a bare `--` are rejected rather than switching from a VM to the host.

`--stage PATH` retains the changeset in that directory. An ordinary host Session without staging writes directly to the workspace. `--safe` retains staged workspace changes by default; see [Staging and storage](../reference/cli.md#暂存与存储). The selected host or VM provider records actual capabilities and limits in the Run Bundle.

Common controls grouped by purpose:

| Purpose | Options | Result |
| --- | --- | --- |
| Filesystem | `--safe`, `--stage`, `--mount SOURCE[:TARGET]:read\|stage\|write`, `--access PATH-GLOB:deny\|warn` | Stage changes when requested and declare path permissions |
| Runtime | `--vm`, `--rootfs` | Select a VM or configure `run.executor` in TOML; rootfs does not select the executor |
| Network | `--overlaynet-deny-all`, `--overlaynet-allow`, `--overlaynet-limit` | Request deny, allowlist or rate limits |
| Gateway | `--gateway-mode` | Configure model forwarding in `[[gateway.routes]]` without recording dialogue |
| Limits | `--timeout`, `--memory`, `--max-processes`, `--max-open-files` | Limit an Execution where supported by its provider |
| Configuration | `--config`, `--spec`, `--name`, `--pass-env` | Supply SessionConfig/prepared SessionSpec, identity and explicit environment variables |

Provider selection preserves the Session contract while changing each capability's enforcement mechanism. Final evidence records dimensions separately.

## Inspect and decide

On Linux, start in a project without a `result.txt` file and choose a fresh stage outside the project. These commands leave the host file untouched.

```bash
task=$(mktemp)
printf '[run]\nexecutor = "host"\n' > "$task"
pvisor run --config "$task" --stage ../stage-demo -- /bin/sh -c 'printf "ready\n" > result.txt'
pvisor review ../stage-demo --diff
pvisor inspect --files ../stage-demo -- cat result.txt
pvisor apply ../stage-demo --path result.txt --dry-run --diff
```

`review` combines the historical Bundle with a fresh look at the staged files. `inspect --files` runs a command in a read-only view. The final command previews the writeback.

To accept the file, repeat the last command without `--dry-run --diff`. Other staged changes remain pending. To discard the pending changes, use `pvisor drop -i ../stage-demo`. Both operations require a confirmed stopped task. Dropping changes preserves the task record and checkpoints.

## Checkpoint and fork

By default, `fork` creates a logical filesystem checkpoint of a stopped Session before launching the child; see [Execution model](execution-model.md) for scope:

```bash
pvisor checkpoint create last --request-id before-refactor --json
pvisor checkpoint list last --json
pvisor fork last --state workspace --stage ../stage/branch -- codex
```

Workspace checkpoints require the staged task to stop first.

## Configuration precedence

`--config` loads a TOML `SessionConfig` instead of personal Agent defaults. The command
after `--` replaces `run.command`. The CLI resolves the program, executor and
Gateway routes before applying the safe preset directly to `SessionConfig`. Explicit
CLI settings override preset and file defaults. File rules append unless cleared.
Only `--vm` overrides `run.executor` (default
`host`). Image, rootfs and resource options configure the selected executor.

`--spec` takes a prepared JSON `SessionSpec` and bypasses configuration merging.
It requires `--result-file` and permits only `--stage` in addition.

The public workflow is simple: start a Session, inspect evidence, then decide what to do with staged effects. See [Executors](../guides/executors/index.md) for provider behavior and [CLI reference](../reference/cli.md) for all options.

## Core commands and service boundaries

The built-in `pvisor daemon` command launches separate processes for the manager, memory pool, cache worker and VM supervisors using the same executable. Ordinary tasks do not require a running daemon. `pvisor agent` and `pvisor replay` dispatch to the adjacent `pvisor-agent` and `pvisor-replay` executables, respectively. See the [CLI reference](../reference/cli.md) or `pvisor help COMMAND`.

| Responsibility | Entry |
|---|---|
| Task lifecycle and branches | `run --config`, `status`, `kill`, `suspend`, `resume`, `fork` |
| Inspect, review and accept file changes | `inspect --files`, `review`, `apply`, `drop` |
| Immutable Session checkpoints | `checkpoint` |
| Trajectory replay | `replay` |
| Local sandbox lifecycle | `pvisor pull` / `daemon start --sandbox-server --sandbox-image` and partial OpenSandbox/E2B APIs |
| Immutable image cache | Rust CacheClient; `pvisor daemon start --cache-server` |
| Optional daemon-owned shared pages | `pvisor daemon start --memory-pool` for local runs; `pvisor daemon start --sandbox-server --memory-pool` for sandbox deployments |

Use `status` for lifecycle queries and `review` for changes and evidence. Session operations are top-level commands, without a `session` command layer.

Native execution capture, restoration and storage management use Session commands, with support determined by the VM profile. The parser rejects unknown command names before Session creation or workload execution.

```bash
pvisor daemon --help
pvisor image publish --help
pvisor daemon start --help
```

Use `pvisor daemon` directly for sandbox lifecycle and optional pool ownership. Cache and replay remain separate from Session commands; replay companion lookup reports missing tools explicitly. The daemon CLI constructs the native VM runtime and dispatches supervisors, with synchronous internal VM dispatch before Tokio. The separate pressure service requires explicit enrollment for caller-owned VMs. See [managed container memory](../guides/infrastructure/lifecycle.md#container-memory). Packaging does not expose staging/checkpoint APIs or automatically acquire node resources.

Tools come from a static table and only a trusted installation directory; discovery neither searches PATH nor executes companions. The directory/executables belong to the current user or root, must not be group/world writable, and reject symlinks. Unix `exec` preserves argv, stdio, signals and exit codes. Tool `--help`/`--version` arguments pass through unchanged, and tools cannot shadow Session commands. See the [daemon architecture](daemon/index.md) and [operations](daemon/operations.md) for sandbox deployment and native resource budgets.

The default build excludes Gateway. Use `--features gateway` for model routing; wheel builds enable it. Without this feature, OverlayNet still authorizes and forwards ordinary explicit proxy traffic, and the CLI rejects `--gateway-mode route`.

`spawn` starts a terminal frontend and one Session owner. Live controls execute in that
owner through its recorded private socket; stopped operations execute in the
caller under `session.lock`. Ordinary commands discover endpoints from the Session.
`--vm-socket` is a debug override and requires the two explicit identity flags.
Live VM flags remain command-local; pause/offload conflict and `--vm-ram-file`
requires offload. Live resume continues the same Execution, while stopped resume
restores a sealed checkpoint. See the [CLI reference](../reference/cli.md#vm-instance-control).

Embedded callers use `ExecutionHandle::execution()` for status, subscriptions and cancellation, and `ExecutionHandle::wait()` for completion. See [Session control](architecture.md#session-control) and [Operations and outcomes](operations-events.md).

See [Session checkpoint support](session-checkpoint-cli.md#10-当前实现与验收边界) for workspace and native VM capture and restoration. [Environment snapshots](environment-snapshot.md) explains the storage SDK.

Help, version and doctor queries return without startup logs. Execution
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
checks. Instance control uses `pvisor-instance-control-4`, independently of caller
binary digest. File inputs to `run` and the legacy `spawn` command share the same task request.
Native task launches, `fork` and `resume` bootstrap the same-binary owner. Other Session
commands run directly or send instance-protocol commands to that owner.
Core owns shared Host envelopes and supervisor definitions.
See [owner lifecycle](architecture.md#host-session-service) and
[owner control](architecture.md#owner-internal-control).

`session/args.rs` and `session/config.rs` parse and merge launch options. `session/spawn.rs` starts configured Sessions; `session/spec.rs` runs prepared JSON without reapplying defaults. `session/layout.rs` resolves workspace and storage paths. `session/execution.rs` wires drivers, reports executor outcomes and waits for completion. `session/fork.rs` handles workspace branches and native execution restoration. `runtime/session_execution.rs` owns durable Session state, request receipts and native terminal acknowledgement; it does not infer suspension from a saved filesystem.

Lazy image ownership separates host FUSE mounts from VM direct backend attachments. VM preparation returns a direct attachment; host mount teardown cannot run on that attachment. See [Gateway](gateway.md) for model routing.
