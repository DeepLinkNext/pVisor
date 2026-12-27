# pVisor product behavior

Use this index when a change crosses component boundaries. The
[feature contracts](../tests/spec/README.md#features) own the executable
product promises and their stable Scrut IDs. Follow the links below rather
than maintaining a second copy of a scenario here.

## Execution and Sessions

A Session can outlive an individual Execution. A command's exit, a caller
stopping its wait, the owner releasing resources and durable completion
are separate events. A cancellation request alone does not authorize
writing back files. See the [execution model](../docs/src/en/design/execution-model.md),
[failed Session](../tests/spec/session/S-USE-002.md),
[timeout](../tests/spec/session/S-USE-003.md) and
[live apply refusal](../tests/spec/stage/S-USE-008.md).

## Staging and acceptance

Identify the write destination first: [direct writes](../tests/spec/session/S-DOC-007.md),
[explicit shares](../tests/spec/stage/S-DOC-022.md) and
[staged changes](../tests/spec/stage/S-STAGE-001.md) have different effects.
For manual staging, keep the reviewed Session or stage fixed through
[selective apply](../tests/spec/stage/S-STAGE-006.md) and
[drop](../tests/spec/stage/S-STAGE-005.md). Discarding candidates does not
undo accepted files or external effects. See [staging boundaries](../docs/src/en/concepts/staging.md)
and the [complete stage suite](../tests/spec/stage/README.md).

## Isolation and network access

The controls installed for one capability do not establish another.
In particular, staging is not network isolation, and capture is not
enforcement. Distinguish [required-control refusal](../tests/spec/session/S-DOC-005.md)
from the [observed filesystem and network effects](../tests/spec/isolation/README.md).
Use the [executor matrix](../docs/src/en/security/executor-boundaries.md)
and [capability evidence](../docs/src/en/concepts/capabilities-and-evidence.md)
to interpret a Run Bundle.

## Recovery

Reconcile the original operation before retrying. A missing durable
completion receipt after owner loss does not prove that nothing ran.
An interrupted apply may have published some files; that differs from a
[preflight conflict](../tests/spec/stage/S-STAGE-009.md). Neither a snapshot
nor a journal entry commits every other effect. See the
[failure and retry boundaries](../docs/src/en/design/failure-semantics.md),
[checkpoint identity](../tests/spec/checkpoint/S-USE-009.md) and
[stage fault scenarios](../tests/STAGE_CHAOS.md).

## Replay

[Preparing a prefix](../tests/spec/replay/S-USE-015.md) is distinct from
running tools again. Re-execution and continuation are not recovery of the
original process, and fresh observations need not equal the old ones.
See [replay scenarios](../tests/spec/replay/README.md) and
[adapter boundaries](../docs/src/en/design/replay.md).

## Where to put a change

- **pVisor decides the behavior:** state the preconditions, observable
  effects and state after failure in the owning [feature](../tests/spec/README.md).
  Link it here if the decision spans features. Preserve existing IDs,
  assertions and approval records. Passing tests are not human approval.
- **An external interface decides the behavior:** use the reference and
  the native compatibility runner. Document only the supported subset,
  intentional differences or non-obvious verification decisions. See the
  [Linux kit](../crates/pvisor-linux-compat/README.md),
  [Docker CLI profile](../tests/spec/docker-cli/spec.md) and
  [Compose profile](../tests/spec/docker-compose/spec.md).
