# Image and memory optimization

Choose the isolation and file semantics first. Then compare how many jobs finish correctly with the same host budget. Count failed and unconfirmed attempts separately. For a coding task, time the checks on the final project as well as startup.

| Observation | Try | Check the trade-off |
| --- | --- | --- |
| A short command waits for a large image | Import a [published Image Pack](../reference/shared-image-cache.md#publish-a-local-image) with `pvisor image pull --from`. | A full scan still reads the whole image. Compare [cold and cached runs](../benchmarks/lazy-image-startup.md). |
| Several VMs load the same libraries | Opt into the shared pool with `pvisor run -M` on supported hosts. | Writes separate shared pages. Compare [group PSS and readback time](../benchmarks/vm-memory/index.md), and assess cross-workload sharing risks. |
| A VM waits for the next model response | Consider [idle memory offload](lifecycle.md) where supported. | Measure how long it takes to resume useful work. |
| Many branches read the same source tree | Compare [workspace checkpoints](resource-reuse.md) with fresh workspaces. | Include creation, [file access](../benchmarks/filesystem.md), review and cleanup. A shared base must remain available. |

At the VM level, measure idle CPU and time to resume together before trying [experimental vCPU offload](../design/experimental/vcpu-idle-offload/index.md). At the node level, [count completed jobs](../benchmarks/density.md) under load. The number of idle VMs that fit in memory cannot predict that count.

## The Host manages content; the guest executes tasks {#resource-layers}

The Host retrieves, verifies and caches images, responding to guest reads through file interfaces. Host-side Runtime and storage components manage RAM bases, shared pages and compressed content in supported configurations. The guest retains the kernel, tool processes and private state needed to execute the task.

This division lets execution environments use common Host content services while keeping file and memory modifications independent. See [Shared working sets and demand loading](../design/daemon/shared-working-set.md).

## Demand loading, sharing and compression {#resource-mechanisms}

The three mechanisms address untouched content, repeated content and cold content that must be retained:

| Mechanism | How it reduces overhead | Relevance to Agent execution |
| --- | --- | --- |
| **Demand loading** | Reads or decodes image content and [checkpoint RAM](resource-reuse.md#execution-checkpoints) when accessed, reducing upfront preparation | Tool calls use only part of an environment; restoration or branching need not immediately read all saved state |
| **Sharing and deduplication** | Reuses immutable image content or shares identical pages on supported RAM paths, preserving private modifications on writes | Tasks and executions can reuse similar environments and starting points with fewer duplicate copies |
| **Compression** | Stores compressible cold content in fewer bytes and decodes it when needed | Temporarily inactive state that must be retained may occupy less space even when it cannot be shared |

When two VMs hit the same [image cache](../reference/shared-image-cache.md), the host can reuse image content. That cache hit says nothing about whether their RAM is shared. With [page sharing](../design/memory-optimization/index.md) enabled, both VMs can read the same physical page while keeping writes private. A compressed block must instead be decoded and restored on access, which costs CPU time and needs a recovery buffer.

## Coordination with lifecycle management {#lifecycle-and-cost}

[Sandbox lifecycle management](lifecycle.md) uses wait progress and guest state to determine **when to pause, offload and resume**. The mechanisms above determine **how content is loaded, reused and stored**. Offload requests reclamation of resident pages; whether content in backing storage is compressed depends on the configuration.

For example, tasks can reuse the same read-only image content while pausing or offloading according to their individual waits. Content reuse and lifecycle management combine according to supported configurations; they are not all enabled by default.

When evaluating concurrent capacity, count Host caches, shared pools, private writes and recovery buffers as well as guest RAM, and observe task duration and throughput together. A local compression ratio or lower memory usage for one instance does not directly translate into an additional VM count. See [VM memory benchmarks](../benchmarks/vm-memory/index.md) and [Concurrency density](../benchmarks/density.md).
