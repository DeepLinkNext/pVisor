# Operations and outcomes

## What runs

Use `PVisor::resolve_operation` to preview a task without dispatching it. Admission resolves the plan for the actual launch. When investigating a retained task, read its own `operation` in the [Run Bundle](../reference/run-bundle.md). Arguments and paths may contain sensitive information.

| Operation v2 field | Meaning for a task |
| --- | --- |
| `run_id` | Session ID on the wire. Use the Execution ID to distinguish attempts within a Session. |
| `kind` | `op` is `session.execute`. The inputs are `program`, `args` and optional `cwd`. |
| `context` | Principal, scope, policy mode and executor binding |
| `placements` | VM layer for a VM task, followed by the overlay layer when the runtime supplies a stage |
| `rules` | Decisions with IDs such as `session.execute`, `fs.stage` and `net.aggregate` |

## What happened

Use `Execution::snapshot()` for current state and `Execution::subscribe()` to follow changes. Updates can coalesce. To get the result, call `ExecutionHandle::wait()` and check `ExecutionResult.completion_error`. The [completion receipt](execution-model.md#execution-completion) binds a persisted result to its Bundle.

Three parts of the Bundle answer different questions.

- `operation` describes the plan. A rule here does not prove that the executor installed a control.
- `executor_observations` records which controls the executor installed.
- `run_observation` reports the outcome and measured activity. The runtime validates this observation against the plan. Match counters by rule ID. A zero is a measured count. A missing observation or a null counter leaves the value unknown.

For example, a proxy can allow a request and then fail to connect. The network snapshot contributes to `net.aggregate`, leaving `succeeded` unset. The failure count takes the larger of the general and TCP connect failure counts because they can overlap. Aggregate counts cannot identify which allowlist rule matched.

[Gateway capture and replay files](journal.md) record model traffic and continuation boundaries separately. Neither file authorizes applying changes or repeating a workload.
