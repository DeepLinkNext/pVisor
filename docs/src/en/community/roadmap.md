# Roadmap

The current focus is reliable single-machine execution. Use the [four pillars](../why/index.md) to evaluate changes. These are acceptance goals, not claims about a released version.

| Pillar | Evidence to collect |
| --- | --- |
| Compatibility | Run the same OCI and Compose applications through create, stop, restart and removal. Check data and network behavior. Report unsupported options separately from failed or untested cases. |
| Isolation | For each executor, check what the workload can read, write and reach. Include denied operations and the effect of explicit shares. |
| Control | Interrupt a task and a writeback separately. Verify the reported outcome, retained history, selected files and remaining changes before retrying. |
| Efficiency | Compare cold and warm runs, idle CPU and resume latency, group memory and readback time, and small-file workloads at fixed concurrency. |

Native Sessions, image containers and daemon SDK profiles have separate contracts. Verify each through its own interface.

## Versioned execution and resource management {#versioned-execution}

### On main: review a version while the agent keeps working {#workspace-versions-preview}

[PR #365](https://github.com/DeepLinkNext/pVisor/pull/365) added [workspace versions](../reference/cli.md#workspace-versions) to `main`. Stable `0.4.0` does not include them. The OCI workflow requires Linux x86_64/KVM, the experimental Rust guest (RNGK) and a single eligible WAL + LSM staged bind.

Suppose an agent fixes pricing and moves on to shipping. Pause writers to pin the pricing fix. The agent can then continue while you review the saved diff or [retest it in a fresh offline VM](../reference/cli.md#version-exec). The new VM starts from the saved files and image, not a running process. Writeback still requires confirmed exit, approval and conflict checks.

!!! note "Design proposal · verify selected files before writeback"
    A passing test on the full version does not verify a subset. Today, [review staged changes and retest after writeback](../guides/review-apply.md#check-selection). Verifying the exact selection **before** writeback is a separate proposal, not a released interface.

### 1. Give callers a consistent execution result

Keep one owner for each fact in the [execution model](../design/execution-model.md#result-boundaries). Expose command outcome, installed controls, workspace readiness, writeback and verification separately where supported. Distinguish “not applicable”, “not observed” and “outcome unknown”. Losing a client response must not grant permission to retry. Test this across restarts, late exits and partial writes.

### 2. Verify the exact candidate

Consider a proposed fix to code and a lockfile. The reviewer chooses only the code. The full proposal passed its tests, but the selected project still has the old dependencies.

| Proposed step | Required behavior |
| --- | --- |
| Identify | A **Revision** identifies a workspace file state and its base. A **ChangeSet** describes the difference between states. Neither implies a full VM snapshot. Private WAL revisions and conversation history have narrower scopes. |
| Select | Combine the target baseline with the approved paths and their required dependencies. Show the resulting candidate before testing. |
| Verify | Test that candidate in a separate writable view. Bind the result to its inputs, selection, environment and test command. Keep test artifacts out of the selected files. |
| Apply | Check approval, target identity and relevant preimages again. If the candidate, inputs or baseline changed, stop and request a fresh review and verification. Preserve the existing batch recovery protocol. |
| Retain | Protect bases referenced by active branches, pending approvals and unresolved writes. Enforce storage budgets without silently deleting evidence needed for recovery. |

Acceptance test: exclude the lockfile, introduce a conflicting host edit, then interrupt a write in a separate trial. A passing test on the full proposal must not authorize the subset. A conflict must preserve the host edit. A lost acknowledgement must lead to reconciliation of the original batch.

### 3. Choose resources within the contract

Extend [backend selection](../design/architecture.md#backend-selection) to explain why a guest, storage mode and memory strategy fit the request. Reject unsupported mandatory capabilities before launch. Preserve live mounts and ordinary volume behavior. Do not switch backends by rerunning a dispatched command.

Compare latency per attempt, shared costs across branches and completed jobs per node at fixed isolation and resource limits. Measure preparation through the final check, including writeback where requested. Report model waits and human review separately. Use the [workload benchmarks](../benchmarks/index.md) to decide which optimizations warrant defaults.

## Reliability work {#reliability}

| Work | Acceptance criteria |
| --- | --- |
| Local lifecycle/staging reliability | Regressions for completion, cancellation, timeout, fork and batch apply on macOS/Linux; inspect records and remaining changes after failure |
| Boundaries agree with evidence | Verify file/network controls per executor; Bundles distinguish plans, installation receipts, unobserved counts and zeros; labels cannot hide missing controls |
| Gateway forwarding reliability | Verify long streams, backpressure, disconnection, model waits and shutdown without storing conversations |
| Replay validation | Pin supported versions per adapter; verify complete tool batches and the first continuation-request boundary; reports state samples and limitations |
| Documentation/distribution consistency | Entry examples run; each default behavior has one authoritative definition |

Before adding a public feature, provide implementation, validation scenarios, limitations and release notes. Define acceptance criteria before changing data contracts, boundaries or public commands.

## Installation and integration {#installation-and-integration}

Start with the [installation guide](../start/installation.md) for wheels, native archives and Homebrew. Distribution work focuses on installation diagnostics, a standalone installer and end-to-end acceptance of package entry points. SDK proposals depend on the interfaces needed by platform integrations. [Distribution plan](releasing.md#distribution-plan)

Linux host selective egress still uses a cooperative proxy, so the `--safe` label cannot establish a non-bypassable boundary. The proposed work combines a controlled proxy exit with host network isolation and validates cleared proxy variables, direct sockets and access to helper processes. See [network boundaries](../guides/policies/network.md#网络边界) for existing enforced-egress options and platform differences.

## Small-file delivery for lazy images {#lazy-image-small-files}

Implemented: [Image Pack V1](../design/experimental/image-pack/index.md) supports image publication and on-demand reads of compressed data. See the [container startup measurements](../benchmarks/lazy-image-startup.md).

Next acceptance work:

- Measure first useful tool call, complete-task time, P95/P99, S3 requests, downloaded bytes and decompression amplification for real Python imports, Node.js dependency loading and builds/tests.
- Cover cold metadata, cold content and concurrent tasks separately, including first publication and service-side staging. Profile guest execution, metadata, verification and decompression in local scans before attributing whole-path differences to one component.
- Evaluate adjacent-request coalescing and prefetch beyond existing bounded caches/miss coalescing, avoiding useless reads; validate mmap, copy-up, exports and remote faults.
- Improve O(N) publication metadata planning and the 64 MiB single-index limit; design pack retention and safe GC without age-based deletion of shared content.

## Single-node daemon {#daemon}

The [daemon](../guides/daemon/index.md) provides image preparation, a default native guest engine and real-VM validation of the OpenSandbox 1.1.0/E2B Python SDK 2.59.0 core flows. Next work expands protocol regressions, lifecycle failure recovery and fixed-budget measurements. Stage/apply, checkpoint/fork APIs and automatic node-resource acquisition remain unwired; full SDK conformance, production density and hostile multi-tenant assurance require separate acceptance.

## L2 and L3 milestones

!!! note "Under construction"
    The entry criteria and gap list for L2/L3 are not final, and no schedule is set. The requirements and acceptance criteria below describe the current work. For the level definitions see the [supervision levels and execution scale](#trust-ladder); for the capacity rationale see [concurrency density](../benchmarks/density.md).

### L2: policy and evidence gates

Entry criteria (TBD): define exemption rules, evidence requirements and failure fallback over existing local concurrency; use measured concurrency limits and resource models for capacity planning; see [concurrency density](../benchmarks/density.md).

Acceptance criteria:

- Batch review is reproducible: aggregate by workspace and apply in batches; see [run many agents on one host and review them in batches](../guides/parallel-agents.md).
- CI integration provides a copyable workflow example, states the meaning of `apply` (who reviews, when it merges), and has regressions for failure and timeout paths; see [run agents in CI](../guides/ci.md).

### L3: clustered execution, centralized evidence

Entry criteria (TBD): define scheduler responsibilities. pVisor provides execution semantics and evidence; Kubernetes and Ray handle cross-node orchestration; see [cluster execution](../design/research/index.md).

Acceptance criteria:

- Give a gap list and staging plan for integration with external cross-node schedulers and for auditing after evidence is centralized. pVisor does not provide a cluster-wide control plane; the single-node daemon has no global DAG or distributed lease.
- The capacity rationale is shared with L2: [concurrency density](../benchmarks/density.md).

## Supervision levels and execution scale {#trust-ladder}

The L0–L3 labels remain a reference for supervision: L0 approves individual commands, L1 reviews individual results, L2 spot-checks using policy and evidence, and L3 focuses on audits and exceptions. Execution scale can be one task, local concurrency, or multiple machines scheduled by an external system; scale and human involvement are independent axes. Increasing concurrency does not establish L2/L3 acceptance rules. The milestones above still require their respective entry conditions and acceptance criteria.
