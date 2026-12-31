# Operations and outcomes

## What runs

`PVisor::resolve_operation` returns the effective Operation without dispatching the workload. Version 2 describes the Session (`run_id`), operation and inputs (`kind`), principal and bindings (`context`), policy decisions (`rules`) and ordered execution layers (`placements`). The runtime resolves the plan once during admission. Arguments and paths may contain sensitive information.

## What happened

Use `Execution::snapshot()` for the current state and `Execution::subscribe()` for changes. Updates can coalesce. `ExecutionHandle::wait()` returns the execution result. Ordinary execution does not publish a sequence of operation events.

For retained runs, inspect the [Run Bundle](../reference/run-bundle.md). `OperationObservation` checks terminal outcomes, per-rule counts and filesystem observations against the plan. A plan describes requested controls; observations describe what the executor and drivers could verify. The [completion receipt](execution-model.md#execution-completion) binds the result to the Bundle.

[Gateway capture and replay files](journal.md) have separate owners. Neither file authorizes applying changes or repeating a workload.
