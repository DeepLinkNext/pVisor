# Run many agents on one host and review them in batches

Give each agent its own writable workspace. Separate [image containers](../start/first-run.md#docker-style) isolate kernels, but two `:rw` mounts of the same project still share writes. With Linux `:stage` binds, review each container's changes separately. For large batches, [measure page sharing and readback cost](../benchmarks/vm-memory/index.md) with your tools.

The native task example below uses separate Git worktrees and stages so each attempt has its own baseline, logs and results.

Prepare two workspaces from the Git repository root:

```bash
git worktree add --detach ../pvisor-task-a HEAD
git worktree add --detach ../pvisor-task-b HEAD
```

Enter each directory in its own terminal and run the commands below. Keep each stage outside its workspace. Start with two concurrent tasks, measure resources using the [density experiment](../benchmarks/density.md), then increase concurrency.

## Run two tasks in separate worktrees

Run one task in each of two independent checkouts/worktrees, with a separate stage outside the project and an explicit selector for each task. Applying one task then leaves the other task's lower unchanged, so each result can be reviewed on its own. Networking and credentials remain per-task policy decisions.

```bash
# Terminal A / workspace A
task=$(mktemp)
printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
pvisor run --config "$task" --stage ../stage-a -- codex
# Terminal B / workspace B
task=$(mktemp)
printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
pvisor run --config "$task" --stage ../stage-b -- claude

pvisor review --details ../stage-a
pvisor review --details ../stage-b
```

This is not a batch scheduling interface. Once you pick a result, merge it per workspace and integrate through your existing Git flow; do not copy and merge the upper directories of several tasks, and do not apply concurrently into the same target tree.

## Shared-workspace and fork limits

Forking from the same stopped task preserves a shared staged starting point, but the checkpoint does not freeze every lower. After the first branch applies, the other branch and the host can conflict; that refusal is a protection mechanism and must not be bypassed by deleting preimages. To reproduce the same input, pin the workspace baseline, tool versions, and image digests.

## What decides how many can run

Validate with two tasks first, then record processes, FUSE mounts, VM memory, disk, model-service quota, and proxy-port use. Give each task a non-conflicting port, and choose concurrency from measurements rather than round numbers such as 8, 32 or 128. Read the Bundle for the actual effect of resource limits; see [concurrency density](../benchmarks/density.md).

## Validate the batch workflow with two offline tasks {#batch}

Start with shell tasks to verify independent workspaces and records. Run this Bash script from the original repository directory using the two worktrees created above. Each task creates its own file. The host executor must support `--safe` runs.

```bash
task=$(mktemp)
printf '[run]\nexecutor = "host"\nprofile = "safe"\nstdio = "capture"\n' > "$task"
(
  cd ../pvisor-task-a
  pvisor run --config "$task" --overlaynet-deny-all \
    --stage ../stage-batch-a -- /bin/sh -c 'printf "A\n" > result-a.txt'
) &
pid_a=$!
(
  cd ../pvisor-task-b
  pvisor run --config "$task" --overlaynet-deny-all \
    --stage ../stage-batch-b -- /bin/sh -c 'printf "B\n" > result-b.txt'
) &
pid_b=$!
code_a=0
code_b=0
wait "$pid_a" || code_a=$?
wait "$pid_b" || code_b=$?
printf 'A=%s B=%s\n' "$code_a" "$code_b"

pvisor review --details ../stage-batch-a
pvisor review --details ../stage-batch-b
pvisor inspect --files ../stage-batch-a -- cat result-a.txt
pvisor inspect --files ../stage-batch-b -- cat result-b.txt
```

Expect two zero exit codes, staged files containing A and B, and no new files in either worktree yet. After review, accept A and discard B:

```bash
pvisor apply ../stage-batch-a --path result-a.txt
pvisor drop -i ../stage-batch-b
git -C ../pvisor-task-a diff --stat
git -C ../pvisor-task-a status --short
```

A's file is written back to its own worktree. A new file appears in `git status`; ordinary `git diff` does not show it before it is added to the index. Test and commit in that worktree, then integrate through your project's merge process.

When substituting agents, keep a separate stage for every task and configure credentials and networking using [Codex](agents/codex.md) or [Claude Code](agents/claude-code.md). Map each result to its workspace before reviewing and applying it; your pipeline controls merge ordering for a shared target tree.
