---
description: Evaluate Docker compatibility, VM isolation, control over changes and resource efficiency for your workload.
---

# Why pVisor? {#overview}

<span id="what-is-policyvisor"></span>

Two agents propose different fixes for a failing test. You want to run both
on one CI worker without letting either overwrite your checkout.
pVisor runs each image container in its own VM. With separate staged workspaces,
you can compare the two diffs and choose which files to keep.

**Choose the execution boundary and the write policy separately.** A database
can write straight to a volume. A coding agent can test changes that are still
pending review. <a href="../#staged-task-demo">See a conflict in the browser</a>
or [try the file exercise](../start/first-run.md) without a model account.

## Compatibility: can I keep my workflow? {#compatibility}

Start with [one OCI image](../start/container-quickstart.md). Check the flags your scripts use against the [Docker CLI subset](../reference/cli.md#container-commands). For a multi-service test, check the [experimental Compose profile](../reference/cli.md#compose), including mounts and networks. If a tool connects to the Docker Engine socket, changing the command name won't work: pVisor doesn't provide that API.

Test the application as well as the commands. For a database, write a record, stop and restart the service, reconnect by its service name and read the record back. A successful first boot only checks the first step.

## Isolation: what do the two runs share? {#isolation}

Use `pvisor run IMAGE` twice. Each container gets [a separate VM and guest kernel](../security/executor-boundaries.md). Two `exec` calls in one container would share the running environment. Two VMs with the same writable bind can still change the same files. Give each run a separate workspace and limit [credentials](../guides/policies/credentials.md) and [network access](../guides/policies/network.md) independently.

## Control: which changes reach my project? {#control}

On Linux, give each proposal a named container with a staged bind. Compare both diffs. If the winning fix changes code and dependencies but you only keep the code, [retest the written project](../guides/review-apply.md#check-selection). Review the second proposal against the updated project before accepting anything else.

Check [writeback history](../guides/review-apply.md#handoff) if an apply was interrupted. A successful test is not a writeback receipt. For native tasks, a [Run Bundle](../reference/run-bundle.md) records execution observations. Neither record can undo an external API call.

## Efficiency: which cost matters? {#efficiency}

A regular pull works well for a small image or a warm cache. If each test starts on a fresh worker and reads only a fraction of a large image, [publish an Image Pack](../reference/shared-image-cache.md#publish-a-local-image) so workers can fetch data on demand. Compare [cold and warm runs](../benchmarks/lazy-image-startup.md) before choosing.

If both VMs load the same Python libraries, try the [shared page pool](../benchmarks/vm-memory/index.md). The VMs can read the same physical pages and keep private copies on write. Measure how long the tests take as well as how much memory you save.

## Containers and staged changes {#modes}

On Linux, mount a project with `:stage` to review changes after the container exits and write back selected paths.

| Workflow | Entry points | Isolation and result management |
| --- | --- | --- |
| Image container | `pvisor run IMAGE`, `exec`, `stop`, `rm` | A dedicated VM. On Linux, use `:stage` for reviewable edits and `:rw` for direct writes. |
| Apple Silicon workspace | `pvisor run --workspace-stage DIR` with an image and command | An offline VM. [Review by stage path](../start/first-run.md#macos-stage), not container name. |
| Local Linux tools | `pvisor run --name edit @host COMMAND` | Uses the host kernel, without a VM. Workspace changes are staged automatically. |
| Review a named container | `pvisor review edit --diff`, `apply`, `drop` | Use the same name or ID throughout. Resolve pending edits before `rm`. |

[Check your CLI](../start/installation.md#verify-installation) before using the advanced examples.
Stable `0.4.0` lacks `run @host` and `--workspace-stage`.

<span id="responsibilities-of-the-execution-layer"></span>

## pVisor's place in an agent system {#system-role}

The agent chooses which tool to call next. With the VM executor, the tool runs inside the VM. On the host, pVisor starts and stops the VM and manages images and memory.

![Agent above a Host sandbox framework containing pVisor and its runtime, with the guest VM below](../assets/diagrams/pvisor/agent-host-guest-en.svg)

The virtual machine monitor (VMM) runs the VM and its devices. When the runtime integrates [OverlayCore](../design/overlayfs.md) and [OverlayNet](../design/overlaynet.md), pVisor manages the file operations and network connections that pass through them. See the [experiment notes](../design/experimental/vcpu-idle-offload/index.md) for configurations that can manage resources automatically during waits. The agent or its platform decides which results to accept, how to compute rewards and where to schedule tasks.

<span id="decouple-supervision-from-execution-volume"></span>
<span id="reduce-intervention-during-execution"></span>
## Entry points and scope {#interfaces}

Use `pvisor run IMAGE` for OCI images. For a native Host or VM task on Unix,
use [`pvisor run --config FILE`](../reference/cli.md#run-task). Plain Host tasks
write directly by default. The [retired native OCI executor](../guides/executors/container.md)
is not a substitute for an image container.

The [single-node daemon](../guides/daemon/index.md) supports a subset of the
OpenSandbox and E2B APIs. Its sandbox IDs are separate from container and task IDs.
Check the [platform matrix](../reference/platforms.md) before choosing an interface.

<span id="task-flow"></span>
<span id="when-to-use"></span>

## Use cases {#workflows}

- **Coding agents:** [delegate a test fix](../guides/agents/codex.md#codex-vm) and retest the project after accepting only the code.
- **CI and evaluation:** [choose an interface](../guides/infrastructure/index.md), then compare [completed jobs under a fixed budget](../benchmarks/density.md).

## What can you automate? {#trust-ladder}

You can run tasks in parallel or manage several sandboxes with the SDK. You still decide which edits need human review and whether to merge them in batches. An external scheduler assigns tasks to workers.

| Level | Human intervention | Current status |
| --- | --- | --- |
| L0 | Approve commands before execution | Use agent-native approval |
| L1 | Review changes after execution, then select what to merge | Native tasks provide stage, review, apply/drop and conflict checks |
| L2 | Policy and evidence determine exemptions; humans spot-check | Callers can compose existing checks; a unified exemption policy and automatic merge gate still need acceptance |
| L3 | Continuous audit; humans handle exceptions | Evidence aggregation and external orchestration remain integration directions without a complete product contract |

Native task review, independent-workspace concurrency examples and CI integration are available today; see [parallel agents](../guides/parallel-agents.md) and [CI](../guides/ci.md). The [daemon](../guides/daemon/index.md) SDK interfaces manage sandbox lifecycles and process/file operations; they do not inherit the task file-merge workflow.

[RL rollouts](../guides/rl-rollouts.md) can reuse recording, forking and tool-prefix replay. Training-framework integration and end-to-end throughput require separate acceptance.

!!! note "Automation gates and capacity evidence"
    Supervision cost per unit of agent work remains unmeasured; see [supervision cost](../benchmarks/supervision-cost.md). The [roadmap](../community/roadmap.md) tracks automation-gate gaps. Size deployments using the specific configurations and evidence in [concurrency density](../benchmarks/density.md).

!!! note "Support scope"
    Isolating file changes requires [staging](../concepts/staging.md), which does not undo external API calls, database writes, or other external side effects. Isolation and resource management depend on the [executor](../security/executor-boundaries.md), [interface](../guides/infrastructure/integration.md#capabilities), and experimental status; see the corresponding [benchmarks](../benchmarks/index.md) for performance evidence.
