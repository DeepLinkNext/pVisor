# Machine-readable output

Read the result for the exact attempt before deciding whether to accept any files. For image containers, [inspect the generation's exit and mount states](#container-changes). For native tasks, retain the task ID or stage path rather than looking up the most recent task.

For native tasks, `status --json` reports task state and `review --json` includes the review Run Bundle. Check the [evidence fields](run-bundle.md). For interrupted writes, correlate `execution.apply_id` with [writeback history](../guides/review-apply.md#handoff). A missing result or count must not become success or zero in a script.

The downloadable JSON samples are historical Linux captures. They predate Session control v3 and Operation v2. Use them to test the filters below. New output omits the guest cooperation snapshot and uses `session.execute` for launch.

## Choose the right output

| Command | Object | Use |
| --- | --- | --- |
| `pvisor --capabilities` | Schema 1, operation `capabilities` | Check CLI options and supported combinations without probing the host |
| `version --format json` | `Client.Version`, `Client.Os`, `Client.Arch`, `Server: null` | Identify the Unix client; there is no Docker Engine server |
| `info --format json` | `Containers`, `ContainersRunning`, `ContainersPaused`, `ContainersStopped`, `Images` | Read local inventory; `Pvisor.ContainersOther` counts unclassified states |
| `status --json` | Status and optional filesystem/network summaries | Liveness/stage overview; not complete control evidence |
| `review --json` | Schema-6 Bundle plus `review_context` | Same review path; `--checkpoint ID` selects a saved workspace |
| `kill ./stage --json` | Schema 1, operation `kill` | Distinguish a termination request from an already stopped Session |
| `checkpoint create/list/show/delete/gc --json` | Schema 1, operation `checkpoint.*` | Session-scoped workspace and execution checkpoint management |

`review --json` and `--diff` are mutually exclusive. Do not parse human review text.

## Container changes {#container-changes}

Check the process result and staged files separately. For an existing container named `edit`:

```bash
pvisor inspect edit | jq '.[0] | {status: .State.Status, exit: .State.ExitCode, changes: .Pvisor.Changes}'
pvisor ps -a --format '{{.Names}} {{.Status}} {{.Changes}}'
```

The experimental `Pvisor.Changes` object contains `State` and `StageCount`.
`StageCount` counts configured stages: one for `@host` or `@root`, and one per
`:stage` bind for image containers. `ps --format` exposes the state string as
`Changes`; the default columns stay the same. A failed command can leave edits,
and a successful exit does not accept them.

For image containers with staged binds, `Pvisor.Changes.Mounts` lists those
binds in configuration order. Each entry contains only `Destination` (the
exact guest path for `review --mount`) and `State`. Before a confirmed exit,
each state is `unknown`. The array is absent for `@host`, `@root` and images
without staged binds. For example, to find which bind needs recovery:

```bash
pvisor inspect edit | jq -r '.[0].Pvisor.Changes.Mounts[]? | select(.State == "recovery_required") | .Destination'
```

| `State` | Meaning |
| --- | --- |
| `not_staged` | No staged binds. Direct writes and image rootfs changes are outside this summary. |
| `staged` | The stage is retained. It may be empty; use `review` to list changes. |
| `partial` | The latest committed apply recorded remaining changes. |
| `applied` | The stage records a completed apply. |
| `dropped` | The remaining stage was discarded. Previously applied writes persist. |
| `mixed` | Staged binds have different known states. Use `review --mount` with an exact guest target. |
| `unknown` | A stage cannot be confirmed, for example before launch, during execution or with missing evidence. |
| `recovery_required` | An unresolved apply intent exists. Preserve the stage and reconcile it before retrying. |

The summary reads metadata without scanning file trees or attempting recovery.
Across binds, `recovery_required` takes priority over `unknown`, then `mixed`.
Use [staged bind selection](cli.md#container-staged-binds) for individual operations.
Full inspect output can contain environment values and command arguments; avoid logging it.

## Useful queries

```bash
pvisor status --json ../stage-001
pvisor review --json ../stage-001 > ../review-001.json
jq '.safety.network_non_bypassable' ../review-001.json
jq '.filesystem.changes // [] | map({path, kind})' ../review-001.json
jq '.network.intercepted // null' ../review-001.json
jq '[.filesystem.changes[]? | select(.path != "src" and (.path | startswith("src/") | not))]' ../review-001.json
```

The last query lists changes outside `src`. An empty array only establishes scope of the retained changeset, not absence of external effects.

Network counters include `requests_seen`, `policy_allowed`, `policy_denied`, `failures`, `tcp_flows_opened`, `tcp_flows_denied`, and `targets`. Missing `intercepted` means unavailable observations, not zero traffic. File denials are in `run_observation.filesystem`; net changes are in `filesystem.changes`.

Safety decisions must check schema, required fields, execution state, observations, and warnings together. Do not turn unknown evidence into acceptance with `// false` or empty-array defaults.

## A scriptable check {#gate}

If a task requires successful completion, enforced file and network controls, and changes confined to `src/`, use this check. It requires `jq`; zero means the requirements match and nonzero means the check failed.

```bash
jq -e '
  .schema_version == 6
  and .run.state == "completed"
  and .run.exit_code == 0
  and .safety.filesystem_read_non_bypassable == true
  and .safety.filesystem_write_non_bypassable == true
  and .safety.network_non_bypassable == true
  and (.filesystem.changes | type == "array")
  and all(.filesystem.changes[];
    .path_bytes == null
    and (.path | type == "string")
    and (.path == "src" or (.path | startswith("src/"))))
' ../review-001.json
```

Select conditions for your task. A cooperative proxy task will not satisfy mandatory networking; choose the appropriate execution path when that boundary is required. After this check, run project tests and select files to apply. The query only evaluates the record fields shown above.

Stop reading an unrecognized `schema_version`, and stop a decision when required fields are missing. A network statistic of `null` means no observation was supplied; `0` means a recorded zero count. A display can show missing changes as empty, while admission checks should validate the field type as in this example.

## JSON schemas and command envelopes {#envelopes}

The schema number belongs to the output format, not the CLI as a whole. `status --json` uses `schema_version = 3` and returns a bounded display summary. Its fields are:

| Field | Meaning |
| --- | --- |
| `schema_version` | Status summary contract, currently 3 |
| `state` | Effective execution phase: live `paused`/`cancelling`, confirmed `hibernated`/terminal outcome, or `unknown`; not inferred from liveness |
| `run` | Display identity, recorded lifecycle, stage and workspace paths; the effective phase is top-level `state`; command limited to 32 arguments of 512 UTF-8 bytes, with `command_truncated` |
| `live` | Boolean liveness observation |
| `live_execution` | Current owner-supplied Execution identity, state and update time; null for disk-only reads |
| `execution_progress` | `queued`, `in_flight` and `outcome_unknown`, sampled atomically with `live_execution`; null without an owner observation |
| `checkpoint_capability` | `workspace`, `workspace_capture_requires`, `execution`, `execution_blocker` |
| `workspace_checkpoint_count` | Number of workspace checkpoints |
| `execution` | Durable Session state, suspended head, active Execution and checkpoint/capture/resume/fork request counts; null without native handoff |
| `workspace_generation` | Integer, or null without an overlay |
| `apply_batch_count` | All recorded batches, including incomplete ones |
| `apply_summary` | `committed`, `pending`, `batch_id`, `phase`. The last two describe the latest pending batch, otherwise the latest commit. Missing summary from an older owner means unknown. |
| `observations.filesystem/network` | Aggregate counters with `source` (`live` or `durable`), overflow counts and at most five bounded denied samples; null when unavailable |
| `filesystem` | `changed_files`, `whiteouts`, `sample_paths`, `samples_truncated`; null without staging |

Base summaries are limited to 256 KiB. Each path/destination sample is limited to 512 UTF-8 bytes; shortened samples carry a truncation flag. A missing observation means unavailable, not zero traffic. Use checkpoint list/show, review and owning records for detailed checkpoint and apply data.

Review outputs add `review_context` to the Bundle: `session_id`, `execution_id`, nullable `checkpoint_id`, `workspace_generation`, `file_view`, and `execution_evidence`. Execution evidence remains historical; the selected filesystem view is refreshed at review time, including after apply/drop. Reviewing a checkpoint selects its saved files without rerunning its workload.

`review_context.review_id` is optional. Pass it to [`apply --reviewed`](cli.md#apply) or `drop --reviewed`
to check the same staged contents. Checkpoints, terminal stages and inventories
that cannot be confirmed (for example, pending apply recovery) omit this field.

After partial acceptance, obtain a new ID from the remaining inventory. A successful
`drop --reviewed ID --json` returns `schema_version: 1`, `operation: "drop"`,
`session_id` and `status` (`dropped` or `already_dropped`). The latter means an
existing discard decision, not a new approval. On failure check the nonzero exit
and stderr; never retry without the ID.

For a combined preview, require `apply_diff_json: true` in
`pvisor --capabilities`. The individual flags alone do not establish
combination support. Use `apply SOURCE --path PATH --dry-run --diff --json`
to collect the plan and selected diff under the same locks. A `ready` preview
adds a `diff` string to the schema-1 result. Diff bodies share 256 KiB;
the string including skip and truncation notices is limited to 512 KiB.
An empty string does not prove the files are unchanged. Ordinary `--json`
and blocked or failed previews omit `diff`. Locks end before approval.
`plan` identifies the inventory, not the selection. A nonempty ready preview
also returns `approval_id`. After approval repeat the same source and selection
with `--approved` and that ID. If revalidation fails, start a new review.

If `review_context.review_id` is absent, stop. Check `unavailable_reason`
and `apply_summary` inside that context. `pending_apply` or `ledger_unreadable`
means preserve the original stage and target. `review SOURCE --history --json`
returns history schema 1 with `summary` and `batches` (ID, generation, phase,
changes relative to `target`). An unreadable ledger is an error, not zero batches.

All checkpoint success envelopes include `schema_version = 1`, `operation`, and `session_id`:

| Operation | Additional fields |
| --- | --- |
| `checkpoint.create` | `request_id` (nullable), `checkpoint_id`, `kind`, `reused` (workspace only), `checkpoint` |
| `checkpoint.list` | `kind_filter` (nullable), `execution_blocker`, `checkpoints` |
| `checkpoint.show` | `kind`, `branch_references`, `checkpoint` |
| `checkpoint.delete` | `checkpoint_id`, `deleted = true` |
| `checkpoint.gc` | `scope`, `root`, `removed_transactions`, `execution_removed_transactions`, `published_checkpoints_deleted = 0` |

`kill ./stage --json` returns `already_stopped = true` with the stored state for a stopped Session. Otherwise it returns `state = "stopping"`, `termination_requested = true`; this confirms the request, not completed shutdown. Poll status for the resulting state.

Companion commands such as replay own their output formats. Use [`apply --json`](cli.md#apply-results) for the apply result and recovery evidence. Ordinary `run`, `resume`, `fork`, and `drop` do not emit a JSON success envelope. Read status or the Bundle and preserve the exit status. `suspend --json` succeeds only after checkpoint publication and native termination: it returns `schema_version = 1`, `operation = "suspend"`, `session_id`, `state = "suspended"`, `request_id`, `checkpoint_id`, `kind = "execution"`, and `checkpoint`. Unsupported profiles report errors on stderr without a checkpoint success object. `pvisor --help` lists the commands available in the current installation.
