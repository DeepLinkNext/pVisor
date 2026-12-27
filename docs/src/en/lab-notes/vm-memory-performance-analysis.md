# Sharing memory across four instances: Linux FW, RNGK and Docker

## Why measure both charged memory and PSS? {#linux-pool-curves}

With identical random data, enabling the physical pool brought RNGK group PSS from 425.7 to 198.4 MiB, but the cgroup charge only fell from 408.1 to 387.4 MiB. For Linux FW the two drops were about 194 and 179 MiB respectively. **The lowest-PSS configuration was not the one with the lowest charge.**

PSS apportions resident pages across mappings. `memory.current` accounts by cgroup ownership, including some unmapped cache and kernel memory. Shared file pages may be charged elsewhere. Subtracting the two does not measure a leak. This run did not collect the `memory.stat` breakdown needed to investigate the RNGK gap.

## Experiment design {#pool-design}

Linux x86-64/KVM, KSM off. Each group ran four fresh instances with 1 vCPU and 256 MiB RAM each (one CPU quota and a 256 MiB limit for Docker). The group had a four-CPU quota, 2 GiB and no swap. Accounting includes CLI clients, control processes and the dedicated physical pool or private rootless Docker service. Deployments sharing an existing Docker service have different costs.

The same static program generated 64 MiB per instance. Identical random data matched across instances, unique random data varied by instance, and the repeated pattern used one page throughout. Each pattern ran five configurations in random order, once each. The 60-second window started when all four instances were ready. Scanning could begin during startup.

## Idle memory and readback cost {#pool-static-results}

Memory is in MiB for the group at 60 seconds. CPU seconds cover the observation window. Readback includes sequential reads across all four instances, byte-for-byte checks, SHA-256 and replies, not just memory access. `+ Pool` denotes an explicit connection to a dedicated physical pool.

| Data | Configuration | Charged MiB | PSS MiB | CPU s | Readback ms |
|---|---|---:|---:|---:|---:|
| Identical random | Docker | 450.8 | 512.4 | 0.08 | 178.9 |
| Identical random | Linux FW | 453.5 | 476.7 | 0.96 | 247.4 |
| Identical random | Linux FW + Pool | 274.6 | 282.9 | 6.49 | 485.4 |
| Identical random | RNGK | 408.1 | 425.7 | 1.06 | 229.7 |
| Identical random | RNGK + Pool | 387.4 | 198.4 | 6.01 | 486.1 |
| Unique random | Docker | 408.7 | 516.4 | 0.08 | 181.8 |
| Unique random | Linux FW | 453.6 | 476.8 | 0.97 | 236.8 |
| Unique random | Linux FW + Pool | 440.0 | 461.1 | 8.69 | 254.6 |
| Unique random | RNGK | 406.5 | 425.8 | 0.93 | 244.6 |
| Unique random | RNGK + Pool | 413.9 | 376.9 | 8.40 | 413.6 |
| Repeated | Docker | 409.6 | 514.9 | 0.09 | 157.3 |
| Repeated | Linux FW | 453.8 | 475.9 | 1.35 | 218.5 |
| Repeated | Linux FW + Pool | 199.8 | 207.6 | 5.59 | 446.0 |
| Repeated | RNGK | 406.3 | 425.0 | 1.40 | 242.4 |
| Repeated | RNGK + Pool | 313.5 | 122.2 | 5.20 | 430.1 |

With identical random data, both pooled groups were near their final PSS by five seconds, but full readback took about twice as long as without the pool. With unique random data, both pooled groups used more than eight CPU seconds and the RNGK charge increased by 7.4 MiB.

## Full readback and private writes {#pool-readback}

For identical random data only, cells show **charged / PSS** in MiB. Each instance in turn rewrote its first 25%, then in a second pass rewrote all its data. All four instances verified their contents after every write.

| Configuration | After readback | 25% rewritten | 100% rewritten |
|---|---:|---:|---:|
| Docker | 452.1 / 512.8 | 452.3 / 512.8 | 452.4 / 512.8 |
| Linux FW | 453.8 / 476.8 | 453.6 / 476.8 | 453.8 / 476.8 |
| Linux FW + Pool | 274.5 / 283.3 | 341.7 / 347.3 | 542.6 / 540.2 |
| RNGK | 407.9 / 425.7 | 407.5 / 425.7 | 408.0 / 425.7 |
| RNGK + Pool | 388.6 / 199.0 | 455.3 / 263.3 | 656.7 / 456.3 |

Readback changed PSS by less than 1 MiB in both pooled groups. Rewriting a quarter added about 64 MiB each, consistent with four private 16 MiB regions. After full rewrites both pooled groups exceeded their unpooled baselines in charged memory. These readings follow verification immediately; there was no later reclamation window to establish steady state.

## Sources and limits {#run}

Local batch `benchmark/memory/.data/cli60-01/`: 15 groups, 60 instances and 870 successful content checks, including survivor checks after individual exits. The CLI was frozen before merging upstream changes and ran the [static worker](https://github.com/DeepLinkNext/pVisor/blob/cab3b52236abafd5e0592c275ce618b369eefb1d/benchmark/memory/native_worker.rs). CLI SHA-256: `0731d7c70966c7f063e71dabc33ad576abfbeae3a53a7698cc88f2079f39f95f`.

This single CLI diagnostic is separate from the seven configurations in [Criterion `capacity/pool`](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/memory/README.md). It did not test KSM, compression, shared libraries or long-term density. Do not pool it with older curves or infer a stable ranking.
