# Run agents in CI

For a disposable test job, [run an OCI image in a dedicated VM](../start/first-run.md#docker-run). If the job proposes code changes, use a [staged bind on Linux](../start/first-run.md#docker-stage) and keep the container for review. A successful test run is not permission to merge.

Keep three results separate in CI: the command's outcome, the approved writeback batch, and the tests on the resulting project. [Retest a partial selection](review-apply.md#check-selection) before promoting it. If the runner lost a response, preserve the original target and [reconcile the batch](review-apply.md#handoff) rather than launching the agent again.

The receipt and approval examples below use `@host` on a Linux runner with local tools. They share the host kernel and do not require a VM.

## Rehearse the approval handoff offline {#approval}

From a source checkout with a built CLI, Cargo with cached dependencies, Python 3.10+ and `diff`, run:

```bash
python3 examples/pvisor/02-changeset-management/approval.py target/debug/pvisor
```

This uses a disposable stopped-task fixture, not a sandbox launch. It previews
one deletion and checks that changing the selection to `--all` is refused.
Add `--execute` to confirm the deletion in the temporary project and inspect
the committed batch. No model, FUSE or KVM is needed for this exercise.

## Run without terminal input {#unattended}

On Linux, set `RECEIPTS` to an existing private absolute directory outside
the project and task storage. Create a **directory**, not an empty receipt
file, per attempt. This example stages `result.txt` and preserves the exit
code and any receipt; an early startup failure may produce none.

```bash
set -eu
attempt=$(mktemp -d "${RECEIPTS:?}/attempt.XXXXXXXX")
printf 'Evidence: %s\n' "$attempt"
rc=0
pvisor run --network none --no-agent-defaults --result-file "$attempt/run.json" \
  @host sh -c 'echo generated > result.txt' </dev/null || rc=$?
if (( rc != 0 )); then exit "$rc"; fi
run_id=$(jq -er '.run_id | strings | select(length > 0)' "$attempt/run.json")
STAGE=$(pvisor status "$run_id" --json | jq -er '.run.stage | strings | select(startswith("/"))')
printf 'Stage: %s\n' "$STAGE"
```

## Approve a specific result {#approve-result}

For real approvals keep the same trusted runner, CLI, stage and original
workspace. Stop other writers. Set the same absolute `STAGE` and `EVIDENCE_DIR`
paths in both Bash steps. Use the retained stage and a fresh, private, empty
directory created by the trusted runner outside the workspace and stage, not
writable by the agent. This `jq` example accepts only a complete text diff
for `result.txt` with no extra dependencies. Use a build with `--require-changes`
in `pvisor apply --help`: no match now stops this step with exit 3 instead of
the default successful empty preview. Still verify the exact selection and diff:

```bash
set -euC
umask 077
dir=${EVIDENCE_DIR:?}
pvisor review "${STAGE:?}" --json > "$dir/review.json" 2> "$dir/review.stderr"
id=$(jq -er '.review_context.review_id | strings | select(length > 0)' "$dir/review.json")
pvisor apply "$STAGE" --reviewed "$id" --path result.txt --require-changes --dry-run --diff --json \
  > "$dir/preview.json" 2> "$dir/preview.stderr"
jq '{status,source,scope,selected,required,remaining,diff_summary,diff}' "$dir/preview.json"
jq -e '.status == "ready" and .blockers == [] and .diff_summary.complete == true and
  [.selected[].path] == ["result.txt"] and .required == [] and
  (.approval_id | type == "string" and length > 0)' "$dir/preview.json"
```

**Pause here.** The preview file is not authorization. Have a human check
the target, operation and contents of this exact preview. Gate the separate
step below on CI approval. Protect the file against replacement; never regenerate
the ID. Stop for separate review on a failed preview, empty selection, skipped
or truncated content. `set -C` prevents reruns from overwriting receipts.

```bash
set -euC
umask 077
dir=${EVIDENCE_DIR:?}
approval=$(jq -er '.approval_id | strings | select(length > 0)' "$dir/preview.json")
rc=0
pvisor apply "${STAGE:?}" --approved "$approval" --path result.txt --json \
  > "$dir/apply.json" 2> "$dir/apply.stderr" || rc=$?
evidence_rc=0
printf '%s\n' "$rc" > "$dir/apply.exit" || evidence_rc=$?
pvisor review "$STAGE" --history --json \
  > "$dir/history.json" 2> "$dir/history.stderr" || evidence_rc=$?
if (( rc != 0 )); then exit "$rc"; fi
if (( evidence_rc != 0 )); then exit "$evidence_rc"; fi
jq -e '.status == "applied" and .execution.ledger_confirmed and
  (.execution.recovery_required == false)' "$dir/apply.json"
jq -e '.summary.pending == 0' "$dir/history.json"
```

Verify `result.txt` on the host. Keep stdout, stderr and the actual exit code
on failure. Do not retry with weaker flags. A fresh runner with a downloaded
artifact is not the original workspace: use a separately reviewed patch instead.

Let an agent complete a CI task and hand its changes to a reviewer as an artifact. Upload the Stage and execution evidence after the task; the review step decides whether to apply the changes.

Prepare a Linux self-hosted runner with pVisor and Host staging support. First verify the workflow with a script that needs no model credentials, then replace it with your agent. See [Platform support](../reference/platforms.md) for host prerequisites.

```bash
cat > ci-agent.sh <<'SH'
#!/bin/sh
set -eu
printf 'CI task completed\n' > result.txt
SH
chmod +x ci-agent.sh
```

After a successful workflow, download the artifact and check the `result.txt` change and terminal Run status. A nonzero script exit fails the session, while the `always()` step still collects records that were produced. A setup failure may occur before a Bundle exists.

## Minimal flow you can use today

Assign the `pvisor` label to the prepared runner, commit executable `ci-agent.sh`, and save the workflow as `.github/workflows/pvisor-task.yml`. Trigger it manually from Actions and verify that the Stage artifact can be downloaded.

```yaml
name: Staged task
on: workflow_dispatch
jobs:
  run:
    runs-on: [self-hosted, linux, pvisor]
    steps:
      - uses: actions/checkout@v4
      - name: Run the task
        id: task
        shell: bash
        run: |
          task=$(mktemp "$RUNNER_TEMP/pvisor.XXXXXX")
          printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
          set +e
          pvisor run --config "$task" --overlaynet-deny-all \
            --stage "$RUNNER_TEMP/pvisor-stage-${GITHUB_RUN_ID}" \
            --timeout 5m --stdio capture -- ./ci-agent.sh
          code=$?
          echo "exit_code=$code" >> "$GITHUB_OUTPUT"
          exit "$code"
      - uses: actions/upload-artifact@v4
        if: always()
        with:
          name: pvisor-run-${{ github.run_id }}
          path: ${{ runner.temp }}/pvisor-stage-${{ github.run_id }}/
          include-hidden-files: true
          if-no-files-found: warn
```

When replacing the script with a networked agent, configure destinations using [Network policies](policies/network.md) and project model credentials using [Credentials and environment](policies/credentials.md). Use a prepared VM when you need mandatory selective egress.

## Artifacts, failures, and merging

- Keep the stage outside checkout with a separate location per task. Retain `run.json`, `run-bundle.json`, the upper/preimages, and the ledger, not just text diffs.
- `if: always()` preserves the records already produced after a nonzero exit or timeout. Preparation may fail without a Bundle, and an upload-step warning must not be read as success.
- The example does not apply on the runner and does not publish a PR automatically. After a reviewer confirms provenance, version, the original workspace baseline, and the artifacts, apply selectively in a trusted workspace with the same baseline.
- A downloaded stage contains local paths and provenance assumptions and is not a portable patch. Cross-machine merging requires preserving or rebuilding the matching workspace and readable records, or exporting an ordinary Git patch after review and using your existing flow.
- Artifacts may contain source code, prompts, and output, so manage them according to your repository's visibility and retention policy. See [Exit codes](../reference/exit-codes.md) for the full failure classification.

## Verify the failure paths before adding credentials {#failure-checks}

Run the following from a disposable workspace on the prepared runner. Use fresh Stage paths on each invocation. The first command should return 7; the second should return 1 for a deadline, not success. Both keep their candidates for review.

```bash
task=$(mktemp)
printf '[run]\nexecutor = "host"\nprofile = "safe"\nstdio = "capture"\n' > "$task"
set +e
pvisor run --config "$task" --overlaynet-deny-all \
  --stage ../ci-failure-001 -- /bin/sh -c 'printf "candidate\n" > failed.txt; exit 7'
failure_code=$?
pvisor review --json ../ci-failure-001 > ../ci-failure-001.json
failure_review_code=$?
pvisor run --config "$task" --overlaynet-deny-all --timeout 2s \
  --stage ../ci-timeout-001 -- /bin/sh -c 'printf "candidate\n" > timed.txt; sleep 30'
timeout_code=$?
pvisor review --json ../ci-timeout-001 > ../ci-timeout-001.json
timeout_review_code=$?
printf 'failure=%s review=%s timeout=%s review=%s\n' \
  "$failure_code" "$failure_review_code" "$timeout_code" "$timeout_review_code"
```

Expect `failure=7 review=0 timeout=1 review=0`. Check the two Bundles before dropping these test Stages. The recorded [failure](../assets/examples/json/failed-run.json) and [timeout](../assets/examples/json/timeout-run.json) examples show the corresponding outcomes. A preparation failure can instead leave `review` nonzero; upload whatever records exist and retain the original run exit status.

Regression coverage lives in `apps/cli/tests/documentation_json.rs` (real nonzero-exit/timeout runs, retained candidates, and recorded output formats). These local Linux checks validate the CLI behavior used by the workflow; they are not measurements from a hosted GitHub Actions runner.
