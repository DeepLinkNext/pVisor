# Cloud workers for AI agents

pVisor runs the tools on a worker. Your CI system or agent platform chooses the node, submits each job and decides when to retry. Start by running one image container, checking its output and confirming that cleanup leaves only the results you need.

| Worker workload | First decision | Measure |
| --- | --- | --- |
| Fresh nodes pulling a large toolchain | Compare a regular OCI pull with a [published Image Pack](../../reference/shared-image-cache.md#publish-a-local-image). | [Bytes transferred and time to first correct output](../../benchmarks/lazy-image-startup.md) |
| Parallel tests using the same libraries | Compare the default with `pvisor run -M` for [shared pages](../../concepts/resource-optimization.md). | [Group memory and readback time](../../benchmarks/vm-memory/index.md) |
| An agent waiting between commands | Keep the container running if the next command needs a live process. | [Completed tasks under the same CPU and RAM budget](../../benchmarks/density.md) |

- **Choose an interface:** compare CLI, embedded Runtime, daemon API, and containerd shim in the [integration matrix](integration.md#entry-points).
- **Try a tool call:** use the [VM quick start](../../start/infrastructure.md) to run one task through the CLI and check the result and failure status before testing concurrency or state reuse.

## What needs to survive between tool calls? {#agent-native}

An agent edits a file, waits for the model to respond, then runs a test. If the test only needs the edited files, save the workspace. If it needs to connect to a service the agent just started, keep the environment running. The VM can still hold memory while its CPU is idle. If your host supports memory offload, measure how long it takes to resume the service before you enable it.

## Responsibilities across a task {#lifecycle}

1. **Prepare inputs:** the caller pins the task, agent/model versions, workspace baseline, image identity, and resource budget.
2. **Create and execute:** start the environment through the selected interface, check admission and installed controls, and run the workload.
3. **Wait or save:** keep the running environment, a file branch, or a supported execution checkpoint according to the state required.
4. **Deliver results:** associate exit results, candidate files, and available records with the upstream task and execution.
5. **Release resources:** reconcile operation outcomes, retain required artifacts, and clean up through that interface's lifecycle.

Your platform queues tasks, selects workers, handles retries, samples the model and computes rewards. A tool can exit successfully even if the patch fails to fix the bug. Your evaluator or business rules still need to check the result and decide whether to keep the training sample.

## Preserve context for inference services {#inference}

An inference request may need several consecutive tool calls that accumulate results in one workspace. Identify the state a session needs, then choose an interface that supports the required calls. Host process memory, guest files, agent history, and external service data have distinct owners.

| State to retain | Purpose | What to verify |
| --- | --- | --- |
| Candidate files and conflict baselines | Continue with a different command or accept selected changes | Executor and policy prerequisites for workspace checkpoint/fork |
| CPU, RAM, devices, and filesystem state | Continue or branch from a saved execution point | Profile, version, and host constraints for execution checkpoints |
| Agent trajectories and model context | Prepare a tool prefix and continue an agent session | Replay adapter support, repeated side effects, and output differences |

See [workspace checkpoints](../fork-checkpoint.md) for file branches, the [CLI contract](../../reference/cli.md#full-vm-execution-checkpoints) for execution restoration, and the [replay guide](../replay.md) for trajectory continuation. These methods retain different kinds of state.

Trajectory capture and replay also apply to [local Agent workflows](../index.md#trajectories). Validate [capture](../capture.md) and [replay](../replay.md) with one task before integrating the same workflow into inference or evaluation services.

## Deliver samples for evaluation and RL {#rl}

Connect your evaluator to the [single-rollout example](../rl-rollouts.md) on one machine. Run a native task, read and score the proposed changes, then check that you saved the sample before cleaning up.

For batch runs, give each attempt its own workspace and execution ID. Store the task ID, execution ID, input versions, trajectory location and score together. Track execution failures, access denials and recording errors separately so an infrastructure failure doesn't count as a wrong answer.

Explicitly enable [capture](../capture.md) when model communication records are needed. External orchestration integrations own multi-node handoff and centralized evidence; see [execution and orchestration research](../../design/research/index.md#ownership) for the design and current gaps.

## Manage resources across the lifecycle {#resources}

During environment preparation, reuse content through the [shared image cache](../../reference/shared-image-cache.md). During tool execution, verify resource limits and actual use. During model waits, evaluate whether memory sharing, compression, or offload suits the workload.

These memory mechanisms differ in platform support, mutual exclusions, and restoration semantics; choose using the [memory subsystem](../../design/memory-optimization/index.md). Short waits, write-heavy workloads, or poorly compressible content may not offset scanning, saving, and restoration costs.

Capacity evaluation should cover valid completions, tool latency, total host and shared-service memory, and failure and cleanup paths. [Density experiments](../../benchmarks/density.md) and [VM memory experiments](../../benchmarks/vm-memory/index.md) describe their own workloads and artifacts; they do not establish concurrency guarantees for every deployment.

## Start from a current interface {#start}

For file results and native task records, validate the CLI or Rust Runtime first. For HTTP sandbox lifecycle, prepare the service according to the [daemon deployment prerequisites](../daemon/index.md). For an existing containerd call chain, check the [shim's interface scope](integration.md#containerd).

The [integration matrix](integration.md#capabilities) lists daemon bootstrap, end-to-end SDK validation, and capability gaps. Full RL training throughput, reward, and cross-host scaling benefits still require upstream workload experiments; see [RL scenario comparisons](../../benchmarks/compare-rl-infra.md) for existing cost analysis.
