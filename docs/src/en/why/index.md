---
description: How pVisor runs OCI images in separate VMs, delivers image data to cold workers and shares memory across similar workloads.
---

# Why pVisor? {#overview}

<span id="what-is-policyvisor"></span>

An agent suggests two fixes for a failing test. You can try both on one CI worker by calling `pvisor run IMAGE` twice with the same Python image. Each call starts a VM with a [dedicated kernel](../security/executor-boundaries.md). Give each test its own working directory, or both could still edit the same host files.

A regular pull works well for a small image or a warm cache. If each test starts on a fresh worker and reads only a fraction of a large image, [publish an Image Pack](../reference/shared-image-cache.md#publish-a-local-image) so workers can fetch data on demand. Compare [cold and warm runs](../benchmarks/lazy-image-startup.md) before choosing.

If both VMs load the same Python libraries, try the [shared page pool](../benchmarks/vm-memory/index.md). The VMs can read the same physical pages and keep private copies on write. Measure how long the tests take as well as how much memory you save.

## Containers and staged changes {#modes}

On Linux, mount a project with `:stage` to review changes after the container exits and write back selected paths.

| Workflow | Entry points | Isolation and result management |
| --- | --- | --- |
| Image container | `pvisor run IMAGE`, `exec`, `stop`, `rm` | A dedicated Linux VM. On Linux, use `:stage` for reviewable edits and `:rw` for direct writes. |
| Local Linux tools | `pvisor run --name edit @host COMMAND` | Uses the host kernel, without a VM. Workspace changes are staged automatically. |
| Decide what to keep | `pvisor review edit --diff`, `apply`, `drop` | Use the same container name throughout. Resolve pending edits before `rm`. |

The CLI supports a [subset of Docker commands](../reference/cli.md#container-commands) and experimental [Compose projects](../reference/cli.md#compose), not the Docker Engine API. Start with [one image container](../start/container-quickstart.md), then [connect an agent](../guides/agents/index.md).

The runtime also manages VM lifecycles, images, and memory for inference, evaluation, and RL post-training integrations. Capabilities depend on the interface, executor, and platform; capacity benefits require workload-specific measurements.

<span id="responsibilities-of-the-execution-layer"></span>

## pVisor's place in an agent system {#system-role}

The agent chooses which tool to call next. With the VM executor, the tool runs inside the VM. On the host, pVisor starts and stops the VM and manages images and memory.

![Agent above a Host sandbox framework containing pVisor and its runtime, with the guest VM below](../assets/diagrams/pvisor/agent-host-guest-en.svg)

The virtual machine monitor (VMM) runs the VM and its devices. When the runtime integrates [OverlayCore](../design/overlayfs.md) and [OverlayNet](../design/overlaynet.md), pVisor manages the file operations and network connections that pass through them. See the [experiment notes](../design/experimental/vcpu-idle-offload/index.md) for configurations that can manage resources automatically during waits. The agent or its platform decides which results to accept, how to compute rewards and where to schedule tasks.

<span id="decouple-supervision-from-execution-volume"></span>
<span id="reduce-intervention-during-execution"></span>
## Entry points and scope {#interfaces}

Use `spawn` for native tasks that need custom host, OCI or VM settings. Ordinary host tasks write directly by default. The daemon provides local VM lifecycle, command and file interfaces for tested OpenSandbox/E2B protocol subsets.

Daemon sandbox IDs cannot be used as container names or task IDs. Choose an interface and platform using the [CLI](../reference/cli.md) and [platform matrix](../reference/platforms.md). External orchestrators own cross-node placement, business retries and workflows.

<span id="task-flow"></span>
<span id="when-to-use"></span>

## Use cases {#workflows}

**Local agent workflows**

To limit an agent's impact on your workspace and review and accept file changes after execution, start with [your first run](../start/first-run.md) and work through execution, review, and apply.

**Agent execution infrastructure**

To manage multiple execution environments for inference, evaluation, or post-training and reduce resource use during model waits and branching exploration, start with the [infrastructure overview](../guides/infrastructure/index.md) to choose an integration interface and runtime configuration.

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
