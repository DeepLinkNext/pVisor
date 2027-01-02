---
description: Choose a container workflow for a coding agent, a CI job or a cloud worker running parallel evaluations.
---

# Containers, agents and cloud workers

New to pVisor? [Run Alpine](../start/container-quickstart.md) without a model account.
If you already have a workload, choose the environment and write policy together.

| Goal | Where to run | What to check |
| --- | --- | --- |
| Test a running service | Use [`exec` in the same container](../start/first-run.md#docker-exec). | Check the [Docker CLI subset](../reference/cli.md#container-commands) and [Compose limits](../reference/cli.md#compose). |
| Compare two fixes | Give each proposal [its own workspace](parallel-agents.md). | Stage edits on [Linux](../start/first-run.md#docker-stage) or [Mac](../start/first-run.md#macos-stage). Retest the files you keep. |
| Use tools already on Linux | [Choose between `@host` and `@root`](executors/index.md). | `@host` shares the host kernel. `@root` uses a VM that can read host credentials. |
| Run CI or evaluations | [Choose a worker interface](infrastructure/integration.md#entry-points). | Compare [resource costs](../benchmarks/index.md) per completed job. |

If writeback was interrupted, [check the batch history](review-apply.md#handoff) before retrying or cleaning up.

## Run a coding task {#prepare}

Suppose an agent needs to fix a failing test. Give it an image with the test runner installed. Decide what the agent may read, where it may write and whether it needs to reach a model API.

### Choose mounts and network access {#boundaries}

An [image container](../security/executor-boundaries.md) does not mount your project by default.
Use `:ro` for inputs or `:rw` for direct writes. On Linux, choose `:stage` to inspect edits before writing back.
Staging does not hide credentials in the mounted directory. Use `--network none` for offline tests;
configure [network access](policies/network.md) and [credentials](policies/credentials.md) separately for remote calls.

### Give the tool a checkable goal {#run-task}

Record existing edits with `git status --short`. Ask the agent to change only the relevant code and tests, run the failing test and report its exit code. See [agent setup](agents/index.md) for a whole CLI agent versus a single delegated tool call. If the task fails, [inspect its logs and state](troubleshooting.md) before deciding whether to retry.

### Decide what belongs in the project {#review}

For a stopped Linux container named `edit` with one staged bind, [check your CLI](../start/installation.md#verify-installation) first.
The `--files` option requires a newer build than `0.4.0`.

```bash
pvisor review edit --files &&
pvisor review edit --diff
```

Check deletions, directory replacements and dependencies between code, tests and configuration. A file diff cannot tell you whether the resulting project works. If the target changed, resolve the [conflict](review-apply.md) before retrying.

### Verify the result before cleanup {#handoff}

Stop other writers. Use `pvisor apply edit --interactive` to select files. Preview with `d`, then confirm with `y` only if the target, selection and required paths are correct. Run the tests again in the target project. To take a copy instead, [export outside the project](../reference/cli.md#export) and check `files/` and `manifest.json` before discarding anything.

If proposals remain, use `pvisor drop -i edit` only when you no longer need them. Remove the container with `pvisor rm edit` after resolving all mounts. To branch from saved file state, start with a [native task that supports workspace forks](fork-checkpoint.md).

## Scale out to CI and cloud workers {#automation}

Give each job a unique name and its own writable workspace. For [CI approval](ci.md), separate successful execution from approval to write files. For [cloud workers](infrastructure/index.md), measure cold image transfer, warm execution and [completed tasks under a fixed budget](../benchmarks/density.md) separately. Your scheduler chooses nodes and retries.

For fresh workers that read only part of a large image, [publish an Image Pack](../reference/shared-image-cache.md#publish-a-local-image).
When several VMs load the same data, compare [memory savings and readback costs](../concepts/resource-optimization.md).

## Capture and replay agent interactions {#trajectories}

Use [Gateway](capture.md) for routing and agent-native trajectories for [replay](replay.md). Resuming a live machine needs [execution state](infrastructure/integration.md#capabilities), not just a transcript. See [RL rollouts](rl-rollouts.md) for handing results to a training loop.
