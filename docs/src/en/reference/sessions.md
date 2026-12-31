# Finding containers and tasks {#session-storage}

Use `pvisor ps -a --no-trunc` to find names and full IDs, including containers that exited but haven't been removed. This works for `run IMAGE`, `run @host` and `run @root`. The last two targets require Linux.

| Goal | Identifier |
| --- | --- |
| Check container metadata or logs | Pass a container name or ID to `inspect` or `logs` |
| Review, accept or discard staged changes | Pass the same container name or full ID to `review`, `apply` and `drop`. For multiple staged binds on an image container, [select the guest path with `--mount`](cli.md#container-staged-binds) |
| Remove a stopped container | Resolve pending changes first, then pass the name or ID to `rm` |

`review`, `apply`, `drop`, `status`, `inspect --files` and project export (`export --path` or `--all`) use the same stage selectors. If `edit` matches both a local path and a container name or ID prefix, the command stops. Use `./edit` for the local path or the full container ID from `pvisor ps -a --no-trunc` for the container. If the full ID also names a local path, run the command from another directory.

If an exact native task ID also matches a different container by name, full ID or ID prefix, the command stops. Pass the task's stage path or the container's full ID. If the full ID itself conflicts, use a unique container ID prefix. A foreground task and its own container share an ID and stage, so that ID still works.

Each command looks up names again. After `rm`, a new container can reuse the name. Keep the full ID to target the same container across commands. New containers cannot be named `last`. If an older container has that name, bare `last` fails: pass the workspace task's stage path or the container ID.

`--mount` bypasses path and task lookup and selects an image container and an exact guest path. Commands without this option cannot choose between multiple staged binds by container name or ID.

## Finding a native task {#selectors}

For a [native task](cli.md#run-task), `run --config FILE --name` and `spawn --name` set a label that need not be unique. Ordinary host tasks may not appear in `ps`. Use the task ID or stage directory instead. For example, with Codex configured and safe staging available, choose a fresh directory outside the project:

```bash
task=$(mktemp)
printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
pvisor run --config "$task" --stage ../stage-001 -- codex
pvisor status ../stage-001
pvisor review ../stage-001 --diff
```

In `status` output, `id:` gives the task ID and `stage:` gives the stage directory. Scripts can read `run.run_id` and `run.stage` from `status --json`. The runtime and older CLI output call this persistent identity a Session. You don't need to create one separately.

Inside a stage directory, `last` selects the enclosing task. In a project, it selects the most recently started task in the nearest registered workspace, including tasks registered with an explicit `--stage` path. It does not mean the last container in `ps -a`.

Each command resolves `last` again. If you review A and then start B in the same workspace, `apply last` may select B. To keep working with A, use its stage directory or full ID:

```bash
pvisor review --details ../stage-001      # stage path
pvisor review --details run-20260102-abc  # or the task ID
```

`last` fails if no task matches. Some internal paths accepted for inspection are invalid for writeback. See the [`apply` reference](cli.md#apply) for accepted sources.

## Native task storage {#storage}

| Invocation | Storage |
| --- | --- |
| Default, including `--safe` | `~/.pvisor/runs/run-<uuid>/`; override the root with `PVISOR_RUN_HOME` |
| Explicit `--stage PATH` | `PATH` itself |

If the default root falls inside the workspace lower layer, pVisor uses a system-temporary Run root so writable staging does not appear inside its own lower layer. For the directory layout see [project discovery](../reference/cli.md#run-项目发现).

## Retention and cleanup {#cleanup}

- Records and staged changes remain after execution until all changes are applied or dropped.
- Applying all remaining changes or dropping is terminal: disposable `upper`/`work` data is deleted, while compact Run/Overlay metadata, `apply-ledger.json`, and captured artifacts remain.
- Linux Host `--safe` discards private HOME and XDG state changes after execution. They are not included in the workspace Bundle.
