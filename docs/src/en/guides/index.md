---
description: Choose a container workflow for a coding agent, a CI job or a cloud worker running parallel evaluations.
---

# Containers, agents and cloud workers

If a test depends on a service you just started, use `exec` to run the test in the same container. To try two fixes in parallel, start two image containers. Each gets its own VM. If you just installed pVisor, [run Alpine](../start/container-quickstart.md) to check your setup without a model account.

| I want to… | Start here |
| --- | --- |
| Run a tool from an OCI image | [Container commands](../start/first-run.md#docker-style) and the [Docker CLI subset](../reference/cli.md#container-commands) |
| Keep only the agent's useful edits | [Linux staged mounts](../start/first-run.md#docker-stage) and [review and apply](review-apply.md) |
| Use a tool already on the host | [Compare `@root` and `@host`](executors/index.md) before exposing host files |
| Bring up fresh workers from a common image | [Publish once and load on demand](../reference/shared-image-cache.md#publish-a-local-image) |
| Run many agents on one machine | [Memory sharing](../concepts/resource-optimization.md) and [parallel workspaces](parallel-agents.md) |
| Connect an evaluator, trainer or service | [Choose an integration](infrastructure/integration.md#entry-points) |

## Run a coding task {#prepare}

Suppose an agent needs to fix a failing test. Give it an image with the test runner installed. Decide what the agent may read, where it may write and whether it needs to reach a model API.

### Choose mounts and network access {#boundaries}

No project is mounted by default. Use `:ro` for inputs or `:rw` for direct writes. On Linux, choose `:stage` to inspect edits before writing back. It does not hide credentials in the mounted directory. Use `--network none` for offline tests; configure [network access](policies/network.md) and [credentials](policies/credentials.md) separately for remote calls.

### Give the tool a checkable goal {#run-task}

Record existing edits with `git status --short`. Ask the agent to change only the relevant code and tests, run the failing test and report its exit code. See [agent setup](agents/index.md) for a whole CLI agent versus a single delegated tool call. If the task fails, [inspect its logs and state](troubleshooting.md) before deciding whether to retry.

### Decide what belongs in the project {#review}

For a stopped container named `edit` with one staged bind:

```bash
pvisor review edit --files
pvisor review edit --diff
```

Check deletions, directory replacements and dependencies between code, tests and configuration. A file diff cannot tell you whether the resulting project works. If the target changed, resolve the [conflict](review-apply.md) before retrying.

### Verify the result before cleanup {#handoff}

Stop other writers. Use `pvisor apply edit --interactive` to select files. Preview with `d`, then confirm with `y` only if the target, selection and required paths are correct. Run the tests again in the target project. To take a copy instead, [export outside the project](../reference/cli.md#export) and check `files/` and `manifest.json` before discarding anything.

If proposals remain, use `pvisor drop -i edit` only when you no longer need them. Remove the container with `pvisor rm edit` after resolving all mounts. A [workspace fork](fork-checkpoint.md) preserves a file proposal, not a running process.

## Scale out to CI and cloud workers {#automation}

Give each job a unique name and its own writable workspace. For [CI approval](ci.md), separate successful execution from approval to write files. For [cloud workers](infrastructure/index.md), measure cold image transfer, warm execution and [completed tasks under a fixed budget](../benchmarks/density.md) separately. Your scheduler chooses nodes and retries.

## Capture and replay agent interactions {#trajectories}

Use [Gateway](capture.md) for routing and agent-native trajectories for [replay](replay.md). Resuming a live machine needs [execution state](infrastructure/integration.md#capabilities), not just a transcript. See [RL rollouts](rl-rollouts.md) for handing results to a training loop.
