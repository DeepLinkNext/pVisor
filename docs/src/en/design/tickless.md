# From tickless to an event-driven agent runtime

**pVisor aims to let agents keep their execution state while giving up CPU time they cannot use.** An agent waiting for a model response needs its processes, working directory and connections for the next step. Retaining that state costs resources. With no new input, runnable task or work due, the host has no reason to schedule the agent repeatedly just to confirm it is still waiting.

pVisor gives each container a separate guest kernel, placing tool system calls and internal scheduling behind a hardware virtualization boundary. That choice has a cost: every additional container brings another kernel that could wake periodically. **Tickless scheduling removes routine checks on idle vCPUs. An event-driven runtime extends that principle to the host by scheduling work when an event can advance a task.**

**Implementation scope:** The [x86 timer in the Rust guest](#guest-clock) schedules wakeups by event. Linux firmware remains the default guest. Extending the same principle across devices, host services and multiple VMs is a [runtime design goal](#host-design). Capacity and tail latency at high VM density remain unverified.

## Separate execution from waiting {#agent-wait}

A coding agent searches a repository, sends context to a model, blocks in `read` and runs tests when the answer arrives. The application follows one sequential path. The host needs compute for the search and enough state to keep the process and connection alive during the wait. A response, connection error or timeout gives the thread a reason to run again.

Consider the [OverlayNet VM network path](overlaynet.md#vm-request-path):

1. **Submit.** The guest handles socket calls and TCP, sending frames through virtio-net. The host checks egress policy and manages the upstream connection. Ordinary byte forwarding leaves the TLS session at the application endpoints.
2. **Yield.** The reader blocks when no data is available. If a background build can still run, the guest keeps scheduling it. Only a vCPU with no runnable work enters idle. The host can give the physical core to another sandbox.
3. **Wake.** Response data reaches the guest through the virtual NIC. A device interrupt can wake the vCPU early. If the timeout comes first, the timer provides another wake path. The guest checks the socket state to determine whether to return bytes, report an error or keep waiting.
4. **Recheck.** An interrupt is a reason to look. Another thread may have consumed the data, or a previous timer may have been cancelled. Queue contents and current deadlines determine whether work can proceed. One notification need not complete one request.

The agent can keep its blocking code. A cache hit can return entirely inside the guest. When an operation blocks, the runtime needs to know who can keep working and who can sleep. Longer waits may also allow [resident memory reclamation](offload/index.md). Devices can still access RAM while vCPUs are parked, so offload requires separate [device and memory coordination](vm-runtime.md#freeze).

## Why put a kernel boundary between containers? {#kernel-boundary}

Conventional Docker containers on Linux isolate processes and resources with mechanisms such as namespaces and cgroups. Their system calls still enter the same host kernel. A pVisor VM container adds a hardware virtualization boundary. Two agents can create threads, pass data through pipes and set timers against separate guest kernel state.

| Work | Conventional Linux Docker container | pVisor VM container |
| --- | --- | --- |
| Tool scheduling and process timers | The host kernel manages each task and timer. | The guest manages internal tasks and logical deadlines. The host schedules vCPU and device threads. |
| `getpid`, local pipes and tmpfs files | The shared kernel handles the calls. | The guest can complete them without requesting host service for each call. |
| Exported workspaces and external connections | Requests use host filesystem or network paths. | Virtual devices connect to host file services or controlled egress. The host still performs backend work. |

Separate kernels isolate two kinds of work that would otherwise enter a shared kernel:

- **System calls.** Agents run build scripts and third-party tools from different sources. Each guest kernel interprets its tools' syscall numbers, arguments and user pointers. Compared with conventional Linux Docker containers, this adds an isolation boundary between tools and the host kernel. The host must validate device requests, memory ranges and resource permissions at that boundary.
- **Scheduling and wakeups.** Suppose a test starts 100 worker threads on two vCPUs and uses pipes to exchange results. The guest queues and wakes those 100 threads. The host schedules two vCPU threads without creating a host scheduling entity for each worker. A guest thread switch need not cause a host thread switch.

If all 100 workers read exported files at once, the host device queues, filesystem and storage still see that pressure. The host still has to protect KVM, the VMM, virtual devices, shared files and network services, and pay for VM startup and memory. See [Isolation mechanisms and limits](isolation.md).

Now suppose all 100 workers block waiting for the next input batch. A periodic tick can still make the host wake a vCPU, enter the guest, check the run queue and execute `HLT` again. Both schedulers did work, yet no tool made progress. Conventional Docker containers have no per-container virtual timer interrupt. Keeping separate kernels practical across many idle sandboxes requires eliminating that recurring wakeup.

## Keep idle instances from creating a timer storm {#timer-storm}

**Why stop the idle tick?** In the [complete 64-VM Firecracker comparison](#wake-overrun), all applications were waiting, with no periodic work. With Linux forced to keep ticking at idle, the host scheduled vCPUs about 16,070 times per second. Firecracker processes consumed 238.87 ms of CPU time per second, nearly a quarter of a logical CPU. With the same kernel's default idle tick suppression, the readings were 143 schedules and 11.53 ms. Fixed-frequency checks add up as the idle population grows, even when agents have no new work.

**Why is tickless alone insufficient?** In the [128-VM application wait experiment](#wake-overrun), both groups used the default Linux idle policy. Each VM woke every 10 ms. With aligned deadlines, 70.1% of waits returned at least 1 ms late. With evenly staggered deadlines, none of 76,800 waits reached that delay. Even with similar scheduling rates, clustered expirations can leave runnable vCPUs waiting for CPU.

The two experiments impose different design constraints. **The first changes how often the system checks for work. The second keeps the number of waits fixed and changes only their timing.** Staggering ticks leaves the total number of idle checks intact. Suppressing idle ticks still lets aligned application deadlines create queues. Removing accounting ticks on busy CPUs requires separate evidence on syscall cost, scheduling fairness and cross-CPU timer correctness.

Without a periodic check, the wake path must guarantee progress on its own. A device might complete a request between the consumer finding an empty queue and going to sleep. The consumer must arm notifications and recheck the queue before sleeping, processing any work it finds. Otherwise a missed notification could strand the request until an unrelated event arrives.

### When must a vCPU run again? {#guest-clock}

On Linux x86_64/KVM with a TSC-deadline local APIC, the Rust guest combines five deadlines: the compatibility tick, wall timers, CPU timers, preemption and idle waits. Each vCPU needs to schedule only its next check. Devices and other CPUs can interrupt it earlier.

| State | What determines the next check |
| --- | --- |
| Single vCPU, one busy task | No competitor needs a preemption deadline. Execution intervals replace the 1 kHz accounting tick. Wall and CPU timers can still expire. |
| Multiple vCPUs, some busy | The boot CPU owns the shared wall queue. Other CPUs request a rearm asynchronously and coalesce duplicate notifications. Busy CPUs retain 1 kHz accounting so process timers include work on other CPUs. |
| Idle x86 vCPU | The guest stops renewing the compatibility tick. On SMP a short idle interval can reuse an armed tick. If it fires while idle, it does not restart. A long wait rechecks the required wakeup. |
| aarch64 Rust guest | Interval accounting uses the architectural counter. Interrupt delivery still uses the periodic architectural timer. |

Time advances independently of interrupt delivery. In x86 wall-deadline mode, even the coarse clocks can read monotonic time at millisecond resolution without a dedicated refresh interrupt. CPU time accrues only while a task runs. The guest deducts scheduling delay reported by KVM; HVF lacks that correction.

**Logical deadlines belong to tasks. The hardware interrupt belongs to the vCPU.** Consider two tasks alternating on a pipe. The writer wakes the reader and then blocks. Cancelling one hardware alarm and programming another on every handoff would make hardware writes scale with context switches. A busy single vCPU can keep an earlier interrupt and update just the logical deadline. A new earlier deadline advances the interrupt immediately. On delivery the guest processes only events that are still valid and due.

Similarly, `ITIMER_VIRTUAL` counts only user time. A system call can postpone expiry, so the existing check is still early enough. An early wakeup rechecks the budget and can defer the next estimate until user return. `ITIMER_PROF` advances in both modes. Pending timers need no queue scan on every syscall.

## How the host handles many waiters {#host-design}

A fully event-driven runtime also needs to bound work crossing the VM boundary. Every wait raises three design questions: **Who holds the pending state? Which event permits progress? Where does admission stop when resources run out?**

| Wait | Existing mechanism | Host-wide design work |
| --- | --- | --- |
| Guest waiting for input | An idle vCPU can halt. Single-vCPU x86/KVM also offers optional idle handoff with a bounded wait window. | Avoid a separate host probe loop per silent instance. Resume on input or the nearest deadline. |
| File and network I/O | [Device queues](vm-runtime.md#virtio) own in-flight requests. [Network flows](overlaynet.md#flow-state) use bounded buffers and backpressure. | Bound work per turn and total backlog so one busy sandbox cannot starve other completions. |
| Lifecycle and maintenance | The [single-node daemon](daemon/index.md#admission) accounts for capacity at creation. | Schedule eligible maintenance together and stagger it within allowed windows. Preserve user timeout and cancellation semantics. |

Return to the model request. Suppose 1,000 sandboxes each have a host task checking for a response every 10 ms. Even if every guest suppresses idle ticks, the host still performs 100,000 checks per second. A single thread scanning every sandbox every 10 ms reduces the thread count while doing just as many checks. For connections that support readiness notifications, the runtime should register waiters and timeout deadlines. When one connection receives data, only the work associated with it needs to proceed.

If all 1,000 connections become ready together, tickless scheduling cannot eliminate that work. The host should bound how much work it takes from each sandbox per turn so others can make progress, apply backpressure to new requests at capacity and reserve processing time for completions and cancellation. Only runtime-owned maintenance that tolerates delay is eligible for staggering. Smoothing host load must preserve precise user deadlines.

## Firecracker measurements: periodic work and wake bursts {#firecracker}

**Count how often idle vCPUs run, then check how tightly those runs cluster under load.** With periodic ticks forced on in 16 idle VMs, the host scheduled vCPUs about 4,004 times per second. With the default Linux timer policy and 16 applications waking together every 10 ms, it scheduled them about 1,672 times per second, yet they accumulated more time waiting to run.

On 2026-12-13, Firecracker 1.13.1 ran Linux 6.1.141 guests on KVM on two logical CPUs of a Ryzen 7 9700X. Each VM had one vCPU and 96 MiB. Group swap was disabled. The 1–16 VM batch had a 1.8-core quota and a 2.25 GiB memory limit. VMs booted serially at each step. Measurements started after all guests were ready. Each condition reports the median of three two-second windows. All 62 launches exited cleanly, with no discarded windows or CPU throttling. Pinning exposed local contention without saturating the machine.

### Idle checks accumulate with VM count {#idle-sweep}

Each step ran default Linux first, then a fresh group with `nohz=off` on the same kernel. The forced periodic group recorded about 250 local timer interrupts per second per guest. CPU sums all Firecracker processes; 1,000 ms/s occupies one logical CPU. Schedule counts come from host vCPU thread `schedstat` timeslices, distinct from physical interrupts.

![Idle vCPU schedules roughly double with each doubling of VM count under forced periodic ticks. At 64 VMs the rate is about 16,070 per second versus 143 with default Linux.](../assets/diagrams/design/timer-idle-scaling.svg)

Each horizontal step doubles VM count. Each vertical step multiplies the scheduling rate by ten. Both lines rise with VM count, roughly two orders of magnitude apart. The dashed divider separates the independent 1–16 and [32–128 VM](#wake-overrun) batches. The forced periodic run stopped at 128 VMs, so its line ends at 64.

| VMs | Default idle CPU (ms/s) | Forced periodic CPU (ms/s) | Default schedules/s | Forced periodic schedules/s |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 0.21 | 5.76 | 2.5 | 250.5 |
| 2 | 0.41 | 9.95 | 5.0 | 501.0 |
| 4 | 0.84 | 18.39 | 9.0 | 1,003.4 |
| 8 | 1.51 | 34.69 | 18.0 | 2,002.5 |
| 16 | 2.89 | 61.28 | 36.0 | 4,004.3 |

Default Linux already suppressed most idle ticks. The forced periodic group shows the cost of continuous maintenance. Its counts alone cannot establish that interrupts arrived simultaneously.

### With the same number of waits, phase matters {#wake-bursts}

In the default Linux group, each VM issued 200 absolute timed waits per window at a 10 ms period. Deadlines were either aligned or evenly spaced. Each cell shows **aligned / staggered**. For each period, count the most VMs returning within any continuous 1 ms interval. Take the median across 200 periods and then across three windows. Runqueue wait sums time that runnable vCPU threads spent waiting for host CPU. It is not the latency of one request.

| VMs | Returns clustered in 1 ms (VMs) | Aggregate host runqueue wait (ms/s) | Firecracker CPU (ms/s) |
| ---: | ---: | ---: | ---: |
| 1 | 1 / 1 | 0.004 / 0.000 | 5.65 / 5.92 |
| 2 | 2 / 1 | 0.273 / 0.026 | 10.00 / 11.64 |
| 4 | 4 / 1 | 86.188 / 0.020 | 20.64 / 17.99 |
| 8 | 8 / 1 | 188.983 / 0.015 | 40.21 / 27.30 |
| 16 | 16 / 2 | 625.957 / 0.391 | 84.63 / 61.00 |

At 16 VMs, all guests returned within 1 ms in 595 of 600 aligned periods and in no staggered period. Across the three windows, aggregate wait ranged from 457 to 652 ms/s when aligned and 0.028 to 2.448 ms/s when staggered. Local queueing was visible even with average CPU use far below quota.

Clustering uses calibrated guest clocks and observes application returns, not simultaneous host wakeup tracepoints. In the 1–16 VM batch, half the shortest round trip per calibration was at most 145 µs. Pre- and post-window offset estimates differed by less than 49 µs. The [diagnostic setup, definitions and evidence digests](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/vm/timer-wake.md) support a mechanism analysis under these conditions only. The test did not compare pVisor with Firecracker or measure Docker, foreground P99 or host capacity limits.

### Extended sweep: when wakeups miss deadlines {#wake-overrun}

As more vCPUs queue, some applications return in a later millisecond. Counting returns in a single millisecond can then hide the delay caused by a burst. Subtracting the target deadline from the time `clock_nanosleep` returns gives the lateness on each guest's own monotonic clock, independent of cross-VM calibration.

![At 32, 64 and 128 VMs, P95 lateness is 1,265, 2,108 and 3,241 µs for aligned waits versus 90, 79 and 82 µs for staggered waits.](../assets/diagrams/design/timer-wake-latency.svg)

Each point is the P95 of all waits at that VM count and phase, with 600 waits per VM. The dashed divider separates independent batches. The lines cross at small VM counts. The first measured step where aligned P95 exceeded 1 ms was 32 VMs. Staggered P95 stayed below 100 µs from 32 through 128 VMs.

A separate batch on the same day kept the two logical CPUs, 1.8-core quota, kernel, disk and per-VM configuration. The [experiment record](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/vm/timer-wake.md#extended-sweep) lists the group memory caps. The batches are reported separately. The table gives medians of three two-second windows. Idle columns show **default / forced periodic**; application columns show **aligned / staggered**.

| VMs | Idle CPU (ms/s) | Idle schedules/s | Firecracker CPU during waits (ms/s) | Aggregate vCPU wait (ms/s) | Returns in 1 ms (VMs) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 32 | 5.97 / 120.01 | 71.5 / 8,010.2 | 156.58 / 93.97 | 1,617.35 / 0.082 | 32 / 4 |
| 64 | 11.53 / 238.87 | 143.0 / 16,069.7 | 285.80 / 183.08 | 5,337.30 / 5.680 | 48.5 / 7 |
| 128 | 22.84 / stopped | 288.9 / stopped | 537.25 / 413.42 | 18,150.07 / 11.675 | 60 / 13 |

Each VM performed 600 waits per phase. Counts cover all waits within each step and phase; P95 describes those observations only. At 10 ms late, the next deadline has already arrived. The application may return from consecutive waits immediately to catch up.

| VMs | Waits per phase | ≥1 ms late (aligned / staggered) | ≥10 ms late (aligned / staggered) | P95 lateness (µs, aligned / staggered) |
| ---: | ---: | ---: | ---: | ---: |
| 32 | 19,200 | 2,373 / 0 | 0 / 0 | 1,265 / 90 |
| 64 | 38,400 | 15,528 / 0 | 0 / 0 | 2,108 / 79 |
| 128 | 76,800 | 53,807 / 0 | 0 / 0 | 3,241 / 82 |

At 64 VMs, vCPU scheduling rates were similar: about 6,546 times/s aligned and 6,542 staggered. Yet 40.4% of aligned waits returned at least 1 ms late. All 64 guests returned within 1 ms in only two of 600 periods. Several vCPUs can wait for the same core simultaneously, so aggregate wait can exceed 1,000 ms per second.

**At 128 VMs, 70.1% of aligned waits returned at least 1 ms late. No staggered wait did.** Both groups scheduled vCPUs about 13,000 times per second, but aligned returns spread over several milliseconds. Neither group missed a full period. The timer storm manifested as recurring short queues, with no observed backlog spanning periods.

![128 VMs waiting every 10 ms: aligned returns peak at 6–7 ms, staggered returns average about 12–13 per millisecond](../assets/diagrams/design/timer-wake.svg)

The chart folds 600 cycles into one 10 ms period and averages returns in fixed 1 ms bins. Aligned waits were due at 5 ms, yet the busiest bin was 6–7 ms, averaging 53.22 returns per cycle. The table's 60 VMs instead summarizes the peak in a sliding 1 ms window per cycle, using medians.

All 128 default Linux guests completed all nine windows and exited cleanly. The subsequent forced periodic group completed two windows before host CPU pressure (`some avg10`) reached 10.56%, crossing the 10% stop threshold. The table does not substitute these two windows for a complete set of three. This host-wide measure of CPU contention cannot establish a capacity limit of 128 VMs.

## Same pVisor VMM: Linux firmware versus RNGK {#guest-density}

Default Linux firmware (Linux FW) already suppresses idle ticks. The Rust native guest kernel (RNGK) also removes the busy accounting tick on one vCPU. With one VM continuously reading the monotonic clock, both consumed about 997 ms of host CPU per second, while total guest interrupts were about 251 and 0.5 per second respectively. Removing busy ticks does not make continuous computation yield a physical core.

This separate diagnostic used the same release `vm_api_case` binary, virtio-fs and static probe, switching between Linux 6.12.109 and RNGK with their default policies. Each VM had one vCPU and 96 MiB, without idle handoff. The host, CPU affinity and 1.8-core quota matched the earlier experiment. Results from different VMMs are kept separate. Each cell shows **Linux FW / RNGK**.

### Idle cost {#guest-idle}

Ready PSS sums the runners' proportional set sizes after readiness and divides by VM count. CPU and scheduling rates are totals across VMs, reported as medians of three two-second windows. CPU includes device and other host threads. Scheduling counts cover only vCPU threads. Even an idle window with no vCPU scheduling can consume host CPU.

| VMs | Ready PSS (MiB/VM) | Idle CPU (ms/s) | vCPU schedules/s |
| ---: | ---: | ---: | ---: |
| 1 | 40.23 / 33.62 | 1.49 / 1.34 | 4.0 / 0.0 |
| 2 | 33.87 / 28.71 | 2.40 / 2.03 | 12.0 / 1.0 |
| 4 | 30.63 / 26.14 | 4.08 / 3.03 | 24.5 / 2.0 |
| 8 | 28.97 / 24.85 | 7.97 / 5.08 | 45.5 / 3.0 |
| 16 | 28.13 / 24.18 | 15.46 / 11.58 | 81.5 / 2.0 |
| 32 | 27.73 / 23.85 | 30.83 / 22.13 | 168.5 / 6.0 |

### Waking every 10 ms {#guest-heartbeat}

The same VMs rotated through idle, aligned and evenly staggered windows. Each VM contributed 600 waits per phase. P95 uses all waits at each VM count, kernel and phase. Both phases coincide at one VM. Both kernels must honor application timers. These results cover the whole execution path; differences cannot be attributed solely to tickless scheduling. See the [reproduction protocol and artifact record](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/vm/timer-wake.md#pvisor-kernel-comparison).

| VMs | Aligned CPU (ms/s) | Staggered CPU (ms/s) | Aligned P95 lateness (µs) | Staggered P95 lateness (µs) |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 7.06 / 4.26 | 6.63 / 4.45 | 102 / 42 | 101 / 43 |
| 2 | 12.25 / 7.50 | 12.70 / 7.14 | 99 / 40 | 103 / 43 |
| 4 | 24.20 / 15.34 | 23.16 / 13.88 | 144 / 81 | 87 / 42 |
| 8 | 51.38 / 25.33 | 51.24 / 25.99 | 231 / 85 | 96 / 25 |
| 16 | 93.10 / 53.56 | 88.87 / 53.44 | 290 / 246 | 78 / 25 |
| 32 | 183.22 / 108.36 | 178.14 / 106.09 | 513 / 397 | 81 / 25 |

**Switching kernels reduced running costs in this cohort. Staggering deadlines had a larger effect on lateness.** At 32 VMs, RNGK used about 3.87 MiB less ready PSS per VM, 28% less idle CPU and 41% less CPU with aligned waits. Switching kernels alone reduced aligned P95 lateness from 513 to 397 µs. Staggering flexible timers without changing kernels brought P95 down to 81 µs on Linux FW and 25 µs on RNGK. Of 19,200 waits per condition, 92 and 21 respectively were at least 1 ms late when aligned, versus none on either kernel when staggered.

At 64 VMs, Linux FW finished. With 61 RNGK guests ready, host memory pressure `some avg10` reached 0.69%, above the 0.5% stop threshold. RNGK had not entered a measurement window. There is no paired result at 64, and the 128-VM step was not started. This host safeguard does not establish a kernel capacity limit.

## How to tell whether the host benefits {#validation}

**Hold useful work constant, add waiting agents and check whether foreground tools still run promptly.** This directly tests how well the design separates the cost of isolation from the cost of execution. Counting guest IRQs alone misses both host maintenance loops and the brief polling KVM may perform after guest `HLT` to reduce wake latency.

For a density test, keep the foreground tool workload fixed and increase the number of background sandboxes. Compare complete idle, short waits and periodic heartbeats, with both synchronized and staggered starts. Measure three outcomes together:

- **Idle cost:** additional host CPU time, wakeups and context switches per waiting sandbox.
- **Wake bursts:** whether the peak number of runnable vCPUs in short windows rises together with host scheduling delay and foreground request P99.
- **Useful work:** host CPU time for the same number of tool calls, wake latency, completion throughput and correctness of timeouts, cancellation and CPU accounting.

The [kernel probes](https://github.com/DeepLinkNext/pVisor/tree/main/pvisor-kernel/tests) and [CPU-time engineering record](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/evidence/native-cpu-runtime.md) cover accounting, interrupts and switching within one VM. Foreground interference and a matched-density Docker comparison still need separate measurements. See [Agent task lifecycle cost](research/agent-lifecycle-cost.md) for the wider resource model.
