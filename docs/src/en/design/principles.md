# Core design principles

An execution result answers what ran. A review identifies pending changes. An apply record identifies a writeback batch. A test result covers the file view and environment the test actually used. Keep those facts separate when adding a backend or frontend.

![Requests, effective decisions, installed controls and observations retain separate authority](assets/evidence-flow.svg)

## Separate definitions from execution

Shared operations, policies, Placement, outcomes and interaction contracts belong in core. Admission, scheduling, process launch, sockets, resource preparation and lifecycle belong in pvisor and drivers. Find an existing production caller before adding a type; do not add another executor or control protocol for a future interface.

## Separate requests, decisions and facts

Requests describe intent, policy decisions describe effective constraints, Placement describes the selected execution location, and observations describe what happened. Admission produces one effective Operation. Retain the original input separately if you need to compare it with that plan. See [Capabilities and evidence](../concepts/capabilities-and-evidence.md) for the boundary between plans and actual controls.

## Preserve known causal dependencies

If a step depends on an earlier result, it must wait for that result. Capture positions and timestamps do not establish a global order of effects across Sessions.

## One lifecycle owner

Session owns admission, durable transitions and staged changes. Execution owns the live workload, cancellation and result. Drivers report output and observations rather than publishing the terminal state of the entire Session. Cancellation is a request; completion is a result. Recording failures and execution failures are reported separately.

## Guarantees require actual boundaries

Actual interception mechanisms provide file and network controls. Guarantees must state platform and coverage. See [Capabilities and evidence](../concepts/capabilities-and-evidence.md) for `null` counters, capture coverage and sources of enforcement.

## Review files before applying them

Keep direct mounts live. For staged writes, review reads the proposal; only apply writes selected changes to the target. A confirmed nonzero exit can leave a useful proposal. A missing completion receipt requires [reconciliation](failure-semantics.md#reconciliation). Check the [execution and acceptance boundaries](../security/index.md#boundaries) separately.

## Optimize within the requested guarantees {#optimization}

When comparing backends, hold the required isolation, sharing semantics and recovery scope constant. A pinned lower cannot replace a live directory if the program must observe later edits. Decide before dispatch: a publication error after execution may follow an irreversible external effect. Never replay the workload to try a different storage backend.

## Records reconstruct facts

Public records should explain effective requests, placement, results and provenance. Deterministic replay also requires initial state, external inputs and the corresponding execution mechanism.

See [Core architecture](architecture.md), [Operations and outcomes](operations-events.md) and [Isolation design](isolation.md) for mechanisms.
