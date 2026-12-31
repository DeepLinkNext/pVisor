# Choose a pVisor integration

Choose the CLI for containers and file review, the Runtime for direct lifecycle control in Rust, the daemon API for HTTP sandbox management, or the shim for an existing containerd call chain.

## Entry points and ownership {#entry-points}

| Entry point | Intended caller | Identity and lifecycle managed | Prerequisites |
| --- | --- | --- | --- |
| `pvisor run IMAGE`, `@host`, `@root` | Container users and multi-service tool workloads | Container names and IDs; experimental Compose manages project resources | [Image containers](../../reference/cli.md#container-commands) need VM support and a compatible image. Linux `@host` uses local tools without a VM. |
| `pvisor run --session` / `pvisor spawn` | Developers, scripts, CI, and evaluators integrating through subprocesses | Task IDs and stage directories for execution, review and checkpoints | Prepare the selected host, OCI, or VM executor; associate tasks through machine-readable output |
| Rust `pvisor` Runtime | Rust applications requiring direct execution and cleanup control | `PVisor`, `ExecutionHandle`, and Session service; the application owns the runtime and completes waiting and cleanup | Pin crate versions, configure executors/drivers, and follow lifecycle and persistence contracts |
| `pvisor daemon start --sandbox-server` | Platform services using an HTTP lifecycle API | Daemon sandbox ID; local admission, TTL, supervisors, and persistent state | Linux x86_64, KVM, delegated cgroup v2, trusted prepared images, and a supported guest execution engine |
| `containerd-shim-pvisor-v2` | containerd / CRI call chains | containerd task / exec identity and the corresponding task lifecycle | Linux and containerd configuration; VM execution also needs the `vm` build feature and KVM |

The CLI column below covers native tasks started with `pvisor run --session` or `pvisor spawn`. For container operations, see the [CLI reference](../../reference/cli.md). Daemon sandbox IDs and containerd task IDs cannot substitute for local container or task IDs.

## Current capability matrix {#capabilities}

Conditional support requires checking the executor, profile, and configuration. A runtime mechanism is not necessarily exposed by every frontend.

| Capability | Native CLI | Rust Runtime | Daemon Sandbox API | containerd shim |
| --- | --- | --- | --- | --- |
| Execution and cancellation | Task commands | Application owns execution handles and lifecycle | Create, inspect, delete, and TTL | Task/exec lifecycle |
| File staging, review, apply/drop | Available with explicit staging | Integrate through configuration and Session service | Not exposed | Native task review interface not exposed |
| Workspace checkpoint/fork | Subject to support conditions | Integrate through the Session service contract | Not exposed | Checkpoint not implemented |
| Full execution checkpoint/resume/fork | Supported VM profiles | Native execution-state services; the same profile limits apply | Not exposed; pause/resume controls live vCPUs only | Checkpoint and pause/resume not implemented |
| Model communication capture | Explicit Gateway configuration | Embedding application configures the Gateway driver | API not exposed | API not exposed |
| Outcomes and evidence | Task records, Bundles, and JSON output | Wait on `ExecutionHandle` or `RunningSession` and verify retained Bundles | Lifecycle state, command and file interfaces; no Run Bundle export | Task events, exit status, and I/O; no native Bundle interface |

Native execution checkpoints currently require supported VM profiles with no networking and private RAM. Restoration requires the same host boot, binary, and firmware; shared pools and other configurations have separate restrictions. See the [CLI reference](../../reference/cli.md#full-vm-execution-checkpoints) for complete conditions and capability queries.

The daemon implements partial OpenSandbox 1.1.0 and E2B Python SDK 2.59.0 profiles. Both SDKs use the shared native guest engine. Official SDK core lifecycle, command and file flows have been validated on Linux x86_64/KVM with delegated cgroup v2. Full SDK conformance and daemon density remain unestablished. Underlying VM/memory-pool tests do not replace those validations. The [daemon guide](../daemon/index.md#profile) owns interface and delivery requirements.

## Native tasks and embedded applications {#native}

Validate the local environment with an [offline task](../../start/first-run.md), then decide whether to embed the Runtime. Scripts or an existing trainer can call the CLI and use [machine-readable output](../../reference/json-output.md) to retain associations between tasks and execution results.

Rust applications directly manage executors, drivers, waiting, and cleanup. Cancellation requests, process exit, resource reclamation, and terminal publication occur at different points; retain the corresponding owners according to the [execution model](../../design/execution-model.md). See the [Runtime README](https://github.com/DeepLinkNext/pVisor/blob/main/crates/pvisor/README.md) for API entry points and [integration checks](../../reference/stability.md) for a representative workflow.

## containerd integration {#containerd}

The shim connects containerd task/exec operations to host execution or an explicitly selected VM path. It is a separate entry point from the native CLI's OCI executor, which invokes `runc`/`crun` through `pvisor spawn --executor container` and retains the native task workflow.

VM shim CPU/RAM annotations configure VM shape. Some host OCI constraints are accepted as no-ops, so their presence does not establish enforcement inside the guest. See the [shim README](https://github.com/DeepLinkNext/pVisor/blob/main/apps/shim/README.md) for registration, guest exec, mounts, and support scope. After registration, validate the controls and data paths required by the workload before deployment.

On Linux nodes, set `vm.default_network` in `/etc/pvisor-shim/config.json`
(or the file selected by `PVISOR_SHIM_CONFIG`) to supply an egress posture
when a VM task has no `io.pvisor.vm.network` annotation. Set `vm.auto_expose`
to opt in to TCP relays for eligible guest listeners inside the pod network
namespace. This requires the guest control channel and adds no authentication.
Use pod NetworkPolicy and service-level authentication for reachability.
[Shim node configuration](https://github.com/DeepLinkNext/pVisor/blob/main/apps/shim/README.md#node-config)

## Image caching is a shared service {#cache}

Publish images with `pvisor push` and use Rust CacheClient for cache diagnostics. The service entry point is `pvisor daemon start --cache-server`, which can run alongside `--sandbox-server`. The cache service supports Linux x86_64 and macOS ARM64; cache-only operation does not require KVM or sandbox cgroup prerequisites.

Cache endpoints, storage, and authentication are independent of the sandbox API. Preparing a cached image does not create the prepared-image manifest and guest bootstrap required by the daemon. See the [shared image cache reference](../../reference/shared-image-cache.md) for configuration and backend contracts.

## Hand execution back to the surrounding system {#handoff}

The caller pins inputs, associates business and execution identities, and defines timeouts, result acceptance, and retries. When waiting disconnects or an error leaves the outcome uncertain, reconcile state through the selected interface before repeating execution, scoring, or cleanup.

Validate success, failure, cancellation, and resource reclamation with the same version and environment before increasing concurrency. [RL rollouts](../rl-rollouts.md) demonstrates scoring handoff through native tasks; the [infrastructure overview](index.md) connects inference, state reuse, and capacity evaluation.
