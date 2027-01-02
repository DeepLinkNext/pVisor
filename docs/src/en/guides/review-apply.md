---
description: Inspect a staged diff, apply selected files and check which changes reached the project after an interruption.
---

# Review and apply changes

Keep the files you need and leave the rest pending. If an earlier writeback
was interrupted, [check that batch first](#handoff). Do not start a new apply
or discard the stage until you know what reached the project.

## Identify the changes {#review-source}

These examples use a [current CLI](../start/installation.md#verify-installation)
and a stopped Linux container named `edit`. If you need a disposable example,
[create two proposed files with Alpine](../start/first-run.md#docker-stage).

- **Linux staged bind or `@host`:** find the container with `pvisor ps -a --no-trunc`.
  Replace `edit` throughout with the same name or full ID. For multiple
  [staged mounts](../reference/cli.md#container-staged-binds), include the same
  `--mount` guest path in each command.
- **Mac VM workspace or native task:** use the stage path instead of a container
  name, for example [`../stage-vm`](../start/first-run.md#macos-stage). Do not run `pvisor rm` on that path.

Stop other writers. Check the file list for deletions and directory replacements,
then read the diff. Each review ID covers the **entire stage**, even if the diff is truncated.

```bash
pvisor review edit --files &&
pvisor review edit --diff
```

For an interactive review, run `pvisor apply edit --interactive`. Select files,
press `d` to preview the target and required paths, then `y` to confirm or `q`
to cancel. After a confirmed write, [test the resulting project](#check-selection).
For approval across separate commands, [use both IDs](#batch-approval).

??? note "Optional: start a Linux native task with an explicit stage"

    In a trusted Git project with [Host staging](../start/installation.md#local-prerequisites)
    and [Codex configured](agents/codex.md#run-codex), choose a fresh directory outside the project.
    Codex may consume model quota.

    ```bash
    task=$(mktemp) &&
    printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task" &&
    pvisor run --config "$task" --stage ../stage-001 -- codex
    ```

    Confirm the task stopped. Use `../stage-001` instead of `edit` below.
    Without `--stage`, `--safe` keeps changes in the task store. `last` means the
    most recent task in the workspace, which can change. [Find a specific task](../reference/sessions.md).

<span id="apply-in-batches"></span>

## Apply in batches {#batch-approval}

The **review ID** identifies the inventory. The **selection ID** identifies
the exact write you are approving. Never refresh either automatically under an existing approval.

Run `pvisor review edit --details --diff`. After checking the diff, paste the ID
from its `apply` suggestion in Bash. The example selects `src`; use your actual
path in both commands. For automation, retain `review_context.review_id` from
the same `review --json` result you checked. Stop if it is missing.

```bash
read -r -p 'Review ID: ' REVIEW_ID
pvisor apply edit --reviewed "${REVIEW_ID:?}" --path src --dry-run --diff
```

Check the target, selected changes and required dependencies. Copy the preview's
**Selection ID** (not the inventory ID). If missing, stop. After approval,
execute the same selection with that ID:

```bash
read -r -p 'Selection ID: ' APPROVAL_ID
pvisor apply edit --approved "${APPROVAL_ID:?}" --path src --json
```

Check the exit code, `status`, `execution` and `remaining`. A partial apply invalidates the old ID. For another batch, review again. A stale plan is a refusal, not permission to retry unguarded.

Each successful batch writes to the original workspace and consumes only the changes you selected. The rest stay staged for a later apply. Opaque directories and hard-link groups that depend on each other must be selected together.

Before applying, pVisor compares each target with its recorded original state, including recorded subpaths for recursive deletion and directory replacement. If another process changes a file inside the overwrite scope, apply reports a conflict instead of overwriting the newer content.

Stop other writers during apply: these checks cannot make a multi-file update atomic against an external editor. See the semantics behind each guarantee in [staging and apply](../concepts/staging.md).

`apply-ledger.json` persists batch progress so an interrupted apply can recover. Recovery accepts already-applied content only when it matches the expected result; any other target change is still an error. Inspect conflicts and keep external edits before retrying.

When `apply --json` reports `execution.recovery_required`, preserve the stage and ledger. Use `apply_id` to correlate the attempt. A missing applied count or an unconfirmed ledger means the response lacks a verified record of the effect. Reconcile the original batch before retrying or dropping the stage.

## Test the selection you kept {#check-selection}

Suppose a tool edits `src/main.py`, `requirements.txt` and a test. The suite passed with all three edits. If you accept only `src/main.py`, the written project still has the original dependencies and test. The earlier result covers a different set of files.

| Point in the workflow | Check | If it fails |
| --- | --- | --- |
| Before confirmation | Read the preview, including required paths. Check whether the code needs a dependency or schema change outside the selection. | Cancel and revise the selection. A filesystem preview cannot detect application dependencies. |
| After a confirmed batch | Compare the written files with the selection. Run the relevant tests against the target in an environment you trust, without the remaining stage mounted. | Keep both the written files and remaining proposal for diagnosis. `drop` cannot undo the batch. |
| Before cleanup | Check the remaining inventory and the test results, including skipped checks. | Preserve the stage if you still need another file or cannot confirm the write. |

`apply` does not run the suite. [Interactive Codex delegation](agents/codex.md#codex-vm) can offer **post-write** checks in a fresh VM. For a separate copy, [export](../reference/cli.md#export) selected artifacts; an export alone does not recreate the project or approve a write.

## Taking over an interrupted batch {#handoff}

Stop writers and retain the target, stage and original response. Check:

```bash
pvisor status edit --json
pvisor review edit --history
pvisor review edit --json
```

`completed` refers to the workload. Match `execution.apply_id` from the
receipt to the batch and compare its listed paths with the original baseline,
the proposed results and the current target. Paths are relative to the
reported overlay target. The ledger alone cannot prove today's file contents.

| Phase | What the next operator can conclude |
| --- | --- |
| `prepared` | Intent recorded. Any subset may have reached the target. Do not assume zero writes. |
| `target_applied` | Target writes recorded; cleanup or finalization remains pending. Do not replay. |
| `committed` | The batch committed. Check current files and any separate cleanup warning before continuing. |

If a batch is pending, the ledger is unreadable or `recovery_required` was true,
do not edit the ledger, retry, discard or remove. Escalate with the batch ID,
history, original response and protected copies of the evidence. This inspection
does not authorize automatic repair. For approval handoffs, see [CI](ci.md#approval).

## Discard remaining changes

After partial apply, verify the accepted files and inspect **all** remaining paths with `pvisor review edit --files`. In a terminal, `pvisor drop -i edit` asks you to confirm that full list. Press Enter to cancel or type `y` and press Enter to discard. Skip discard if everything was applied.

For a separate approval step, include the guarded command in the review:

```bash
pvisor review edit --details --diff
```

Only if you want to discard everything left, use the **new** ID from the `drop` suggestion:

```bash
read -r -p 'Remaining review ID: ' REMAINING_ID
pvisor drop edit --reviewed "${REMAINING_ID:?}" --json
```

Check for a successful exit and `status: dropped` or `already_dropped` before removing the container. A mismatch or unresolved apply blocks a new discard. If discard was already committed, retry with the same ID to finish cleanup. Plain `drop` prompts only with terminal input and output. Redirected input or output and `--json` require `--reviewed ID`.

Drop removes only the staged changes that have not been applied. It cannot undo applied batches, network calls, or other external effects. To keep the current state and try another approach, see [checkpoints and forks](fork-checkpoint.md).

## Review order and expected results

Confirm the task has stopped, then read the record in this order: outcome and exit code → actual file and network boundaries and warnings → denied or failed accesses → net file changes. Allow rules and captures do not replace mandatory-control evidence.

```bash
pvisor review --details --diff ../stage-001
pvisor inspect --files ../stage-001 -- git diff -- src
pvisor apply ../stage-001 --interactive --path src
pvisor review --details ../stage-001
```

After a successful selective apply, the host `src` shows the selected changes and the other unapplied paths remain in the review list. `changed_files` alone does not tell you whether a change is any good; text diffs have a total-byte and per-file limit, so inspect binary or truncated content separately.

## Handling conflicts

When a conflict occurs, keep the current workspace and stage; do not delete the preimage or hand-edit the ledger. Compare the host's current files, the staged files, and the original task to decide what to keep. To combine changes from both sides, resolve them explicitly in a fresh task or a normal Git workflow and then retry; pVisor never performs an automatic three-way merge.

Record your final decision before dropping. Applied batches cannot be rolled back by drop, and a full apply or drop cleans the one-time staging data, so fork first when you need another execution.
