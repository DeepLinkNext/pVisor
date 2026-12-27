# How much memory can VMs save by sharing pages?

## Motivation {#motivation}

When agents in separate VMs repeatedly read the same data, pVisor’s physical page pool can reduce the group’s resident memory. Reads preserve sharing, but writes create private copies. If each agent soon overwrites most of the data, prefer the default configuration.

Four VMs each loaded the same 64 MiB of random data. After 10 seconds idle, enabling the pool reduced group PSS from 475.0 to **281.0 MiB** with the default Linux firmware and from 424.2 to **196.5 MiB** with the experimental Rust guest kernel (RNGK). Full readback and verification took 471 ms instead of 244 ms on Linux and 466 ms instead of 206 ms on RNGK.

## Experiment design {#interpretation}

Measure the sum of proportional set sizes (PSS) for the instances and their helpers as group memory use. PSS divides shared pages among mappings: if four processes each map a page once, each counts a quarter of it. Lower group PSS means a smaller resident footprint for those processes under the same workload.

### Which data can be shared? {#dedup-modes}

pVisor compares resident 4 KiB pages. When their contents match, several VMs can read the same physical page. A write creates a copy only for the writer. **Even data that compresses poorly can be worth sharing.**

Each instance runs the same program to generate 64 MiB. Identical random data models agents loading the same read-only index. Unique random data models agents processing different inputs. Finally, filling each working set with copies of one page shows what happens when duplication is unusually high.

### What is compared? {#environment}

On a Ryzen 7 9700X running Fedora Linux/KVM, the comparison uses pVisor 0.4.0 with Linux firmware and RNGK, each with and without a physical pool. A dedicated rootless Docker 29.10.2 service provides a reference. Each group has four fresh instances with one CPU and 256 MiB each, a four-CPU group quota, 2 GiB and no swap. Host KSM is off. Group PSS includes clients, control processes and the dedicated pool or Docker service. Sharing an existing Docker daemon changes the per-group cost.

Images are local. Docker and Linux firmware form one batch, RNGK another. Each working set runs configurations in random order within its batch, once each without warmup. Ten seconds after all instances are ready, they read back the data, overwrite a quarter, then overwrite all of it. All instances verify their contents after each write. Survivors verify again after each exit. Failed content, exit, resource or interference checks invalidate the batch.

## Data and analysis {#results}

### How much memory is saved at idle? {#linux-lifecycle}

Group PSS in MiB ten seconds after all four instances are ready. One observation per cell. In all three tables the two RNGK rows come from a separate batch. Compare pool settings within each kernel only.

| Runtime | Identical random data | Unique random data | Repeated pages |
| --- | ---: | ---: | ---: |
| Docker | 513.5 | 514.6 | 515.2 |
| pVisor Linux | 475.0 | 474.9 | 475.1 |
| pVisor Linux + pool | 281.0 | 459.1 | 206.2 |
| pVisor RNGK | 424.2 | 424.1 | 424.1 |
| pVisor RNGK + pool | 196.5 | 375.1 | 122.1 |

Keeping one copy of four identical 64 MiB working sets could save up to 192 MiB of application data. Group PSS also includes pages outside that data, so it can fall by more than 192 MiB. Both kernels showed much smaller savings with unique inputs. The repeated-pages case has duplicates even within each instance, so it is a poor estimate for a typical application.

PSS excludes unmapped file cache and kernel memory. With identical random data on RNGK, PSS fell while the cgroup’s `memory.current` rose. **A PSS reduction does not directly measure memory freed on the host or extra headroom under a container limit.**

### How long does the next read take? {#readback-cost}

Identical random data only. CPU seconds are cumulative for the group over the 10-second idle window. Readback includes sequential reads, byte checks, digest computation and replies from all four instances. One observation per cell.

| Runtime | CPU s | Full readback ms | PSS after readback (MiB) |
| --- | ---: | ---: | ---: |
| Docker | 0.17 | 182 | 514.1 |
| pVisor Linux | 0.35 | 244 | 475.0 |
| pVisor Linux + pool | 4.29 | 471 | 281.3 |
| pVisor RNGK | 0.23 | 206 | 424.2 |
| pVisor RNGK + pool | 3.14 | 466 | 196.9 |

**Reading the entire working set changed PSS by less than 1 MiB in both pooled groups.** Scanning consumed CPU and full readback took longer. For short-lived tools, first check whether they stay alive long enough to reuse shared pages.

### What happens when each VM writes its own data? {#private-writes}

Starting with identical random data, each instance in turn overwrites its first 25%, then each overwrites all its data. Group PSS in MiB is recorded after each round of checks and five seconds after the last check. One observation per cell.

| Runtime | 25% rewritten | 100% rewritten | 5 s after full rewrite |
| --- | ---: | ---: | ---: |
| Docker | 514.1 | 514.1 | 514.1 |
| pVisor Linux | 475.0 | 475.0 | 475.0 |
| pVisor Linux + pool | 345.7 | 538.1 | 517.9 |
| pVisor RNGK | 424.2 | 424.2 | 424.2 |
| pVisor RNGK + pool | 261.1 | 453.9 | 430.0 |

Each VM rewrote 16 MiB, creating 64 MiB of private data in total. PSS rose by about 64 MiB from the readback level in both pooled groups. Five seconds after a full rewrite, both were still above their unpooled baselines. This observation does not establish the longer-term footprint.

For a read-only index used by several agents, look at PSS after readback. For tasks that modify their own data, measure the write phase rather than sizing concurrency from the idle minimum.

### Enable sharing {#run}

On Linux, add `-M` to each participating container, for example `pvisor run -M --rm alpine:3.20 echo hello`. Containers under the same user can connect to the same pool automatically. The experiment selects a dedicated physical pool with `--memory-pool SOCKET` to exclude unrelated VMs.

[Source summary](../../assets/benchmarks/vm-memory.provenance.json) · [Experiment protocol](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/memory/README.md#container-sharing) · [Pool configuration and limits](../../guides/daemon/index.md#memory-pool) · [Charged memory versus PSS](../../lab-notes/vm-memory-performance-analysis.md#linux-pool-curves)
