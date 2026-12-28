# Commands and scenarios

Start with `pvisor run IMAGE` for a VM-backed container. Choose the command by what you need to keep:

| Goal | Commands and contracts |
| --- | --- |
| Run a disposable job | [`run --rm`, image and network options](cli.md#container-commands) |
| Reuse a running VM | [`run -d`, `exec`, `logs`, `stop`, `rm`](../start/first-run.md#docker-exec) |
| Identify a stopped container | [`ps -a`, names and IDs](sessions.md) |
| Fetch image content on demand | [`image pull --from` and Image Pack sources](shared-image-cache.md#publish-a-local-image) |
| Decide which edits reach the project | [Linux `:stage` binds](cli.md#container-staged-binds), [`review`, `apply` and `drop`](../guides/review-apply.md) |

## From try to file acceptance

For a local tool on Linux, `@host` stages writes **without a VM**. In a fresh directory, run the following steps separately. Check the proposed file and target before applying.

```bash
pvisor run --name report-demo --network none @host sh -c 'printf proposal > report.txt'
pvisor review report-demo --diff
pvisor inspect --files report-demo -- cat report.txt
pvisor apply report-demo --path report.txt
pvisor rm report-demo
```

In an empty directory on [Linux with Host staging](cli.md#run-host-process), `report.txt` stays staged after the container exits. `inspect --files` reads that copy. Only `apply` writes it back. Check the container and `apply` [exit codes](exit-codes.md) separately: writing back can encounter a conflict even when the command succeeded. Use `drop` for any unwanted edits before `rm`.

## Read records and use protocols

`status --json` provides a status overview; `status --review --json` provides the complete Run Bundle. Automation first checks format versions and required fields, then execution state, installed controls, and net file changes. Missing observations must not become zero or acceptance. See [Run Bundle](run-bundle.md) and [Machine-readable output](json-output.md) for fields and queries.

Shared image cache handles, authentication, and failures follow the [cache protocol](shared-image-cache.md), separately from task staging and apply. Saving and restoring full machine state also requires the corresponding capability. A workspace checkpoint saves file proposals without continuing old process memory; check prerequisites against the [CLI execution-checkpoint contract](cli.md#full-vm-execution-checkpoints) before use.

## Check executable behavior

The [scenario appendix](cases.md) retains semantic claims and violation examples and links to the single Scrut check source in `tests/spec/<feature>/`. The repository entry `mise run cases` executes these checks. Execution success is not human approval; PASS does not authorize changes to human review ledgers.

## Scenario check preparation

The scenario appendix and VM checks share external product fixtures. Each check has independent CASE_ROOT and WS and an explicit SUBJECT_BIN. Preparation and assertions still require human review; maintainers have not yet decided the replacement digest-review policy.

Preparation and assertion source: [fixtures/doc.bash](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/fixtures/doc.bash).
