# pvisor-core

Core definitions for pVisor operations and external interactions. pVisor owns scheduling and execution.

| Module | Responsibility |
| --- | --- |
| `operation` | Operation input, policy decisions, ordered Placement, Outcome and observations |
| `trace` | Unix JSONL framing for Replay observations |
| `persistence` | Unix atomic file replacement and directory sync |
| `execution` | Execution input, identities, capability plans and results |
| `policy`, `network` | Shared authorization definitions and pure evaluation |
| `session` | Session identity, task admission, container transitions, process ordering and scoped policy |
| `host_protocol` | Versioned Host envelopes, target/correlation validation, `HostVmCommand`/`HostExecutionResult` and typed private supervisor contracts |
| `overlay` | Review/apply records, preimages and local inspection messages |
| `audit` | Approval request/decision contracts and injected approval channel |
| `cpu`, `memory` | Native CPU QoS, usage and memory observation contracts; not scheduler reservations |

Operation version 2 defines `session.execute`, `session.pause`, `session.resume`, `session.offload`, `session.checkpoint` and `session.suspend`. Placement records execution decisions.

`ControlController::authorize` returns one `ControlDecision` per request.
`ControlRequest::decide` rejects contradictory effects and reasons for another
resource. A decision does not imply dispatch or completion.

`TraceFile` validates `pvisor.trace/6` headers and line positions. It can
truncate a bounded incomplete tail, never a corrupt complete line. It does
not deduplicate submissions or keep a graph. `TraceFile::visit` reads a
consistent prefix one record at a time under the writer lock; the visitor
must not reenter the same trace. Do not reuse v5 state.

The runtime owns executors and lifecycle resources. Filesystem and
network drivers own mounts and network resources. Embedding callers supply
Core's injected approval channels. Core does not start processes or open
control sockets. Policy evaluation does not itself prove enforcement.
`SessionState::container_transition` checks phase order for Unix and WHP.
The owner must separately fence the generation, verify leases and publish
the outcome. `SessionProcess` covers one init or attached process, not a cold
restart. `host_protocol::supervisor_state` projects a confirmed VM observation;
transport failure never proves resource absence.

`SessionSpec.invocation` is a `ProcessInvocation`. Prepared JSON specs require
`"kind": "process"` in `invocation` regardless of the selected executor.
Executor records distinguish `process` (Host), `virtual_machine` (including
OCI images run in a VM) and `container` (forwarded to an external OCI runtime).
The reserved `wasm` and `remote` executor kinds and `wasm` isolation kind have
been removed. Records from custom executors using those values fail to decode;
use the original reader to inspect them. No other execution kind is substituted.

Non-test Rust code denies direct `unwrap`/`expect` through crate-root Clippy
lints. Test assertions and non-panicking fallbacks remain allowed. This guard
does not rule out other panic sources or change the existing public interfaces.
There are no crate-specific feature variants; platform-gated branches still
require separate platform validation.

The in-repository CLI and runtime do not install an approval channel; the CLI
rejects Ask file policies rather than offering interactive approval. The public
`audit::AuditChannel` contract is an embedding extension: an embedding caller
must explicitly implement and install it and own its transport and caching.
Without a channel, approval requests deny and ordinary Ask file-access checks
fail closed; Warn checks still emit a warning and permit access. This extension
does not mean interactive approval is supported by the shipped CLI or runtime.

`SessionLifecycle` binds a Session ID to its phase. Task admission checks the requested identity before opening endpoints. Container transitions validate the current phase. Shim tasks use single-process ordering. Native adapters retain leases, generation checks and resource ownership.

The [Session control protocol](src/host_protocol.rs) uses version 3 request/response envelopes with request correlation, optional Session/Execution/generation targets and a common 1 MiB JSON payload limit. Pure validation bounds correlation/target identities to 1–256 bytes and rejects control characters; it neither authenticates nor resolves a target. Private supervisor commands require explicit Session, Execution and generation binding at the endpoint, with namespace owner and secret credentials separate from public host authentication tokens.

`HostVmCommand` (`Pause {}`, `Resume {}`, `Offload { file }`, `Status {}`) and
`HostExecutionCommand` share `HostExecutionResult` (`status`, `value`).
There is no `Load` wire operation: `--vm-load` selects `Resume`.
Transport, peer authentication and runtime controls remain outside Core.
`pvisor::host_vm_exchange` exchanges typed Host request/response envelopes for embedded callers.

Supervisor command variants reject unknown fields, including parameterless
inspect/pause/resume/terminate operations. This strict wire-shape check does not
replace endpoint authentication or target binding.

The Docker frontends share `parse_container_memory_mib` for binary memory
sizes. `guest_kernel::VmShape` carries vCPUs and MiB from admission to boot.
`guest_kernel::GuestKernel` defines the node and runner selector and
native kernel sizing checks. The VMM checks platform support before boot.

## Local resource contracts

`execution::ExecutionProfile` is a typed execution request shared by frontends and
embedded callers. `RuntimeConfig.profile` defaults to `Default`; `Safe` requires
runtime sandbox admission before execution. Network non-bypassability is checked
separately through `PolicyMode::Enforce` and executor installation observations.

Core defines native CPU QoS and telemetry through `cpu`, `memory` and execution
contracts, not distributed scheduling or admission. Local image/RAM
ownership and snapshot implementation belong to `pvisor`. The separate
`pvisor daemon` owns node-local sandbox admission and lifecycle.

Cgroup observation directories use Linux path syntax even when validated on a
Windows host. Snapshot stores and live RAM backing files instead use the local
host's absolute-path rules. Execution-bound file-policy preparation is portable.

```sh
mise run test -- core
```

`tests/network_contracts.rs` checks address matching, request-scoped grants and
controller recovery without sockets or VMs.

```sh
mise run test -- pvisor-core -- --test network_contracts
mise run test -- pvisor-core -- --test network_contracts -E 'test(addresses::)'
```

[Operation and Event design](../../docs/src/zh/design/operations-events.md) · [System architecture](../../docs/src/zh/design/architecture.md)

Cloning `NetworkPolicy` shares the immutable compiled rules. A one-time grant
compiles an independent policy without changing other requests.

`NetworkPolicy::allows_unrestricted_packets` is a conservative admission predicate
for packet transports that cannot enforce proxy flow/port rules or bandwidth
budgets. It accepts only unrestricted effective policy; it does not authorize a
custom controller or prove that a driver installed controls. The peer transport
and owning runtime remain responsible for packet and lifecycle enforcement.

IP grants, explicit denials and resolved-address checks treat IPv4 and its
IPv4-mapped IPv6 representation as the same destination, including exact and
CIDR rules in either representation. Native IPv6 and IPv4-compatible IPv6 are
not converted to IPv4. Matching leaves the original connection address intact;
port and transport restrictions still apply.

An audit grant derives a request-scoped policy from the canonical capability;
it retains explicit denies and bandwidth limits, and does not mutate the source
policy or authorize other hosts, ports, transports, or private DNS results.
For scoped capabilities this narrowing applies to every layer and the fallback:
existing allow rules and default-allow behavior do not widen the temporary grant.
Approval request hosts must be exact hostnames or IP literals. Wildcards and
CIDRs are policy expressions, not single destinations, and cannot be approved
as request hosts.

Network evaluation normalizes the logical host and parses its IP once per
controller evaluation, sharing the result across allow/deny rules and scopes.
Rule filtering uses one pass without intermediate collections and preserves
host/port/transport/address denial precedence. `NetworkPolicy::authorize` still
enforces preflight before the injected controller; no decision is cached across
requests or DNS addresses.

## Stage durability

`overlay::ApplyRecord` requires an explicit transaction `state` and a supported
schema: 2 for ordinary writeback or 3 for project-scoped writeback. A missing
phase is invalid, not evidence that the batch committed.

`overlay::StageDurability` defaults to `Checkpoint`; `Strict` additionally persists
first-mutation observations. Explicit `Ephemeral` omits the automatic completion
data drain and offers no durable stage, apply, checkpoint or execution reuse.
It retains isolation, observation records and workload-requested synchronization.
This setting is not a global switch for all runtime or audit persistence.

### Optional stage observation recording

`StageRecording::{On, Off}` is serialized as `on`/`off`; omission defaults to
`On`. `OverlayConfig.recording = Off` requires `StageDurability::Ephemeral`.
It disables only per-file observations for apply/recovery. Normal file I/O,
access checks, explicit fsync, execution results and audit records remain.

`overlay::LayerMutability` owns the portable lower stability record shared by VM
and Overlay; it does not depend on a host filesystem implementation.

## Suspension receipt validation

`operation::ExecutionSuspension::from_result` accepts native hibernation evidence
only when a Hibernated `ExecutionResult` has no guest exit/failure and its checkpoint
binds the same Session and Execution. The request and checkpoint identities retain
their byte-length and shape constraints. Validation does not authenticate the
producer, resolve the snapshot store or implement completion/outbox persistence.

`tests/suspension_receipt_recovery.rs` uses caller-owned fake files to exercise
close/reopen, every JSON truncation boundary and generated mismatched receipts,
with explicit valid boundary controls. It preserves failed fixtures; successful
fixtures are deleted only after assertions. `PVISOR_CHAOS_FIRST_SEED` and
`PVISOR_CHAOS_SEED_COUNT` select a finite reproducible interval (default 8 seeds,
maximum 65536). These checks cover Core's parse/validation/serialization
contracts, not VM suspension or runtime crash recovery.

## Completion persistence diagnostics

`ExecutionResult.completion_error` is an optional return-time diagnostic distinct from
workload `state`, `exit_code`, timestamps and `failure`. `CompletionPhase` locates
the execution projection, receipt or owner task; `CompletionPublication` distinguishes
Rejected from Unknown for that step, not for the workload's external effects.
When present, reconcile retained execution state; do not rerun the workload even
if its own failure was marked retryable. Missing fields in older records default
to None. Absence is not a durability guarantee for volatile executions.

VM transports select `ResolvedAddressPolicy::VmEgress` after resolution. It
rejects the VM hard-denied addresses even under Public policy, with the existing
logical-host connector alias exception. Direct TCP and the execution's HTTP /
CONNECT proxy use this same check; ordinary host proxies retain their existing
resolved-address policy. An unresolved VM address cannot be authorized here.
