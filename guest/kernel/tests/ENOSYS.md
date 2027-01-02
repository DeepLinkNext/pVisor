# ARM64 syscall triage

The [VM comparison procedure](../README.md#arm64-enosys-comparisons) uses
the same static probe on Linux FW 6.12.109 and RNGK. Run the 318-number
comparison and the stateful suite with seeds 291 and 2026, 12 rounds each.
Use a fresh output directory per seed and suite. For a third sample run
the single-call comparison with seed 1223, 12 rounds and the following filter.

```sh
--only clock_getres times sched_rr_get_interval get_robust_list rt_sigqueueinfo rt_tgsigqueueinfo pkey_mprotect pkey_alloc pkey_free \
  recvmmsg copy_file_range readahead sync_file_range \
  futex_waitv futex_requeue futex_wait futex_wake
```

| Observation across 24 rounds | Before, syscall numbers | After, syscall numbers |
| --- | ---: | ---: |
| Same observation excluding shared `ENOSYS` | 211 | 228 |
| Only RNGK returned `ENOSYS` | 83 | 66 |
| Both returned `ENOSYS` | 24 | 24 |
| Other mismatches | 0 | 0 |

The full comparison still exits 1 for the 66 differences. The 17 changed
numbers matched on all 612 sampled calls across the three seeds. All 5,420
stateful steps matched. Some probes only exercise invalid arguments or
zero-length operations. In particular the four futex probes sampled only
`EINVAL` in the original sweep. Use the fixed probes for success paths and
observable side effects. These comparisons cover HVF with 1 vCPU and 256 MiB.
The ARM64 RNGK runner rejects 4 vCPUs. SMP and x86 KVM remain unverified.

## Decisions for the original 83 numbers

Order reflects expected use by command-line tools, runtimes and databases,
plus available kernel support. No workload frequency data was collected.
P1 covers the next general-purpose features. P2 depends on a specific workload
or a larger subsystem. P3 requires a policy decision, kernel infrastructure
or a demonstrated legacy dependency. Preserve unsupported results until the
corresponding effects can be guaranteed.

| Batch or priority | Syscalls | Scope or acceptance condition |
| --- | --- | --- |
| Verified 1 | `clock_getres`, `times`, `sched_rr_get_interval` | Clock resolution, elapsed and CPU ticks, and the RR interval. The default RR quantum changed from 15 ms to the measured 100 ms. |
| Verified 1 | `get_robust_list` | Per-thread head lookup, access checks and owner death at exit. |
| Verified 1 | `rt_sigqueueinfo`, `rt_tgsigqueueinfo` | Queued payloads delivered to a process or a thread. |
| Verified 1 | `pkey_mprotect`, `pkey_alloc`, `pkey_free` | ARM64 guest without extra hardware keys. Key 0 starts allocated. A valid allocation returns `ENOSPC`. |
| Verified 2 | `recvmmsg` | Batched datagram receive with partial returns and `MSG_WAITFORONE`. The timeout is checked between messages. |
| Verified 2 | `copy_file_range` | Buffered page-sized copies with offset updates, overlap and filesystem checks. |
| Verified 2 | `readahead` | Best-effort prefetch of up to 32 pages. |
| Verified 2 | `sync_file_range` | VirtioFS flushes synchronously. A WAL write request flushes the whole log. |
| Verified 3 | `futex_wait`, `futex_wake`, `futex_waitv`, `futex_requeue` | 32-bit waits and wakes, masks, absolute timeouts, shared mappings and requeue. A vector accepts up to 128 entries. |
| P1 | `splice`, `tee`, `vmsplice` | Pipe transfer and duplication need short I/O, backpressure, offsets, nonblocking behavior and `SIGPIPE`. |
| P1 | `timer_getoverrun` | Count expirations while notification is pending and latch the result at delivery. |
| P1 | `mlock`, `mlock2`, `munlock`, `mlockall`, `munlockall` | Enforce residency, limits, lazy locking, unmap and fork semantics. |
| ARM verification pending | `membarrier` | Private expedited barriers and registration are implemented. The original ARM comparison predates this change. |
| ARM verification pending | `shmget`, `shmctl`, `shmat`, `shmdt` | Basic [shared memory operations](../README.md#tests-and-hardware-acceptance) are implemented. The original ARM comparison above predates this change. |
| P2 | `msgget`, `msgctl`, `msgrcv`, `msgsnd` | System V message selection, limits and wakeup on removal. |
| P2 | `mq_open`, `mq_unlink`, `mq_timedsend`, `mq_timedreceive`, `mq_notify`, `mq_getsetattr` | POSIX queue names, priorities, deadlines and notification. |
| P2 | `io_setup`, `io_destroy`, `io_submit`, `io_cancel`, `io_getevents`, `io_pgetevents` | Native AIO submission, cancellation, completion and teardown. |
| P2 | `io_uring_setup`, `io_uring_enter`, `io_uring_register` | Shared rings, completion ordering and registered resource lifetime. |
| P2 | `open_tree`, `fspick`, `mount_setattr`, `statmount` | Mount object identity, namespace isolation and attribute updates. |
| P2 | `name_to_handle_at`, `open_by_handle_at` | Backend identity, permissions and stale handles after name reuse. |
| P2 | `fanotify_init`, `fanotify_mark` | Mark lifetime, events and overflow. |
| P2 | `process_vm_readv`, `process_vm_writev` | Debugger access checks and partial transfers across page boundaries. |
| P2 | `cachestat` | Page cache residency, dirty pages and eviction counts. |
| P3 | `clock_settime`, `settimeofday`, `adjtimex`, `clock_adjtime` | Guest clock authority, adjustment and isolation. |
| P3 | `swapon`, `swapoff` | Swap storage and reclaim policy. |
| P3 | `vhangup` | Controlling terminal and session permissions. |
| P3 | `syslog`, `acct` | Guest log isolation and process accounting. |
| P3 | `add_key`, `request_key`, `keyctl` | Keyring permissions, isolation and revocation. |
| P3 | `perf_event_open` | Performance event backend and permissions. |
| P3 | `userfaultfd` | Page fault delivery, resolution and teardown. |
| P3 | `memfd_secret`, `mseal` | Enforce secret memory or immutable mapping constraints. |
| P3 | `remap_file_pages` | Legacy nonlinear file mappings. |
| P3 | `process_madvise`, `process_mrelease` | Remote memory authority and exit-time reclamation. |
| ARM verification pending | `seccomp` | [Filter mode subset and TSYNC](../README.md#tests-and-hardware-acceptance) implemented after the original comparison. |
| P3 | `restart_syscall` | Save interrupted operations and restore the remaining timeout. |
| Fallback | `rseq` | Existing dispatch intentionally returns `ENOSYS`. Keep the libc fallback until preemption, migration and signal delivery can abort critical sections. |
