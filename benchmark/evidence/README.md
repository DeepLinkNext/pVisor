# VM engineering evidence

Use the [registry](../REGISTRY.md) for current gates and the [benchmark guide](../README.md)
for new runs. The links below pin historical reports, including failed checks, sample
counts, intervals and reproduction instructions. They are not current defaults or
new measurements. Do not pool their samples or replace a failed gate with a diagnostic.

## File I/O

[B-VM-GUEST-ENG](../REGISTRY.md#b-vm-guest-eng) separates mutable shares,
guest-local memory and explicit publication of a new directory.

| Original report | What the comparison established |
| --- | --- |
| [Mutable virtio-fs](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-guest-file-io.md) | Warm reads still validated attributes; synchronous writes still waited for completion. The gate failed on shuffled tmpfs reads. |
| [Guest tmpfs](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-guest-tmpfs.md) | Sparse and resident reads are different controls. Both baseline comparisons and the rerun failed the gate. |
| [Linux firmware](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/linux-fw-file-io.md) | Separate guest tmpfs from host requests. Only 25 of 30 product checks passed. |
| [File handoff and publication](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-file-handoff.md) | The gate passed 28 of 30 checks. Packing a new tree did not clearly beat bulk export for eight files; the wider tree was a separate experiment. Neither permits deferring ordinary shared writes. |

## Queue handoff

The [split-ring experiment](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-queue-handoff.md)
compared dense requests with spaced reads. Forced polling cost more on spaced
reads; the adaptive arm did not establish a slowdown bound. Two SMT siblings
did not qualify as two physical cores. The report's unset variable selected
`auto` **in that build**. Use [the VM contract](../../crates/pvisor-vm/README.md)
for current defaults and the [guest protocol](../vm/guest.md) for reproduction.

## Filesystem workloads

[B-FS-ENG](../REGISTRY.md#b-fs-eng) measures work separately from
[B-FS-DIAG](../REGISTRY.md#b-fs-diag) request counts. These are not the
nine-runtime user comparison.

| Original report | Scope and limits |
| --- | --- |
| [Firmware and demand reads](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/rust-kernel-filesystem.md) | Batching helped sequential reads, not a demonstrated write-path gain. Boot phases are not application readiness. |
| [Write path](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/rust-kernel-write-path.md) | The firmware comparison favored different kernels for inspection and incremental builds. Unprivileged small writes remained slower on Rust. The rebased Linux probe failed before its filesystem checks. |
| [Immutable lower](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-guest-immutable-lower.md) | In a mixed workspace, repeat searches improved without a resolved gain for the complete three-search command. |
| [Directory cache](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-guest-wide-directory.md) | First traversal, repeated scans and Git index refresh have different costs. Fewer forget jobs did not explain all repeat timings. |
| [Shared filesystem boundaries](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-fs-boundaries.md) | Fixed input, staged publication and open-handle tests are distinct. No clear end-to-end gain for a fresh-VM repository search. |

## Startup and scheduling

The [boot and allocation study](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-guest-boot-resources.md)
measured [direct command start](../REGISTRY.md#b-vm-startup-eng), memory at a
stdin barrier and large transfers separately. It did not test daemon warm
starts, peak memory or VM density.

| Guest diagnostic | Scope and limits |
| --- | --- |
| [Idle acquisition](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-idle-arm.md) | The host interrupt shortened arm-to-pause acknowledgement, not a measured tool wakeup. Earlier timed-out batches remain incomplete. |
| [Wall-clock deadlines](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-wall-deadline.md) | The default gate passed 17 of 30 checks. The separate opt-in comparison passed all 30 and did not supersede it. |
| [Short waits](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-short-io.md) | Alarm delivery improved but pipe round trips slowed in the experimental profile. The independent default gate failed two tmpfs checks. |
| [Signal return](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/native-guest-signal-return.md) | Avoiding shared locks helped the syscall loop; the three-command Git total did not show a clear gain. |
| [CPU-time accounting](native-cpu-runtime.md#temporary-engineering-waiver) | The single-vCPU `getpid` and pipe failures and the conditions for retiring the waiver remain recorded locally. |

## Offline lookup

With the full Git history, use `git show 57d08f0960630651cd1d05588d8fa2a8c1d29a5a:benchmark/evidence/native-file-handoff.md`
or substitute another report name. This retrieves the report, not the ignored
raw trials or frozen binaries. See also the [historical analysis tools](../history/README.md)
and the [retired SVG inventory with original paths and digests](https://github.com/DeepLinkNext/pVisor/blob/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/evidence/docs-assets-cleanup-20261018.json).
