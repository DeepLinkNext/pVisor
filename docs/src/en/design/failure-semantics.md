# Failure semantics and retries

pVisor errors must be interpreted alongside their execution phase. Admission rejection, host I/O failure, lost receipts and caller cancellation leave different state. Before retrying, pin the original Session, Execution, request/event ID and target, then distinguish rejection, accepted-but-unknown and completed work. Submitting a new ID bypasses the original reconciliation relationship.

## One execution has several commit points {#commit-boundaries}

![Execution moves from preparation and startup facts through dispatch, cleanup and publication](assets/execution-sequence.svg)

Session prepares file and network resources before dispatch. Cleanup, stage sealing, Bundle and terminal publication continue after executor exit. Apply, capture, snapshot publication and Session-head updates have separate commit boundaries.

A timeout does not prove that a command had no effects. An HTTP peer may have processed a request or a file may have changed. Check [operations and outcomes](operations-events.md) and the [record matrix](records-and-versions.md).

## Choose recovery by failure location {#failure-matrix}

| Failure location | Possible retained state or effects | Reconcile | Retry boundary |
| --- | --- | --- | --- |
| Admission / driver preparation | Workload not dispatched; preparation may have created directories, mounts or sockets | Session cleanup and preparation errors | Resolve resource and capability errors first |
| Post-execution recording or cleanup | Workload ran; upper changes or network effects may exist | Execution, actual exit, Bundle/log and stage completeness | Do not rerun commands automatically to repair records |
| Interruption before completion commit, or uncertain commit | Bundle or terminal execution projection may be saved; a receipt may exist | Original Execution receipt, Bundle digest and identity; establish owner and lease state before reconciliation | Restore projections from a valid receipt; without one retain Unknown and the stage, without rerunning the workload |
| Host CLI timeout, disconnect or cancellation | The Session owner or a caller-side durable operation may have produced effects; cleanup may continue | Pinned Session state, artifacts and original request correlation | Host envelopes supply no generic deduplication; frontend does not automatically retry |
| Trace write failed | No bytes, a partial tail or a complete record may exist | Close writers, reopen and inspect the file | Never repeat external work to repair a trace |
| Uncertain execution capture / suspend / resume / fork receipt | Durable requests, objects, branches or successor Executions may exist | Original request ID, Session head, current Execution and exit/startup receipts | Reuse ID and parameters within that operation's scope; ambiguity may still return Unknown |
| Interrupted apply | Some target files changed; upper may not yet be pruned | Prepared / TargetApplied / Committed ledger and preimages under target lock | Recover the existing batch; do not delete the ledger and repeat everything |
| Incompletely sealed managed stage | Upper or observation logs may be incomplete | Writer shutdown, preimage completeness and seal | Reject apply/reuse; manually adding a seal cannot authenticate remnants |
| Failed VM freeze or mapping transition | CPU, devices and RAM may not form recoverable consistent state | Failed control transaction and runner ownership | Terminate the failed runner; unsupported rejections on healthy VMs follow their API contract |
| Daemon API process restart | Supervisors and VMs may remain alive | Persisted owner, process identity, credentials and actual supervisor | Reconcile ownership first; PID presence or absence alone cannot authorize adoption or recreation |

Operation outcomes, typed Host errors and Session states belong to their own protocols. Rejection cannot erase earlier effects.

## Deduplication scope of each identity {#idempotency}

| Identity | Actual use | Repeated-submission constraint |
| --- | --- | --- |
| Capture entry ID | Correlates requests and responses | File appends are not idempotent |
| Execution lifecycle request ID | Durable request/result correlation for the corresponding Session operation | Capture/suspend/resume/execution fork validate their bound parameters; no exactly-once claim for every command |
| Host envelope `request_id` | Correlates request, response, errors and cancellation | Does not give the transport a durable queue or generic deduplication |
| Checkpoint ID / manifest digest | Identifies saved state or content | Object existence does not prove source termination, Session-head commit or restore startup |

Session retries retain original parameters. A new request ID denotes a new request and cannot safely probe whether the last one succeeded.

## Recovery does not mean redispatch {#reconciliation}

Durable Execution results are reconciled from the [completion receipt](execution-model.md#execution-completion). Terminal execution fields or Bundle existence cannot substitute for a missing receipt. A valid receipt repairs only projections owned by that Execution, without rerunning commands or undoing later Session transitions.

Suspend illustrates separate steps: accepting a request, publishing machine state, confirming source-runner exit and writing a suspended head. A matching Session/Execution/request `ExecutionSuspension` terminal receipt supplies the corresponding termination proof. A snapshot directory or missing PID alone does not justify launching a second VM.

Resume first retains the restore request and destination Execution path. If a repeated request finds uncertain successor records, it returns `EXECUTION_UNKNOWN` instead of launching another VM to obtain success. Error rollback is also conditional: the caller must still own that restore transition, with neither a live successor nor its `run.json`, before restoring previous Session state. Execution that occurred cannot automatically become “never ran”. [Session checkpoint design](session-checkpoint-cli.md#10-当前实现与验收边界) owns the detailed state machine.

[Trace recovery](journal.md#recovery) repairs only an unfinished tail after a valid prefix. [File apply recovery](overlayfs.md#apply-recovery) reconciles durable intent with target state. External editors ignoring the target lock can still conflict.

## Canceling a wait, canceling execution and terminating resources {#cancellation}

`RunningSession` retains Execution join and completion publication for accepted durable Sessions. Frontend loss requests cancellation, but that request, process exit, device shutdown and resource cleanup are different facts. Continued runtime availability is also a prerequisite for asynchronous cleanup to finish.

Callers reconcile terminal state and cleanup before releasing stages, snapshot leases or shared-page references. Cancellation cannot retract bytes accepted by peers; file `drop` only disposes of candidate files. [Isolation mechanisms](isolation.md) defines executor process-control scope; [Freeze and restore](vm-runtime.md#freeze) defines VM failure-stop boundaries.

## Source map {#source-map}

| Entry (under `crates/` unless prefixed with `apps/`) | Owned decisions |
| --- | --- |
| `pvisor/src/execution_context.rs`, `execution_context/lifecycle.rs` | Preparation, dispatch, cleanup and fact publication |
| `pvisor/src/runtime/session_service/managed.rs` | Accepted Execution join, frontend cancellation and terminal publication |
| `pvisor/src/runtime/completion.rs`, `session_service/views.rs` | Result/Bundle binding, projection reconciliation and review boundaries for Unknown |
| `apps/cli/src/host/` | Frontend/owner bootstrap, private cancellation channel, direct durable-operation routing and process cleanup |
| `pvisor/src/runtime/host_transport.rs`, `instance_control.rs` | Recorded endpoint validation, owner commands and response uncertainty |
| `pvisor/src/runtime/registry.rs` | `session.lock`, execution records and the retained internal Overlay control |
| `pvisor-core/src/trace.rs` | Trace framing, failed writes and reopen |
| `pvisor/src/runtime/session_execution.rs`, `runtime/session_service/lifecycle.rs`, `fork.rs` | Durable requests, restore and branch reconciliation |
| `pvisor-overlay-core/src/apply.rs`, `stage.rs` | Forward apply recovery and stage completeness |
| `pvisor-vm/src/handle.rs`, `vmm/mod.rs` | Control transactions, freeze failure and runner-disposition requirements |

