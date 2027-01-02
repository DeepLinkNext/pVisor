# Core architecture

When a worker starts an OCI image with `pvisor run`, the guest kernel executes the tool while the host supplies image data, memory and virtual devices. Separate containers can reuse read-only content without sharing their kernels. A staged bind adds a separate decision about which file changes reach the project.

Sessions organize execution state. Operations describe admitted requests. A retained native task binds its Run Bundle to its completion receipt. An image container records completion per generation. Native host tasks can use the same review machinery without a guest kernel.

Core defines the contracts. The runtime admits requests and provides a handle for status, control and completion.

For the overall diagram and an end-to-end task walkthrough see [Design and internals](index.md). The contracts below cover crate ownership, API boundaries and the host authority path.

## From requirements to backend choices {#backend-selection}

The native executor declares intended controls during admission. A capability plan cannot prove that installation succeeded. Check [observations](../concepts/capabilities-and-evidence.md) after launch. Image guest selection and workspace storage have additional checks:

| Decision | Current implementation | Constraint |
| --- | --- | --- |
| Which guest runs an image? | `pvisor/src/docker.rs` → `select_image_kernel` | On Linux x86-64 a compatible build can prefer the Rust guest (RNGK). Live binds and managed volumes keep automatic selection on Linux for remote file lock negotiation. An explicit kernel selection has its own limits. |
| Which view does a staged guest read? | `pvisor/src/executor/vm/workspace_wal.rs` → `attach` | Eligible RNGK workspaces use a pinned LSM baseline and private write-ahead log (WAL). Keep the source quiet during import. `PVISOR_STAGE_BACKEND=native` selects native staging with live lower access. |
| Can the owner publish the private changes? | `workspace_wal.rs` → `finish`, then the caller's stage completion path | A checkpoint alone is insufficient. Require the boot baseline, the latest acknowledged revision and a confirmed guest exit report. Projection into a private upper does not write the host project. |

Use [the staged bind contract](../reference/cli.md#container-staged-binds) for mount restrictions. The [roadmap](../community/roadmap.md#versioned-execution) distinguishes today's backend checks from the proposed unified plan.

## Definitions and implementation

| Owner | Responsibility |
| --- | --- |
| `pvisor-core` | Operation, policy decisions, Placement, Outcome, validation, file publication and trace framing |
| `pvisor` | Session admission, executor selection, live controls, completion and Unix image containers |
| `pvisor-containers` | Portable catalog and native Windows container execution through WHP |
| `pvisor-overlay-core` | File authorization integration, copy-on-write, preimages, review/apply/recovery/drop |
| `pvisor-overlayfs` | Host FUSE mounts and file operation integration |
| `pvisor-overlaynet` | Network parsing, proxy forwarding and VM networking; enforcement of core policy definitions |
| `pvisor-init` | VM PID 1 and command launch contract |
| `pvisor-gateway` | Optional model protocol routing, conversion and call observation |
| `pvisor daemon` | Separate single-node sandbox admission, durable ownership, native VM supervisor lifecycle and endpoint proxy |
| `pvisor-cli` | Main CLI, cache frontend, Host Session adapters and companion dispatch |
| `pvisor-shim` | containerd Runtime v2 shim (`io.containerd.pvisor.v2`); lifecycle, exec and FIFO/PTY IO for OCI container and optional VM execution tiers |
| `pvisor-vm` | VMs, devices, freezing, snapshots and RAM mappings; uniform api and private platform implementations |
| `pvisor-agent` | Native agent launch and staged host delegation using the adjacent `pvisor` |
| `pvisor-replay` | Independent CLI and replay engine; checks tool receipts and launches managed Sessions through the adjacent `pvisor` |

The [daemon](daemon/index.md) VM-only `NativeRuntime` starts execution through `PVisor::start_session` in independent supervisors and reuses in-process `Execution` for controls on the same live Execution. It retains Execution handles and VMs across API restart; the daemon separately owns SDK authentication, admission and confirmed cleanup. Native Session stage/apply, checkpoint/fork and Gateway interfaces keep separate ownership and are not automatically exposed through runtime reuse.

Core defines Session lifecycle rules and control messages. The runtime owns admission and host sockets. Drivers enforce file, network and isolation policies. The `gateway` feature enables model routing.

## Technical layers and resource ownership {#technical-layers}

![CLI, embedded callers and daemon supervisors use the runtime to reach executors, data services and retained records](assets/system-map.svg)

The CLI and embedded callers submit tasks directly to the runtime. The daemon starts a separate supervisor for each VM so an API restart can leave the workload running. The runtime selects a Host, OCI or VM executor and prepares the file and network services for that Execution. The [VM diagram](index.md) shows how the guest uses host resources.

### Host data services {#host-services}

File paths converge at `FilesystemService`. The Linux Host FUSE adapter and VM virtio-fs entry share OverlayCore authorization, layered lookup, copy-up and preimage semantics. Each entry retains its inode, handle, protocol-permission and queue state. The VM calls the file service directly without an intermediate host FUSE mount. Staged candidates and target workspace files have separate publication points; [Filesystem design](overlayfs.md#filesystem-service) owns write and recovery ordering.

OverlayNet owns connection authorization and forwarding. VM virtio-net delivers Ethernet frames to the host userspace data plane. Explicit proxy and VM NIC attachment have different coverage. Gateway routes model requests, converts protocols and delegates credentials. Ordinary network forwarding does not interpret model messages. See [Network design](overlaynet.md) and [Gateway](gateway.md) for attachment relationships.

The image cache supplies pinned-revision metadata and verified content reads to the file service. The VM owns live mappings and device state; host storage owns image objects, RAM backing, snapshot directories and publication transactions. Cache hits, shared file contents and shared physical RAM pages belong to different layers. See the reference and reclamation rules for [shared image storage](../reference/shared-image-cache.md#local-image-store) and [memory](memory-optimization/index.md).

### State inside a VM {#vm-ownership}

`pvisor_vm::api` accepts configuration and resource ownership. `VmRuntime::run` starts one VM in a dedicated runner and supplies `VmmHandle` through the ready callback. The handle provides control without extending VM lifetime. The caller still supervises the runner, binds file/network resources, and owns snapshot compatibility and persistence.

| State | Owner and collaboration boundary |
| --- | --- |
| Guest processes | `pvisor-init` is Linux PID 1: it launches workloads, reaps descendants and synchronizes visible virtio-fs mounts before reporting exit |
| vCPU and execution control | `pvisor-vm` owns CPU threads, registers, interrupts and the event loop; KVM / HVF adapters remain inside the crate |
| RAM and mappings | `pvisor-vm` manages GPA/HVA, backing and mapping lifetimes; host storage adapters manage referenced files or blocks |
| Virtual devices | The queue owner publishes the used ring; workers and RAM leases keep request buffers valid during processing |
| Freeze and restore | The VM coordinates CPU parking, device draining and the RAM gate; callers save and publish matching machine/file state within the freeze window |

Ordinary pause confirms CPU parking while devices may still access RAM. Full freeze must also handle queues and memory references. Restore validates compatibility, installs mappings/device state while paused, then explicitly resumes. Physical sharing, cold pages and offload depend on platform, backing and profile; they cannot be assumed simultaneously available. [VM design](vm-runtime.md#freeze) and [Environment snapshots](environment-snapshot.md) own call ordering and post-failure state.

Source entry points: `pvisor/src/execution_context/lifecycle.rs`, `pvisor-overlay-core/src/service.rs`, `pvisor/src/image/cache/backend.rs`, `pvisor-vm/src/api.rs`, `handle.rs` and `devices/virtio/`.

## API boundaries {#api-boundaries}

| Crate | Current public boundary | Implementation and resource ownership |
| --- | --- | --- |
| `pvisor-vm` | `pvisor_vm::api`; trait-based use of `VmBuilder` and `VmmHandle` | Private backend, VMM, devices, RAM and platform dispatch |
| `pvisor-overlayfs` | `pvisor_overlayfs::api`; configuration, mount, session and metrics contracts | Private `fs`, `mount` and `observation`; owns neither apply nor Session lifecycle |
| `pvisor-init` | `pvisor_init::api`; pure validation, frame I/O, signal parsing and exit encoding | Private command construction and Linux supervisor; message decoding grants no authority |
| `pvisor-core` | Domain modules and root re-exports | Shared identities, protocols, pure validation and policy definitions; no execution resources |
| `pvisor-overlay-core` | Public modules and root interfaces | File semantics and dual-entry file service |
| `pvisor-overlaynet` | `pvisor_overlaynet::api`; proxy, egress, VM transport and observation traits | Private connectors, peer membership, counters and worker lifecycle; Core owns policy records |
| `pvisor-agent` | `pvisor_agent::api`; `Application` and `CommandLine` | Private native image launch and host adapter |
| `pvisor-replay` | `pvisor_replay::api`; owned requests, one loading/execution trait and result/error records | Private adapters, validation, process supervision and replay trace |
| `pvisor-containers` | `pvisor_containers::api`; catalog and lifecycle traits | Private store, image and native transport implementations |
| `pvisor-shim` | `pvisor_shim::api`; `Shim` and `ShimRuntime` | Private containerd registration, task and VM adapters |
| `pvisor-cli` | `pvisor_cli::api`; `Application` and `CommandLine` | Private parsers, dispatch, terminal and companion handling |
| `pvisor` | Crate root and domain modules | Execution, Session lifecycle and driver coordination |
| `pvisor-gateway` | `serve` at the crate root and domain modules | Protocol conversion, forwarding and delivery coordination |

Import contracts from the owning crate. An `api` module declares public data and trait methods and can re-export opaque owners. State, method bodies, validation, platform dispatch and resource management stay private. Declarations are uniform across supported platforms and features; capability queries and explicit unsupported errors describe actual support.

Stored formats and control envelopes have explicit ownership bindings. See the [record matrix](records-and-versions.md).

## Session control {#session-control}

Live CLI requests go to the Session owner. The owner authenticates the caller,
checks the selected Session and Execution, and dispatches to the live Execution.
The workload receives no control credentials. Workspace snapshots require a
stopped stage. Native VM capture uses a separate execution checkpoint.

### Session owner and request ownership {#host-session-service}

On Unix, `pvisor run --config FILE` uses a terminal frontend and one self-executed owner. They inherit
stdio and exchange cancellation/exit information over a private socketpair. The
owner stays in the original session in a separate process group. Interactive
execution uses the original controlling terminal, with foreground ownership
restored at exit; terminal Ctrl-C may reach the workload directly. Linux makes
the owner the subreaper and retains pidfd-based descendant cleanup.

Before executor entry, the owner binds a private socket and writes `live_control`
to the host-side `ExecutionRecord` in `run.json`. The socket uses this path.

```text
/tmp/pvisor-host-<UID>/sessions/<session-id>/<execution-id>/control.sock
```

Directories are same-UID, non-symlink and `0700`; the socket is `0600`. The record
binds its path to device/inode, protocol, owner PID and starting binary identity.
Clients authenticate peer UID and check the socket identity before and after
connecting. Executors exclude the whole authority root from guest views. Terminal
publication clears discovery; the owner removes only its own socket inode.
Embedded runs publish the same record when storage is retained.

Live status, kill, native VM transitions, execution capture and running inspect
execute in the starting owner binary. Stopped status, review, apply, drop and
inspect run directly in the calling process. Sealed checkpoint restoration/fork
starts a new owner. Apply/drop refuse a valid owner still holding stage. Durable
operations use exclusive `flock` on the Session root's `session.lock`, validated as an
owned `0600` file with one hard link. Its diagnostic record contains the lock
protocol, PID and operation. Unknown Session schemas refuse mutation. Residual owner
metadata can be cleared only after its process dies and no valid control endpoint
remains. Read-only inspect uses stage-declared lower mutability, defaulting to
Mutable for missing or rebound declarations; freshness is not guaranteed.

### Owner control {#owner-internal-control}

An Execution with instance control enabled has one host listener. Local calls select its owner by exact
Session/Execution and stage identity without connecting to that listener. The Execution
task owns registration; its teardown removes discovery even if callers retain
owner references.

| Path | Implementation and ownership |
| --- | --- |
| Workspace control | `instance_control.rs` owns observations and one bounded inspect mount table; `registry.rs` routes local calls directly and external calls through the recorded instance socket. |
| Native execution capture | `session_execution.rs` owns durable receipts and Session locks; local requests call the execution owner directly. Accepted tasks outlive frontend timeout. External requests use the same instance socket. |
| Explicit VM debugging | `--vm-socket` and embedded `host_vm_exchange` remain asynchronous adapters to the same host instance listener, using the shared Host envelope and bounded codec. |

### Wire contract {#host-wire}

The instance contract is named `pvisor-instance-control-4`. Core's version-3 Host
envelopes carry correlation, exact Session/Execution targets and typed results/errors.
`runtime/host_transport.rs` retains newline JSON framing with a 1 MiB frame limit.
The owner admits at most eight connections and uses existing operation locks for
mutations. The public socket receives no terminal descriptors.
Internal CLI DTOs bootstrap only the self-executed owner.

The CLI locates live owners through the recorded socket identity. See the
[record matrix](records-and-versions.md#control-protocols) for the daemon supervisor's separate authority.

### Cancellation and validation limits {#host-limits}

Signal handlers are installed before the owner unblocks SIGINT/SIGTERM/SIGHUP.
The frontend reaps its owner child; the owner handles cancellation, disconnection
and descendants. Linux uses subreaper adoption, `/proc` discovery and pidfds.
macOS retains birth-identity checks and polling: missed reparented orphans are not
guaranteed contained, and numeric signals are not atomic pidfd operations. Loaded
Mach-O UUID verification is not byte-for-byte memory attestation.

Lost responses, timeouts and cancellation can follow accepted effects. The
record-discovery path reports uncertainty and never retries automatically.
On the `--vm-socket` debug path, Ctrl-C does not interrupt the response wait,
and underlying disconnect errors may omit the uncertainty warning.
Reconcile state after a disconnect on either path. Scoped checkpoint receipts
do not provide universal exactly-once delivery.
Transport/process tests do not establish guest correctness or real-VM terminal coverage.

## A production execution path

1. **Admit the request.** `PVisor::session(spec)` validates a `SessionSpec`, selects the executor and builds one effective [Operation](operations-events.md). For example, a workspace deny rule can narrow requested network access. The network driver and executor receive the same resolved configuration. `PVisor::resolve_operation` previews admission without launching a workload or reserving that plan for a future call.
2. **Start the Execution.** Calling `start()` consumes the admitted Session. The runtime assigns an Execution ID, binds the Unix control endpoint when enabled and prepares the drivers. If preparation fails, the runtime cleans up resources such as mounts and sockets. If cancellation has already arrived, it skips `Executor::execute`.
3. **Collect the result.** The executor returns `ExecutorOutput`. `ExecutionContext` coordinates teardown, validates observations and finalizes the result. Retained executions follow the [completion protocol](execution-model.md#execution-completion). File acceptance remains a separate operation.

The admission and dispatch code lives in `crates/pvisor/src/runtime/admission.rs`. See `execution_context/lifecycle.rs` for teardown and `runtime/session_service/managed.rs` for managed completion.

## One lifecycle owner

| Entry | Who waits and publishes state |
| --- | --- |
| `PVisor::start_session(spec)` | Equivalent to admitting and starting the task. The caller owns the `ExecutionHandle`, waits for completion and handles any external registration. |
| `SessionService::prepare_managed` | Checks the continuation configuration against the admitted executor. Starting returns a `RunningSession`. A runtime task joins the Execution and finishes the attached Session. |
| Managed `start_registered` | Also publishes discovery before returning. If registration fails after acceptance, the runtime requests cancellation and waits for cleanup. Effects may already exist. |

Executors supervise the workload. Process and VM executors clean up their managed process groups. OCI execution uses the container runtime's termination interface. See [isolation design](isolation.md) for descendants outside the group and platform gaps.

## Observing execution

`ExecutionHandle::execution()` gives access to one live Execution. Read its snapshot, subscribe to status changes or request cancellation. Updates can coalesce. Wait for completion to learn the result. See [Operations and outcomes](operations-events.md).

## Policy, controls and evidence

Policy, admission plans and completion observations are separate layers. See [Capabilities and evidence](../concepts/capabilities-and-evidence.md) for `ExecutorPlan`/`ExecutorObservations` levels and evidence rules.

Core shares file/network policy evaluation. User, workspace, session and executor baseline policies jointly constrain permissions; a later allow cannot override an earlier explicit deny. pvisor and drivers implement actual authorization, interception and control installation.

## Records and file application

| Record | Question answered |
| --- | --- |
| `session.json` | Which Execution belongs to the Session and which profile governs it? |
| `run.json` | Which executor, resources and live endpoint belong to this Execution? |
| `completion.json` | Which result and exact Bundle bytes have committed together for this Execution? |
| Run Bundle | What are the result, control observations, artifacts and file/network summaries? |
| Gateway status | How many requests are active and what traffic did the proxy observe? |
| Overlay diff/preimages | Which changes await review and what original state must apply check? |

A durable Execution's completion receipt binds its result and Bundle. [Execution completion](execution-model.md#execution-completion) covers commit ordering and reconciliation when a receipt is absent. [Replay design](replay.md) covers native agent trajectory recovery.

Review staged files before applying them. OverlayCore validates targets, persists apply intent, updates files and recovers. A batch is not an atomic filesystem transaction. See [Capabilities and evidence](../concepts/capabilities-and-evidence.md) for `apply`/`drop`/checkpoint recovery and irreversible effects; see [Review and apply](../guides/review-apply.md) for the workflow.
