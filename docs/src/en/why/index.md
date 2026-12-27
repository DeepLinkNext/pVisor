---
description: Container and agent task commands, their isolation boundaries, and when changes reach the project.
---

# Introduction {#overview}

<span id="what-is-policyvisor"></span>

PolicyVisor (pVisor) runs each image-based container in its own Linux VM. Configure mounts and network access to control what the agent's tools can reach.

When agents run the same libraries, [page sharing](../benchmarks/vm-memory/index.md) lets their VMs read identical pages from one physical copy. Writes remain private. For a cold start, a [lazy image](../benchmarks/lazy-image-startup.md) fetches the content a tool reads first and leaves unused files on the server. A tool that scans the whole image still pays the cost of those reads.

## Containers and staged changes {#modes}

On Linux, mount a project with `:stage` to review changes after the container exits and write back selected paths.

| Workflow | Entry points | Isolation and result management |
| --- | --- | --- |
| Image container | `pvisor run IMAGE`, `exec`, `stop`, `rm` | A dedicated Linux VM. On Linux, use `:stage` for reviewable edits and `:rw` for direct writes. |
| Local Linux tools | `pvisor run --name edit @host COMMAND` | Uses the host kernel, without a VM. Workspace changes are staged automatically. |
| Decide what to keep | `pvisor review edit --diff`, `apply`, `drop` | Use the same container name throughout. Resolve pending edits before `rm`. |

The CLI supports a [subset of Docker commands](../reference/cli.md#container-commands) and experimental [Compose projects](../reference/cli.md#compose). Docker Engine API clients require a separate Engine. Try the [offline tutorial](../start/first-run.md), then configure authentication and networking using the [agent guides](../guides/agents/index.md).

The runtime also manages VM lifecycles, images, and memory for inference, evaluation, and RL post-training integrations. Capabilities depend on the interface, executor, and platform; capacity benefits require workload-specific measurements.

<span id="responsibilities-of-the-execution-layer"></span>

## pVisor's place in an agent system {#system-role}

pVisor integrates agent-oriented management into sandbox execution: it oversees file and network interactions, coordinates sandbox lifecycles, and optimizes image and memory resources on the Host. The VM executor example below shows pVisor as a module within the sandbox execution framework.

![Agent above a Host sandbox framework containing pVisor and its runtime, with the guest VM below](../assets/diagrams/pvisor/agent-host-guest-en.svg)

The sandbox runtime / VMM runs the VM and its devices. pVisor coordinates the runtime through lifecycle and resource-management integration points, while Host-side [OverlayCore](../design/overlayfs.md) and [OverlayNet](../design/overlaynet.md) manage guest file and network I/O. These module relationships require corresponding runtime integration points; support for automatic waiting management is described in the [experiment record](../design/experimental/vcpu-idle-offload/index.md). The Agent or upper-level system owns decisions, result acceptance, reward computation, and cross-node scheduling.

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

## Today, and after {#trust-ladder}

Supervision and deployment scale are independent dimensions: multiple tasks can run concurrently and SDKs can manage several sandboxes. This alone does not establish exemption from review, batch merging or distributed scheduling.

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
