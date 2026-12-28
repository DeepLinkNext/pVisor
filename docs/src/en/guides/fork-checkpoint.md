# Logical checkpoints and forks

Workspace fork keeps a file proposal so you can try another approach with a new command. The parent must be a stopped host task with reconstructable launch policy, parent and child stages must share a filesystem, and you must fork before a full apply or drop cleans up staging data. VM/container tasks and tasks with Gateway routes do not support this workspace fork path.

For a stopped Linux `@host` container named `coding`, save the staged files and check that the new checkpoint ID appears in the list:

```bash
pvisor checkpoint create coding --kind workspace
pvisor checkpoint list coding
```

Replace `CHECKPOINT_ID` with that ID and choose an unused child name (`experiment` here). Run a new command on the saved files:

```bash
pvisor fork coding --name experiment --checkpoint CHECKPOINT_ID -- sh -c 'echo trial > trial.txt'
pvisor ps -a
pvisor inspect experiment
pvisor review experiment --diff
```

Check that `coding` and `experiment` have different IDs and that the child's diff includes `trial.txt`. A name conflict stops the fork before creating the child stage.

For a registered parent with a name distinct from its ID, omitting `--name` registers the child by its new ID. If the parent is registered only by ID (including staged safe `spawn` tasks), the child also registers by ID and `--name` remains a repeatable task label. Forks of unregistered native tasks keep their labels and do not register containers.

After a fork, `last` may point to the child. To select the parent again, use its registered name, [full ID or stage directory](../reference/sessions.md#selectors). Image containers and their staged binds are not sources for these commands.

## Behavior

- A workspace fork requires a stopped source. Without `--checkpoint`, it saves the staged files before starting the child.
- The child records its lineage from the source task. The source's staged changes are untouched and can still be reviewed, applied, or dropped on their own.
- Without a command after `--`, the child reuses the source task's command.

## What a checkpoint saves

| Saved | Not saved |
| --- | --- |
| The staged workspace upper | Process memory and running state |
| The conflict preimages recorded at first modification | External service state and network calls that already happened |
| Lineage from the source task | Immutable copies of every host lower file |

The child starts a new command from these file changes; it does not continue the original process memory. Snapshot content is flushed to disk before the manifest is published.

For [supported VM profiles](../reference/cli.md#full-vm-execution-checkpoints), `checkpoint create --kind execution` saves execution state and leaves the source running. `fork --state execution` starts a separate branch. To continue the same task later, use `suspend` followed by `resume`. Live `--vm-pause` stops the vCPUs and `--vm-offload` also offloads RAM; both require the live owner and neither creates a durable checkpoint.

## Embedded API

A host that embeds pVisor can call `RunHandle::checkpoint`: pVisor publishes a quiesce directive through AgentCtl, requires every task included in the checkpoint to report a matching quiesced state, snapshots the upper, then publishes `continue`. This lets cooperating clients freeze file state at a safe point, but it does not turn arbitrary subprocesses into resumable processes. Restore with `restore_logical_checkpoint(checkpoint, destination_upper, destination_preimages)`, which restores files and conflict preimages together. See the [execution model](../design/execution-model.md) for the mechanism.
