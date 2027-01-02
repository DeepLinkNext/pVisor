# Session, Operation and Execution

A Session keeps a task's identity across attempts. Each Execution owns the live workload, controls and result for one attempt. Retained storage lets a later caller verify that result and review staged files.

See [Sessions and storage](../concepts/sessions.md) for creating and finding Sessions. The CLI retains `run-*` IDs, `run.json` and the Run Bundle filename.

The [single-node daemon](daemon/index.md) manages OpenSandbox-profile `sb-*` sandboxes through VM-only NativeRuntime. Private supervisor records bind each generation to native Session/Execution IDs; sandbox IDs are not public Session IDs. The API does not implement stage/apply, checkpoints or Run Bundle export. Native execution is embedded, but the Session workflow below is not automatically exposed; external orchestration owns cross-host identities.

![Session execution completion and file acceptance are published separately](assets/session-lifecycle.svg)

## Operation: the object being processed

An Operation describes a request against the Session. `session.execute` includes the program, arguments, working directory, effective policy and placement. Other operations control a live VM. Core defines the records and the runtime admits and executes requests.

The Run Bundle records the effective plan and observed result. See [Operations and outcomes](operations-events.md).

## Task identity and storage

The Session ID identifies the task across process exits and restarts. `status`, `apply` and `drop` use it to select the same work. Use `review --details` to inspect the Run Bundle and staged changes.

On Unix, image containers use `Session<ContainerProfile>`. The profile holds image, command and resource settings. Docker commands read a view of the Session. A retry starts a new Execution under the same owner epoch. A new owner changes the epoch, so an earlier owner cannot publish a result for its successor.

`wait`, completed logs and staged-bind review check the selected generation's completion evidence. Each staged mount has its own lease, target and review inventory. Its Bundle describes the sealed file changes and supplies no independent isolation evidence. See [staged binds](../reference/cli.md#container-staged-binds). Windows native containers and containerd tasks keep their own storage and identities.

## Execution records within a Session

Execution identifies one execution by an executor. Each successful `PVisor::start_session` starts one Execution. The private execution flow uses `ExecutionContext` to own preparation, cancellation, cleanup and terminal publication. `Session` retains the durable state across executions.

Admission resolves the driver network configuration once, applies scoped policies and carries that final configuration into Execution preparation. Gateway, explicit proxy and VM networking consume it rather than re-reading the original configuration. Guest workspace overlays require an explicit executor opt-in; executor names are descriptive records, not capability checks. The actual VM network attachment path determines non-bypassable network markers; the backend name is not used for this decision.

Workspace fork creates a file branch from a logical checkpoint; execution fork restores a new Session from a supported machine checkpoint. Both retain lineage, with restoration scope determined by checkpoint kind.

The durable Session service also owns completion publication. `RunningSession` gives the actual Execution join and `Session::finish` to a runtime task; frontends hold a wait adapter. A failed or dropped frontend wait requests cancellation, while accepted completion work continues reconciling and publishing as long as the Tokio runtime remains alive. Runtime shutdown and host-process exit retain their own recovery boundaries.

## Execution timeline

Session lifecycle and live VM controls share one `Execution` owner, selected through `ExecutionContext::execution()` or `ExecutionHandle::execution()`. It owns status, subscriptions, cancellation, SDK controls and Host command dispatch. `ExecutionHandle` waits for completion. Executors report startup and readiness directly to `Execution`.

One state transition function processes admission, dispatch, success, failure and completion facts. Status and pending controls are projections of those facts. Native effects execute outside the state lock, ordered by transition locks, model-wait arbitration and guest idle epochs. At most 32 controls remain pending. Cancellation can proceed during a native wait. Late notifications and replies cannot undo pause, cancellation or terminal publication.

Pending VM controls live only in the execution owner. Accepted controls continue if the caller stops waiting. A confirmed runner rejection preserves healthy state. Unknown results block further controls without blocking cleanup. Losing the owner never triggers automatic retry or transfers pending commands to a new owner.

`status --json` exposes a local revision and bounded progress alongside counts and small observation samples. It excludes full request history and launch plans; see [machine-readable output](../reference/json-output.md#envelopes) for schema 3.

`Execution::snapshot()` reads status and progress together. `subscribe()` publishes the same `ExecutionSnapshot` under the transition lock. Local queries need no socket. The wait coordinator uses Execution's cancellation token. Unreleased automatic pauses and unknown outcomes trigger cancellation.

`Session` owns the durable phase across Executions, with a private state field and typed capture, restore, completion and termination transitions. Storage modules acquire leases and persist the resulting record. Record reads and locked recovery share one completion projection. A stale receipt cannot overwrite a restored successor or restore withdrawn continuation rights. Status queries project the effective `state` once; CLI text and JSON render it without inferring running from liveness. `paused` describes a live VM; `hibernated` describes confirmed native termination.

When enabled, one host instance socket serves the Execution. Same-process queries, workspace inspect and execution capture call the registered owner directly. The owner holds one bounded inspect table and closes it before writable workspace teardown. Accepted capture tasks survive frontend timeout while request receipts, Session locks and suspended-head termination checks remain in force.

## Execution completion {#execution-completion}

An Execution with retained storage confirms its result through `completion.json`. The receipt contains `ExecutionResult` and a BLAKE3 digest of the saved Bundle bytes. Validation checks Session/Execution identity, terminal state, exit code and start/finish times. Execution and Session records reflect that result. A terminal field, Bundle file or process exit alone cannot confirm completion.

For a retained native task, `ExecutionContext` finalizes in this order.

1. Stop managed writers, clean up attachments and check observations; synchronize and seal staged files under the stage contract.
2. Save the Bundle, fixing the result, observations and warnings known during finalization.
3. Write the terminal projection to `run.json` and clear `live_control`. Commit `completion.json` against the saved Bundle.
4. Update the live Execution snapshot. For a managed task the runtime joins the Execution and finishes the attached Session.

A failed receipt write can leave publication uncertain, even after the command exited successfully. Check `ExecutionResult.completion_error` and reconcile the original Execution under its lease before acting. A live terminal status or a diagnostic log line cannot resolve that uncertainty.

After owner exit, when the Execution is no longer held, reads and recovery check its receipt. A valid receipt reconciles the execution record and a Session still targeting that Execution. Old results cannot overwrite a Session that has advanced to another Execution or withdrawn continuation rights. A missing receipt retains the stage and yields Unknown. `review` supplies no unconfirmed execution result; `apply`, `drop` and capture requiring a stopped Execution refuse execution. Corrupt data, digest mismatch or foreign identity returns an error rather than rewriting records to manufacture success.

File acceptance, snapshot publication, optional traces and external services have separate commit points. In-memory execution has no such disk receipt. Readers require the versions in the [records and version matrix](records-and-versions.md#execution-records) and do not migrate earlier formats. See [Failure semantics](failure-semantics.md#reconciliation) for lost-response recovery.

Source entry points: `pvisor/src/execution_context/lifecycle.rs`, `runtime/execution/mod.rs`, `runtime/completion.rs`, `runtime/registry.rs` and `runtime/session_service/views.rs`. Tests in `completion.rs` cover repeated commit, identity/digest checks, missing receipts and state projection. Platform and process-fault coverage require separate acceptance.

## Effect: consequences of execution

### Follow one attempt across records {#result-boundaries}

Suppose a tool changes code and a lockfile, tests both and exits. The reviewer keeps only the code. Use the identity appropriate to each decision:

| Question | Evidence | What changes its scope? |
| --- | --- | --- |
| Did this attempt finish? | For a retained native Execution, its receipt and matching Bundle. For an image container, the owner's result for the selected generation. | A restart selects another Execution. The container name alone cannot identify the old attempt. |
| Which files were reviewed? | The stage inventory and review ID for the chosen workspace or mount. | The inventory changes after a partial apply. Review what remains. |
| Which paths did the reviewer choose? | The preview with requested and required paths, and its selection ID for separate approval. | Expanding the selection requires a fresh decision. A preview does not reserve the target. |
| What reached the project? | The apply batch, its phase and the actual target contents. | A lost response can follow a write. An unrelated editor can change the target later. |
| What passed the tests? | The test command, environment and file view used by that run. | The code-only project lacks the tested lockfile. Run a separate check on the accepted result. |

The [record matrix](records-and-versions.md#ownership) maps these facts to their owners. The [versioned execution proposal](../community/roadmap.md#versioned-execution) would add a reusable identity for a candidate assembled **before** writeback.

For staged files, the current workflow is:

```text
run → confirm completion → review → apply selected files → check target → review remaining changes → apply or drop
```

After a confirmed nonzero exit, staged files can still be useful. The caller runs any target checks separately. [Handle interrupted writeback](../guides/review-apply.md#handoff) before dropping candidates. Drop cannot undo files already applied.

Network requests and external service changes are effects too. File staging neither delays them until approval nor rolls them back.

## Checkpoint: filesystem snapshot

By default, `fork --state workspace` snapshots the upper layer of a stopped staged task. Checkpoints preserve staged files, the conflict baseline recorded in the preimages and lineage. They do not save process memory or external service state, or freeze all lower layers. The manifest is published only after snapshot contents are synced to disk. Embedded callers use `restore_logical_checkpoint(checkpoint, destination_upper, destination_preimages)` to restore files and conflict baselines together.

Native VM `checkpoint --kind execution` seals a consistent CPU, RAM, device and filesystem execution point. Suspend requires the original VM termination receipt; resume retains the Session ID and creates a new Execution, while execution fork creates a new Session and private writable layers. Apply/drop are unavailable while suspended; kill first withdraws continuation rights. See the [CLI reference](../reference/cli.md#full-vm-execution-checkpoints) for profile and compatibility limits.

See [Review and apply](../guides/review-apply.md) for steps and [Capabilities and evidence](../concepts/capabilities-and-evidence.md) for guarantees.
