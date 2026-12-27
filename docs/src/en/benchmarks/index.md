---
description: Measured startup, review, filesystem, network, and capacity results for pVisor alongside Docker, Firecracker, QEMU, and Podman, with their conditions.
---

# Which workloads fit pVisor?

## Motivation {#motivation}

For short jobs on fresh cloud workers, evaluate on-demand image loading when a tool reads only part of the image. With a warm cache, compare VM startup and tool execution separately. For parallel agents, measure memory and completed tasks together. If the job also edits a project, include review and writeback in the total cost.

With an empty cache, a shell in the Python image returned its first output in 253 ms with pVisor Linux using a prepublished Image Pack versus 1,437 ms with a full Docker pull. In the separate local Alpine pilot, the medians were 124 ms for pVisor Linux and 94 ms for Docker.

<!-- measurement-status:start -->

Filesystem covers nine configurations and 19 layered workloads, with three independent environments per cell and three resident rounds; see its [coverage note](filesystem.md). [Lazy loading](lazy-image-startup.md) compares startup time and transfer for full Docker pulls and on-demand Image Pack reads under both pVisor kernels.

<!-- measurement-status:end -->

## Experiment design {#interpretation}

Measure the startup, tool execution, apply and resource occupancy that produce one accepted result as the cost of that result. That cost decides which execution mode fits a workload; lower cost for the same verified result means the workload runs more cheaply.

Comparisons of the two pVisor VM kernels hold the workload and resource settings fixed and report the default Linux firmware and experimental Rust native guest kernel (RNGK) separately. The [startup experiment](startup.md) uses the same local image for Docker, Linux firmware and RNGK in 30 rounds after one warmup round. Native and the reference VMs run separately, with three warmups and 60 samples each.

Repair uses 60 samples per backend with three warmups; filesystem covers nine configurations and 19 workloads with three fresh environments per cell and three rounds each; review uses 30 samples and three warmups; network uses 30 independent batches with 256-request medians; capacity uses five rounds per concurrency under a shared two-core, 2 GiB, zero-swap budget. Image loading uses 30 rounds per workload, each starting with an empty cache and then reusing the cache for a fresh instance. CPU, budgets and cache states belong to each topic; different topics do not form a matched-configuration ranking.

Valid timings pass correctness checks; failures and skipped observations stay explicit, with no speed-based exclusions. Cohorts are not pooled. P95 is descriptive and omitted below 30 samples, public P99 is omitted, and separated clusters are reported with counts and per-cluster medians.

### Isolation and resources {#reference-resources}

The Image Pack experiment uses a private rootless Docker daemon with overlay2. Firecracker and QEMU use private ext4; pVisor VM uses virtio-fs and different kernels. These are complete-configuration costs, not a pure VMM or security ranking. Engineering A/B work stays in lab notes, with complete data retained locally.

## Data and analysis {#results}

Layered filesystem tasks use retests from 2026-10-25, based on main `92a4ce4e`. Other topics retain the cohorts and scopes stated on their pages. Experiments are summarized separately without pooling samples; filesystem N=3 is exploratory and does not establish reliable tails.

| Question | Measured level (sampling scope on each topic page) |
|---|---|
| [Startup latency](startup.md) | Local Alpine pilot, median first output: pVisor RNGK 88 ms, Docker 94 ms, pVisor Linux firmware 124 ms |
| [Repair completion](agent-tasks.md) | staged 0.64 s; Docker 0.81 s; VM 3.25 s; QEMU microvm 1.40 s |
| [Layered filesystem tasks](filesystem.md#complete-task) | 2026-10-25, N=3, three publication rounds: pVisor VM 11.675 s; pVisor VM + writeback 6.171 s; Docker 1.637 s; Firecracker (stock kernel) 5.074 s; QEMU q35 3.170 s; QEMU microvm 3.433 s |
| [Review workflow](supervision-cost.md) | 10,000 files: stage 141 ms; Git 248 ms; reflink 343 ms |
| [Network](network.md) | Eight-thread small requests: native 0.69 ms; host proxy 10.09 ms; VM 2.10 ms |
| [Active capacity](density.md) | 2 GiB: stage/Podman pass all five rounds at 32; VM at 16 |
| [Lazy loading](lazy-image-startup.md) | Median cold start for a shell in the Python image: 1437 ms for Docker with a full pull, 253 ms for pVisor Linux and 171 ms for RNGK on demand |

For repeated workloads, compare [page sharing and readback time](vm-memory/index.md) before estimating how many active tasks fit. For sparse edits to a large project, compare [staging and Git worktrees](supervision-cost.md) separately.

Network has 510 valid batches. Capacity retains all 320 batches, including 57 failures. These experiments remain separate and do not form one capacity or speed ranking. Daemon throughput, density and history costs are unmeasured.

Net physical-memory savings and useful-task density from compression, trimmed-kernel benefits, full Ubuntu and macOS comparisons are not yet validated on current artifacts; no advantage is claimed for them. Cloud services, gVisor/Kata and complete RL throughput have no matched ranking. Apply, network, isolation and replay require their own evidence and cannot be inferred from these short tasks.

[End-to-end tasks](agent-tasks.md) combines tool waiting, workspace lifecycle and CLI compatibility to analyze Agent sandbox, container, VM and cloud tradeoffs. [Reinforcement learning](compare-rl-infra.md) maps tool costs, active capacity and historical-prefix preparation to rollouts; full training throughput and reward are unmeasured.

### Prepared environments {#reference-env}

Startup, filesystem and task cohorts share one prepared tool environment, and every table pins its artifacts by digest. A table describes that pinned release, not a current third-party release.

### Complete distributions {#full-ubuntu}

Ubuntu uses its distribution kernel, initrd, systemd and private disks; pVisor reuses prepared tool directories. The comparison answers deployment waiting, rather than isolating VMM cost.

### QEMU complete distributions {#full-ubuntu-qemu}

q35 and microvm use one Ubuntu template. Their samples and percentiles remain separate from other cohorts.

### Tasks and resources {#product-v1}

Apply, network, isolation and replay use their own task sets and cohorts; none of them inherits the numbers in the table above.

### Engineering experiments and data retention {#evidence-format}

Engineering A/B, instrumented profiles and diagnostic probes remain in [technical analysis](../lab-notes/filesystem-performance-analysis.md), outside cross-product main tables.

Markdown retains user-facing tables, with shared CSV downloads only for necessary user statistics. Static tables already in articles, per-round/per-environment records, historical tables and engineering intermediate tables do not receive additional exports by default. Complete CSV/JSON, raw reports, individual samples, logs, artifact manifests and frozen harnesses remain in their local cohorts or the `benchmark/.data/docs-assets-prune-20261018/` documentation data archive, outside the published site. Dynamic JSON is limited to display tables needed by the build; public engineering figures use SVG. See the [runner manual](https://github.com/DeepLinkNext/pVisor/blob/555e750105e8072e0b85030dfb36226c66dae206/benchmark/pvisor/README.md) for reproduction and retention rules.

### Measurement coverage of the new framework {#measurement-coverage}

This table separates new measurements from historical evidence. Data is updated only when metrics, inputs, configurations and correctness gates match. Ready, normal exit, internal tool timings, memory and correctness do not substitute for one another. Unprepared experiments produce no new numbers; historical conclusions apply to their original cohorts.

|  | Data status | Measured scope |
| --- | --- | --- |
| [agent-tasks](agent-tasks.md) | Historical data | Original metrics and sources retained; no matching new measurements |
| [compare-rl-infra](compare-rl-infra.md) | Historical data | Original metrics and sources retained; no matching new measurements |
| [density](density.md) | Historical data | Original metrics and sources retained; no matching new measurements |
| [filesystem](filesystem.md) | Partially rerun | Nine modes including Docker, Firecracker, QEMU q35/microvm; 12 mechanisms, four resource anchors, three tasks; Ready excludes exit; N3 fresh environments with three resident rounds |
| Overview | Historical data | Original metrics and sources retained; no matching new measurements |
| [isolation-tests](isolation-tests.md) | Historical data | Original metrics and sources retained; no matching new measurements |
| [lazy-image-startup](lazy-image-startup.md) | Partially rerun | Image Pack V1 vs full OCI pulls: two images, three tasks, 30 cold and warm rounds each |
| [network](network.md) | Historical data | Original metrics and sources retained; no matching new measurements |
| [replay-fidelity](replay-fidelity.md) | Partially rerun | Whole CLI time for fixed task 0; historical 20-task distributions are separate |
| [startup](startup.md) | Partially rerun | First output from fresh instances; same-image Docker and pVisor VM comparison is exploratory |
| [supervision-cost](supervision-cost.md) | Historical data | Original metrics and sources retained; no matching new measurements |
| [vm-memory](vm-memory/index.md) | Partially rerun | Four instances, three working sets; 10 s idle, readback and private writes, one run each |

Filesystem coverage refers to the nine-mode, 19-workload N3 protocol, with four incomplete resource cells; historical N5/N30 data does not fill those gaps.

### Sources and reproduction {#run}

[Nine-mode layered statistics](../assets/benchmarks/data/filesystem/layered-references/filesystem-layered-references-levels.csv) · [Ready](../assets/benchmarks/data/filesystem/layered-references/filesystem-layered-references-ready.csv) · [Provenance summary](../assets/benchmarks/filesystem-layered-references/provenance.json)

Complete CSV/JSON and raw records for other topics remain in their local cohorts or the documentation data archive.

[Reproduction manual](https://github.com/DeepLinkNext/pVisor/blob/555e750105e8072e0b85030dfb36226c66dae206/benchmark/pvisor/README.md)

> Historical cohorts retain their pinned sources, artifacts and timing scope. See the [benchmark registry](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/registry.csv) for active experiments and preparation status.
