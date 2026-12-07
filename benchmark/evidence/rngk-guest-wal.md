# RNGK guest-written WAL transport probe

[B-FS-ENG](../REGISTRY.md#b-fs-eng). Does batching fixed-size changes into a
guest-written log reduce synchronous requests, and can a host reader recover
only the sealed prefix? This is an engineering probe, not a product mount.

The [probe](../filesystem/guest_wal_probe.rs) supports a guest producer and a
host observer. Only the guest creates and writes `guest.wal`. The host
observer opens it read-only and replays sealed records into a temporary
in-memory map, without materializing or applying a tree. The backing is one
file on ordinary virtio-fs passthrough: the VMM still executes the guest's
file writes on the host. There is no writable shared-memory or raw block
transport in this probe and no guest-local workspace filesystem.

The same 128 logical overwrites of 4 KiB across 16 objects are sent either one
record per segment or 32 per segment. Each segment uses `write body →
sync_data → write seal → sync_data`. The reader follows the contiguous
sequence and checks the body checksum before exposing any record from that
segment. A short final body or footer is not committed; a complete invalid
seal is an error. This checksum detects accidental corruption, not a forged
segment. The observer does not infer that a visible footer has reached
durable media before the writer's final sync returns.

## KVM result

Nine randomized pairs with fresh roots, Linux x86_64/KVM, CPUs 0–1,
2 vCPUs/256 MiB per VM and a parent scope of 2 CPUs/2 GiB/no swap. Writeback
and timing-run profiling were off. Each VM replayed to the independently
expected final bytes for all 16 objects. All nine pairs favored batching.

| Records per segment | Guest WAL time, median | VM launch to exit, median | Whole-device `WRITE` | Whole-device `FSYNC` |
| --- | ---: | ---: | ---: | ---: |
| 1 | 127.375 ms | 214.476 ms | 257 | 256 |
| 32 | 5.459 ms | 114.415 ms | 9 | 8 |

Counts are from separate profile VMs and include one non-WAL write. The
guest clock includes record construction and the final sync; VM time
excludes the host oracle. The granularity differs: the batch arm makes
32 records durable together, not one at a time. This is not a comparison
with the current writable stage or Git. It does not establish `rename`,
retry/resume, power-loss durability, or performance with one application
`fsync` per logical operation.

In a separate live check, the producer flushed the fourth body and paused
without sealing it. The host read exactly 96 committed records while that VM
was alive and again after normal exit. A deliberately corrupted copy of a
sealed body was rejected. No injected crash or power loss was performed.

## Reproduce a single completed VM run

Use a prepared Rust-native [`vm_api_case`](../vm/guest.md) as `VM`, Linux/KVM,
and fresh private output `D`. Retain the payload, both stdio streams and the
WAL. Keep the observer read-only.

```sh
set -eu
P=benchmark/filesystem/guest_wal_probe.rs
mkdir "$D"
mkdir "$D/root"
mise exec -- rustc --edition=2024 -D warnings -O --target x86_64-unknown-linux-musl \
  "$P" -o "$D/root/probe"
mise exec -- rustc --edition=2024 -D warnings -O "$P" -o "$D/observer"
PVISOR_GUEST_KERNEL=rust-native PVISOR_VM_FS_WRITEBACK=0 PVISOR_VM_FS_HOST_WRITEBACK=0 \
  timeout -k 3 30 "$VM" --rootfs "$D/root" --cpus 2 --memory 256 \
  --task-stdio -- /probe write /guest.wal 32 \
  </dev/null >"$D/stdout" 2>"$D/stderr"
grep '^WAL_DONE 32 ' "$D/stdout"
"$D/observer" verify "$D/root/guest.wal" 128
```

For the live test, use `unsealed` instead of `write`, connect stdin to a
pipe, and wait for `WAL_UNSEALED 96` in task stdout. Run the observer with
expected count `96` before sending `!` to let the guest exit; then repeat
the observer after exit. The full local campaign, including randomized
configuration, checksums and logs, is retained in
`benchmark/.data/rngk-guest-wal.eH0RSB/`.

## Git index snapshot handoff

This follow-up uses the frozen S01 repository with 1,024 tracked files and
the same mixed-lower RNGK SDK mount. In every arm the guest creates 12 new
files and runs actual `git add` once per file with `core.fsync=index` and
`core.fsyncMethod=fsync`. The base arm uses ordinary stage. The other arms
also read the just-published index and append it to a guest-written WAL,
sealing either after each index or once after all 12. This deliberately
does **not** bypass Git's real `.git/index.lock` writes, syncs, or rename;
it measures the cost of adding this handoff, not of replacing stage.

The host opens the WAL read-only, checks framing, sequence and checksums,
and passes each individual index to `git ls-files --stage` via a disposable
anonymous file descriptor. The oracle compares every path, mode, stage
and blob ID, and compares the last WAL index bytes to the actual staged
index. The immutable source stays unchanged. The timed guest work excludes
initial clean-status validation and the host oracle.

Nine randomized blocks (27 fresh VMs) passed all checks on Linux
x86_64/KVM, affinity 0–1, 2 vCPUs/512 MiB per VM and a 2 CPU/2 GiB/no-swap
parent scope. Guest and host writeback and timing-run profiling were off.

| Arm | Sum of `git add`, median ms | WAL handoff, median ms | Guest work, median ms | Launch to exit, median ms |
| --- | ---: | ---: | ---: | ---: |
| Normal stage | 1,132.90 | — | 1,165.76 | 1,873.61 |
| Seal per index | 910.83 | 24.60 | 936.96 | 1,322.18 |
| Seal all 12 indices together | 1,315.41 | 7.54 | 1,327.57 | 2,224.61 |

Git time varied substantially within and across blocks. The batch handoff
was faster than per-index sealing in 8/9 blocks (paired median
−15.20 ms). Against normal stage, batching was faster end to end in only
4/9 blocks (paired median +51.10 ms). The table does not establish a
session speedup or regression for either WAL arm.

Separate whole-device profile runs counted 12 `RENAME` requests in every
arm and 12, 36 and 14 `FSYNC` requests respectively. The batch removes 22
of the added syncs but none of Git's original 12. It also writes about
1 MB of full-index snapshots on top of the existing stage traffic. A useful
replacement experiment must capture the original index transaction before
that write and preserve its commit boundary, not copy an already-published
index into another file.

Frozen payload, driver arguments, independent oracle, logs and per-block
data: `benchmark/.data/rngk-git-wal.ekKI84/` (`pairs/`, separate from `smoke/`).

## Direct RAM transport

This implements the first, volatile transport experiment in the
[WAL design](../filesystem/GUEST_WAL_DESIGN.md), not the Git index
replacement. The [SDK driver](../filesystem/guest_wal_ram_driver.rs)
gives KVM file-backed RAM outside the guest root share. The
[guest producer](../filesystem/guest_wal_ram_probe.rs) writes directly
into pre-faulted pages and release-publishes the end of each sealed
prefix. The host opens the RAM backing read-only, locates nonce-marked
pages while the guest waits, and checks the bounded prefix at a second
barrier. This is a diagnostic rendezvous over ordinary guest RAM,
not a dedicated WAL device or a production lifetime protocol.

Both arms encode 128 × 4 KiB records into four identical segments
(524,416 bytes with framing). The control appends to one virtio-fs
file without `fsync`; the RAM arm writes and publishes in memory. Neither
arm promises durability. Both use the same file-backed guest RAM, VM
resources and task-stdio barriers. Perf timing is the guest's body
construction, copies/writes, checksums, and seals, excluding initial
page setup, rendezvous, and the host oracle.

Nine randomized KVM pairs ran with 2 vCPUs/256 MiB, host affinity 0–1,
a two-CPU/2 GiB/no-swap parent scope, and profiling and writeback off.
All 18 runs produced the same fully verified bytes.

| Transport | Guest write and seal, median | Launch to result, median | Whole-device `WRITE` | `CREATE` | `FSYNC` |
| --- | ---: | ---: | ---: | ---: | ---: |
| Virtio-fs file | 1.577 ms | 78.765 ms | 9 | 1 | 0 |
| Direct RAM | 1.244 ms | 143.790 ms | 1 | 0 | 0 |

The RAM write loop was faster in 8/9 pairs (paired median saving
0.332 ms). Separate profile runs show eight WAL `WRITE` requests
disappeared; one non-WAL write remains in both. The diagnostic RAM
scan alone cost 60.924 ms at the median, so **this prototype did not
improve launch-to-result time**. A production transport must register
a bounded window directly instead of scanning VM RAM.

A separate KVM run used the [Rust read-only observer](../filesystem/guest_wal_ram_observer.rs)
to accept an empty prefix, then accept three sealed segments while a
fourth body was present, and reject an incorrect nonce or a claim that
the fourth was published. Truncated and corrupted file copies were
rejected; the producer's out-of-capacity test also passed. This does not
exercise continuous concurrent host polling, power loss, `fsync` durability,
or the real Git rename transaction.

Local frozen harness and artifacts: `benchmark/.data/rngk-wal-ram.qf2CFk/`.
`observe.py` drives the barriers and saves profiles, artifact hashes
and per-VM records. `pairs/` is the measured cohort, separate from
`smoke/` and the initial boot-configuration failures. The raw RAM
backing can contain guest memory unrelated to the log; use only a
private synthetic VM and do not publish its RAM files.

## Dedicated WAL window

The Linux x86_64/KVM diagnostic maps a sealed `memfd` as a dedicated
shared region at guest address 4 GiB. RNGK exposes it to the root
producer as `/dev/pvisor-wal`. The guest kernel copies positional payload
writes into that memory without a virtio request. The producer publishes
the end of the sealed prefix in the control page; the host observer
reads from known offsets through a read-only descriptor. It does not
scan guest RAM, and does not write or replay the WAL onto another file.

The window is volatile and scoped to one VM. It replaces only the
diagnostic's transport, not any Git or workspace operation. The
control remains a single ordinary virtio-fs file with no `fsync`.
Both arms use private guest RAM, the same fixed record format and
sealing boundaries, and the same startup/result barriers.

Nine new randomized KVM pairs, CPUs 0–1, 2 vCPUs/256 MiB per VM and
a parent scope of 2 CPUs/2 GiB/no swap. Each VM produced the same
524,416 verified bytes. Timing runs had profiling and writeback disabled.

| Transport | Guest write and seal, median | Launch to result, median | Whole-device `WRITE` | `CREATE` | `FSYNC` |
| --- | ---: | ---: | ---: | ---: | ---: |
| Virtio-fs file | 1.327 ms | 60.165 ms | 9 | 1 | 0 |
| Dedicated WAL window | 1.774 ms | 61.388 ms | 1 | 0 | 0 |

The WAL window removed the scan and all eight WAL `WRITE` requests but
did not beat the non-durable file control. The paired median changes
were +0.424 ms in the writer and +1.205 ms from launch to result; the
window was faster end to end in three of nine pairs. Do not infer a
causal saving from the older RAM-scan batch's wall-clock median:
that batch and the current one use different memory setup. The current
window still copies payload in the guest kernel's device write path;
the profile does not isolate which part of that path accounts for the
writer difference.

The live tail probe verified three sealed segments while the fourth
body was present. It rejected out-of-range payload and cursor writes,
cursor rollback, and an overwrite into sealed bytes. The VMM also
rejected an unsealed or wrongly sized backing and non-RNGK selection.
No durable recovery or Git index transaction was exercised.
Frozen harness and records: `benchmark/.data/rngk-wal-window.ua2a00/`.

## Generic namespace transactions over the WAL window

The [namespace probe](../filesystem/wal_namespace_probe.rs) runs the
generic transaction model inside RNGK userspace. It uses two synthetic
enrolled directories, with 128 exclusive creates, 128 cross-directory
renames (one replaces a baseline object), and 64 unlinks. Each transaction
is a bounded frame carrying a baseline ID, session generation, sequence,
operation, outcome and seal. Admission counts full serialized bytes before
the model changes. The guest alone writes and publishes through
`/dev/pvisor-wal`; the host opens the mapped window read-only and replays
the published prefix into its own in-memory view. There are no application
names or reserved filenames in the protocol, and the probe makes no
ordinary VFS namespace mutations.

Nine new randomized KVM pairs used the existing WAL-window bundle,
2 vCPUs/256 MiB per VM, affinity 0–1 and a two-CPU/2 GiB/no-swap parent
scope. The 18 measured VMs replayed 320 transactions each, with identical
27,016-byte streams within every pair. Timings include model execution,
encoding, and publication, but exclude boot, host decode, and barriers.
Both arms are volatile. Separate protocol profiles had no `CREATE`,
`RENAME`, `UNLINK` or `FSYNC`; each had one unrelated `WRITE`.

| Cursor publication | Guest transaction and publication time, median |
| --- | ---: |
| Every transaction | 0.432 ms |
| Every 32 transactions | 0.358 ms |

Batching was faster in all nine pairs. This is transaction-batch overhead,
not a comparison against virtio-fs or a Git benchmark. The separate live
test exposed 128 creates and withheld a complete replacement frame beyond
the published cursor. The host still reconstructed the old destination,
and rejected the same prefix with the wrong session generation or number
of transactions. Byte-capacity rejection, corrupt frames and every
truncated suffix of a second frame were also tested in the offline model.

Frozen sources, driver hash, oracle and raw records:
`benchmark/.data/rngk-wal-namespace.YKzxDw/` (`pairs/` and separate `smoke/`).

## VFS rename and unlink integration

An explicitly enrolled `pvisor-wal-stage` virtio-fs share has a frozen,
host-enforced read-only backing. RNGK imports its flat namespace at mount
time and reuses the FUSE inodes for baseline data. Within this mount it
serves lookup and enumeration locally. A successful VFS replacement or
unlink emits one sealed namespace frame, under the directory's transaction
lock, and no FUSE mutation. The host observes the window read-only; it
does not apply the records to the source tree. File creation, content
mutation, cross-directory moves and durable directory sync are out of scope.
The guest supervisor skips its exit-time persistence barrier for this
source only when the VMM selected volatile WAL mode. The application still
gets `EOPNOTSUPP` from directory `fsync` and mount `syncfs`; ordinary shares
keep their exit-time barrier.

The [VFS probe](../filesystem/wal_vfs_probe.rs) uses real `rename(2)`,
`unlink(2)`, `readdir` and open-file reads, with no application-specific
dispatch. Both arms start from 128 files and perform 64 replacing renames
and 32 unlinks. They verify the final names and bytes, and that old open
descriptions continue reading the objects they opened even after the
associated names have disappeared. The control mutates a disposable
writable passthrough directory. In the WAL arm a separate host observer
reconstructs the namespace from 96 frames and verifies that the baseline
directory still has all 128 original files and bytes.

The final cohort includes the volatile shutdown fix. All 18 timed VMs
exited successfully in nine randomized KVM pairs; each guest had 2 vCPUs
and 256 MiB on host CPUs 0–1 inside the two-CPU/2 GiB/no-swap scope.

| Arm | Launch to ready, median | 96 guest mutations, median | Launch to verified guest result, median | FUSE `RENAME` / `UNLINK` |
| --- | ---: | ---: | ---: | ---: |
| Ordinary virtio-fs | 47.448 ms | 22.535 ms | 75.559 ms | 64 / 32 |
| VFS WAL stage | 58.158 ms | 8.268 ms | 72.798 ms | 0 / 0 |

The mutation clock improved in all nine pairs (median paired change
−14.244 ms). Launch to result improved in only four pairs (median paired
change +0.461 ms); independent medians do not establish an end-to-end
speedup. The up-front import accounts for much of the saved operation
time. FUSE counts are from independent profiling VMs, not instrumented
timing runs. The result clock excludes the independent host WAL oracle.

Both variants verified zero link counts and unchanged bytes for detached
open files. In addition, the WAL arm verified that directory `fsync`
and `syncfs` return `EOPNOTSUPP` while the VM still reports a successful
task exit. Raw runs, build logs and harness:
`benchmark/.data/rngk-wal-vfs.IU4zXI/` (`pairs/` is the final cohort).

## Git on the VFS WAL worktree

This [Git probe](../filesystem/wal_git_probe.rs) uses an actual flat Git
worktree with 1,024 tracked files of 4 KiB each. Both arms use the same Git
binary, dynamic libraries and private copies of the same `.git` metadata
on an ordinary share; Git selects them with `--git-dir` and `--work-tree`.
Only the flat worktree mount differs: ordinary writable passthrough versus
the VFS WAL namespace over a frozen read-only backing. Neither is a
measurement of the normal CLI, a nested worktree, or Git with its primary
index and object store on a WAL-backed filesystem.

Each timing VM runs three rounds of `git status --porcelain --untracked-files=all`
and `git grep -l WAL_NEEDLE`. The status must be empty and grep must
return the exact 1,024 matching paths. Status uses `--no-optional-locks`,
so the read-only workload produces no WAL frame. Timing records separate
launch-to-ready, the two Git commands and launch-to-result. A separate
capability run exercises rename and unlink and checks that Git sees the
new worktree state. It then tests index updates both on the ordinary
metadata share and on the WAL share.

The capability run passed in both arms. After one rename and one unlink,
Git reported two missing tracked paths and the new untracked name.
`git add -A` succeeded with the primary index on the ordinary share
and staged the two deletions and one addition. With `GIT_INDEX_FILE`
set to a new file inside the WAL worktree, the same Git binary could
create the alternate index in the control, but the WAL arm rejected
creation of `probe-index.lock` as unsupported; neither name was left
behind. The read-only host oracle replayed exactly two WAL records and
the 1,024 baseline files remained byte-for-byte unchanged.

Nine randomized KVM pairs used 2 vCPUs/256 MiB per VM, host CPUs 0–1,
a two-CPU/2 GiB/no-swap scope, and disabled writeback. All 18 timing
VMs exited normally and passed the Git and host verification. There
was no profiling in the timing samples.

| Arm | Launch to ready, median | Three `status`, median | Three `grep`, median | Combined Git time, median | Launch to result, median |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ordinary virtio-fs | 42.25 ms | 721.49 ms | 641.84 ms | 1,343.75 ms | 1,388.16 ms |
| VFS WAL worktree | 98.90 ms | 488.96 ms | 618.60 ms | 1,108.46 ms | 1,216.45 ms |

WAL worktree combined Git time was lower in 9/9 pairs (median paired
change −254.93 ms). Launch to result was faster in 8/9 (paired median
−199.80 ms), despite additional import cost (paired median +57.43 ms
before ready). `status` improved in 8/9; `grep` improved in 6/9.
Each column is an independently aggregated clock, not a sum of medians.

Separate timing-free profiles across both mounts showed `LOOKUP`
13,623 → 2,352; `GETATTR` 19,393 → 32,703; `OPEN` 6,250 → 6,250;
and `READ` 14,589 → 14,565. The data support a namespace-lookup gain,
not reduced file-data traffic. More attribute requests remain an
optimization target; the combined counters do not identify their
per-path source. No `CREATE`, `RENAME`, or `UNLINK` occurred in either
read-only profile.

Raw timing, profiles and frozen harness:
`benchmark/.data/rngk-wal-real-git.7DnHXw/` (`pairs/`, excluding the
preflight). The separate capability run that also stages to the
ordinary primary index is in
`benchmark/.data/rngk-wal-git-capability.hOa697/`.

## Nested local metadata and asynchronous stage receiver

The WAL mount now imports a complete bounded tree of directory entries
and inode attributes. Baseline `LOOKUP` replies supply inode attributes
at import; the enrolled mount does not revalidate them against the host.
The fixture has 32 directories and 512 regular files. Both arms perform
four rounds of real `chdir`, directory enumeration and per-file metadata
checks, including mode and size. Timing is for this metadata workload,
not reads of file contents or a write-heavy application.

Nine randomized fresh-VM KVM pairs used 2 vCPUs/256 MiB, host CPUs 0–1,
two CPUs/2 GiB/no swap in the parent scope, and disabled writeback.
All 18 VMs passed the metadata checks and exited normally.

| Arm | Launch to ready, median | Four metadata rounds, median | Launch to result, median |
| --- | ---: | ---: | ---: |
| Ordinary virtio-fs | 44.412 ms | 120.651 ms | 165.225 ms |
| WAL tree | 85.342 ms | 5.581 ms | 91.446 ms |

The WAL tree was faster for the metadata rounds and launch to result in
9/9 pairs. Paired median change: −115.306 ms for the rounds, +42.586 ms
for launch to ready, and −73.572 ms for launch to result. Independent
profiles on the worktree share separate initial import from traversals:

| Arm | Mount, `LOOKUP` / `GETATTR` / `READDIR` | Additional requests with four traversal rounds |
| --- | ---: | ---: |
| Ordinary virtio-fs | 0 / 2 / 0 | 2,176 / 4,352 / 128 |
| WAL tree | 544 / 1 / 66 | **0 / 0 / 0** |

A separate real-VM check moved a file between two existing directories,
replaced an existing target, and then unlinked it. Old fds retained bytes
and had zero link counts. A [host receiver](../filesystem/wal_stage_receiver.rs)
started before the changes, opened the WAL read-only, and applied the two
records to its own scratch stage; the frozen baseline remained byte-for-byte
unchanged. The WAL arm made no host `RENAME` or `UNLINK` request. The
receiver bootstraps its scratch stage by copying the fixture and polls the
published cursor. It is not a VMM-managed service, does not support
file-data records or reusable chunks, and does not promise persistence.

The original real-Git capability probe was also rerun against this kernel.
`status`, `grep`, and `add -A` with the primary index on the ordinary share
still worked; alternate index creation on the WAL share was still rejected.
This was one smoke pair, not a new Git timing cohort.

Frozen run configuration, binaries and raw results:
`benchmark/.data/rngk-wal-tree.EYvbIv/` (`pairs/`, `smoke/`, `git-regression/`).

## Writable WAL objects

The [content probe](../filesystem/wal_content_probe.rs) uses normal VFS
calls on newly created regular files. Created objects use guest-owned
data buffers under the existing WAL mount; there is no guest scratch
mount and there are no FUSE data writes before publication. `GWN2`
frames support create mode, bounded positional data writes and resize.
The guest uses at most 16 KiB per data record and 256 KiB per new file,
with a 1 MiB aggregate buffer admission limit and a separate 1 MiB WAL
window. The host receiver opens the WAL read-only and uses a host file
descriptor per new object, so data records remain meaningful after
rename and unlink. The receiver materializes a scratch stage, not the
baseline.

Both arms create 24 files, each initially 24 KiB, overwrite a range,
truncate, append, and rename across directories. Every other file is
unlinked and then read and written through its retained descriptor.
The guest verifies exact final contents, modes, detached file identity,
and exclusive-create rejection. The host verifies the 12 surviving
files independently. Neither arm requests durability in the measured
phase; the WAL capability check separately verifies that file `fsync`
is unsupported and an oversized resize cannot alter the file.

Nine randomized pairs on Linux x86_64/KVM used 2 vCPUs/256 MiB per VM
and a host scope of 2 CPUs/2 GiB/no swap on CPUs 0–1. All 18 timing VMs
passed. In the timing cohort the receiver started after the guest result
so its entire copy, replay, and host verification cost is included in
the final clock. A separate preflight started the receiver before the
workload and verified asynchronous stage materialization.

| Arm | Guest mutation phase, median | Launch to guest result, median | Launch through host validation, median |
| --- | ---: | ---: | ---: |
| Ordinary virtio-fs | 19.044 ms | 79.652 ms | 79.986 ms |
| WAL objects | 6.221 ms | 59.544 ms | 64.494 ms |

All nine pairs favored WAL in each clock. The paired median difference
through host validation was −16.776 ms. Every WAL trial published 192
records (603,696 bytes). Separate worktree profiles showed
`CREATE` 24 → 0, `WRITE` 84 → 0, `SETATTR` 24 → 0, `RENAME` 24 → 0, and
`UNLINK` 12 → 0. These are volatile new-file results, not measurements
for copy-up, Git, sustained production writeback or durability.

Raw profiles, binaries, and frozen runner:
`benchmark/.data/rngk-wal-content.4772Bh/` (`pairs/` and separate `smoke/`).

## Existing-file copy-up

Eligible frozen regular files now use object-scoped copy-up. The first
write imports the complete bounded object through a read-only backing
handle; the WAL carries only changed ranges and explicit resize records.
Truncate-to-zero does not import old bytes. Reads through an already open
descriptor switch to the same copied object; rename-over and unlink
do not redirect previously opened descriptions to a different object.
The host receiver opens the corresponding object in its scratch stage
and pins it before detaching an enrolled name.

The [copy-up probe](../filesystem/wal_copyup_probe.rs) makes three
2 KiB patches per 24 KiB source file, replaces another file by rename,
writes through displaced descriptors, and verifies unlink and truncate.
Nine randomized KVM pairs (2 vCPUs/256 MiB, CPUs 0–1, 2 CPU/2 GiB/no
swap parent scope) all passed the guest and host final-state checks.
The oracle verified old and new objects independently and the original
baseline remained unchanged. Both arms were volatile.

| Arm | Guest mutation phase, median | Launch to guest result, median | Launch through host validation, median |
| --- | ---: | ---: | ---: |
| Ordinary virtio-fs | 23.341 ms | 69.013 ms | 69.632 ms |
| WAL copy-up | 8.975 ms | 71.882 ms | 80.682 ms |

The guest phase was faster in all nine pairs (paired median −14.782 ms).
Through host validation it was faster in one pair (paired median
**+15.486 ms**). The latter includes beginning the scratch stage replay
only after the guest result; the separate live preflight exercised
asynchronous replay. The fixed eager metadata import, first-write
data imports and host scratch copy are distinct costs. The worktree
profile showed `WRITE` 73 → 0, `SETATTR` 1 → 0, `RENAME` 16 → 0,
`UNLINK` 8 → 0, and `READ` 33 → 64. The WAL contained 98 records,
105,482 bytes. This is not evidence of an end-to-end speedup.

A separate real Git check used a new alternate index inside the WAL
mount and `core.fsync=none`. The first `git add` succeeded, and host Git
read the replayed index. The second `git add` failed with `ENODEV` when
Git tried to map that existing index. Both operations succeeded in the
ordinary virtio-fs arm. No Git timing conclusion is drawn.

Frozen results, fixture and runner:
`benchmark/.data/rngk-wal-copyup.d0kizv/` (`pairs/`, `smoke/`, `git-capability/`).

## Range copy-up and repeated Git index writes

The updated WAL path skips baseline reads for fully overwritten pages
and fetches only boundary pages for partial writes. Later reads fill
missing adjacent clean pages in bounded batches; old data cannot
reappear after truncate and re-extension. KVM verified a retained
baseline mapping, an updated private snapshot, zero-filled extension,
and copy-on-write isolation for a new-file mapping. Both old and new
objects reject `MAP_SHARED`. The host independently replayed the five
mutations from the mapping probe and could not see the private memory write.

Nine randomized KVM pairs compared range copy-up to the previous
whole-object implementation with the same mutation and verification
payload, private volatile stages, 2 vCPUs/256 MiB and host CPUs 0–1 under
the common two-CPU/2 GiB/no-swap budget. Both produced the same 98 WAL
records and correct final bytes. Mutation medians were 8.777 → 6.271 ms
(paired median −2.115 ms, 7/9 faster). Launch through host validation
medians were 72.160 → 77.920 ms; this does not establish an end-to-end
speedup. The mutation-only profiles counted 64 FUSE `READ` requests in
each arm; the request counter does not measure read size.

The [Git index probe](../filesystem/wal_git_index_probe.rs) starts
with no alternate index on a 1,024-file worktree, then runs 12 real
`git add` calls with `core.fsync=none`. The Git executable, object
database and supporting share stay the same in both arms. Both guest and
host Git must read the final 12-path index, and no guest lock file may
remain. All 18 VMs passed in nine separate randomized pairs. The WAL arm
emitted 48 records (12 creates, 24 writes, 12 replacements), with no
changes to the frozen backing.

| 12 `git add` operations | Ordinary virtio-fs | WAL |
| --- | ---: | ---: |
| Guest Git commands, median | 508.512 ms | 499.632 ms |
| Launch through host index validation, median | 610.705 ms | 656.068 ms |
| Worktree FUSE `CREATE` / `WRITE` / `RENAME` | 12 / 24 / 12 | 0 / 0 / 0 |

The guest command clock improved in 9/9 pairs (median paired change
−19.962 ms), but launch through validation improved in only 3/9
(median paired change +44.306 ms). Eager metadata import delayed ready
by a paired median of 44.015 ms; replay started after the guest result
and includes the scratch stage copy. This tests repeated Git index
replacement, not a whole WAL-hosted `.git`, normal CLI performance,
durable `git add`, or a production stage receiver.

Raw results, frozen driver digests, and harnesses:
`benchmark/.data/rngk-wal-ranges.OQqZOb/` (`pairs/`, `git-pairs/`,
and separate `smoke/`, `git-smoke/`, `map-contract/`).

## Batched WAL metadata import

An enrolled WAL mount now negotiates standard FUSE `READDIRPLUS`. It
receives names, inode attributes and backing lookup references in 64 KiB
pages, holds one directory handle per scan, and preserves the previous
sorted snapshot order and object IDs. The non-WAL mount does not request
the capability. Without negotiation the stage uses its existing
enumeration-plus-lookup path. Mounted snapshots still validate the full
tree before accepting work; no partially imported namespace is exposed.
KVM preflight verified the nested cross-directory rename and the host
receiver, and separately rejected hard links and non-UTF-8 names before
the workload started or any WAL record was published.

Nine randomized three-arm KVM blocks reused the 1,024-file fixture and
real `git add` probe from the previous section. The two WAL arms used
different kernel bundles but the same benchmark program and receiver;
all 27 fresh VMs verified all 12 index entries in both guest and host.
VM size and host affinity/scope were unchanged. Writeback and profiling
were off for timing runs.

| Arm | Launch to ready, median | 12 `git add` commands, median | Launch through host index validation, median |
| --- | ---: | ---: | ---: |
| Ordinary virtio-fs | 50.440 ms | 529.794 ms | 633.098 ms |
| WAL, individual import | 91.148 ms | 500.639 ms | 662.579 ms |
| WAL, batched import | 79.045 ms | 506.815 ms | 652.354 ms |

Against individual WAL import, batched import was ready sooner in 7/9
blocks (paired median −5.343 ms); launch through validation improved in
5/9 (paired median −1.267 ms). Independent medians alone overstate how
much of the change survives end to end. Against ordinary virtio-fs, the
batched WAL arm was ready later in all nine blocks, and only two blocks
were faster through validation (paired median +19.256 ms).

Independent worktree profiles for individual → batched WAL import:
`LOOKUP` 1,024 → 0, `OPENDIR` 12 → 1, `READDIR` 12 → 0, and
`READDIRPLUS` 0 → 4. `CREATE`, `WRITE`, and `RENAME` remained zero
in both WAL arms. A nested-tree preflight similarly replaced
544 lookups and 66 ordinary directory reads with 66 directory-plus
replies. These are protocol counts, not host syscall counts:
the current passthrough `READDIRPLUS` implementation still resolves
each returned child on the host. A prebuilt frozen metadata manifest
could remove that per-entry work; this change does not implement one.

Raw timing, profiles and harnesses: `benchmark/.data/rngk-wal-bulk.FSaUnu/`
(`git-pairs/`, separate `git-smoke/`, `smoke/` and `invalid-trees/`).

## Sparse host staging and mixed Git sessions

The full receiver creates a complete private copy of the baseline.
`--new-files-only` instead validates the baseline namespace and stages
only objects created by the guest. It never copies baseline file bytes
and rejects any transaction that writes, moves, removes, or replaces a
baseline object. The receiver still opens the WAL read-only. This mode
does not provide a stand-alone copy of the worktree; it is a private
delta over the identical frozen baseline.

The short, write-only 12-`git add` workload did not establish a speedup.
Overlapping full-stage materialization with boot improved on serialized
WAL materialization in 7/9 KVM blocks but was faster than ordinary
virtio-fs in only 3/9 (paired median +14.846 ms). Starting a sparse
receiver at guest ready also improved on serialized WAL in 7/9 but
was faster than ordinary virtio-fs in only 1/9 (+14.643 ms). A separate
bounded parallel `READDIRPLUS` candidate also failed to improve on the
serial importer and was withdrawn. These are distinct cohorts; none is
merged into the user-facing filesystem table.

Local raw records: `benchmark/.data/rngk-wal-overlap.R54tpM/`,
`benchmark/.data/rngk-wal-sparse.xvpU8D/`, and
`benchmark/.data/rngk-wal-parallel.UFbHw1/`.

The mixed workload adds one clean `git status --porcelain
--untracked-files=all` on the primary index before the same 12 real
`git add` calls against the initially absent alternate index. All arms
run the same commands with optional locks and `core.fsync` disabled and
verify the same final index using host Git. The control uses ordinary
virtio-fs; the existing WAL arm materializes a complete scratch stage
after the guest result; the sparse arm starts its receiver at guest
ready and materializes only the new index. Both WAL arms validate the
same 48 records and unchanged baseline. Negative receiver checks
separately confirmed that baseline write, unlink, and rename-over fail
without changing the source or reporting successful materialization.

Two independently randomized blocks of nine paired observations ran
under the same x86_64/KVM 2-vCPU/256-MiB VM and two-CPU/2-GiB/no-swap
host scope, with independent profile runs. All 54 timed VMs verified
the index and exited normally. The clock starts before launching the
VM, includes the receiver, and ends after independent host verification.

| Launch through host index validation | Ordinary virtio-fs | Full WAL stage | Sparse WAL stage |
| --- | ---: | ---: | ---: |
| First nine blocks, median | 892.236 ms | 796.435 ms | **776.265 ms** |
| Confirmation nine blocks, median | 908.603 ms | 790.830 ms | **789.161 ms** |

Sparse WAL beat ordinary virtio-fs in **18/18** blocks, with paired
median changes of −115.167 ms and −120.914 ms respectively. Against
full-stage WAL, it won in 11/18 blocks (paired medians −13.293 ms and
−3.426 ms); the larger benefit comes from keeping the status metadata
work in the guest, not from a large reduction in index write cost.
Separate profiles showed worktree `LOOKUP` 3,207 → 0, `GETATTR`
4,363 → 1, and `CREATE` / `WRITE` / `RENAME` all dropping to zero.
The paired results do not show a win for the shorter write-only
workload, and they do not measure durable writes, a fully WAL-hosted
`.git`, or the ordinary CLI.

Frozen artifacts and records: `benchmark/.data/rngk-wal-mixed.MTrOSw/`
(`git-pairs/`, `git-confirm/`, separate `git-smoke/`, and `sparse-negative/`).

## Apple Silicon guest checkpoints

On an Apple M4 MacBook Air, checkpoint WAL reduced time from VM launch to a
host-validated Git index for a 1,024-file status scan followed by 12 index
updates. Twelve updates alone showed no detectable end-to-end improvement.
The two WAL publication modes showed no detectable end-to-end difference
on either workload.

### Experiment

The macOS 27.0.1 host had 24 GiB RAM. Each fresh HVF VM ran the same release
aarch64 Rust kernel with one vCPU and 256 MiB RAM. Alpine aarch64 Git 2.49.1
ran with optional locks disabled and `core.fsync=none` in all arms. Workload
one added 12 paths to an initially absent alternate index. Workload two ran
a clean `git status --porcelain=v1 --untracked-files=all` before those same
updates. All arms used fresh copies of the same 1,024-file workspace and Git
metadata. Host page caches stayed warm and the host used normal macOS scheduling.

The control used a writable virtio-fs share. Both WAL arms imported a frozen
baseline and materialized a sparse private stage after guest exit. Immediate
mode published each frame. Checkpoint mode published at the checked PID 1
exit barrier. The end-to-end clock includes VM launch, workload, exit, host
materialization and verification of all 12 index entries, including modes
and object IDs. Input preparation and the subsequent full baseline audit
were outside the clock. Applying the stage to a working tree was outside
both workloads.

Criterion 0.7.0 collected 18 measured blocks per workload. Each block ran all
three arms serially in randomized order, cycling through shuffled sets of
the six permutations. All 108 measured VMs passed. Warmup, calibration and
request profiling used separate VMs. All measured samples were retained.
Paired changes below are calculated within blocks with 20,000 bootstrap
resamples for 95% intervals.

### Timings

| Workload and clock, median ms | Ordinary virtio-fs | Immediate WAL | Checkpoint WAL |
| --- | ---: | ---: | ---: |
| 12 adds, guest Git | 434 | 373 | 379 |
| 12 adds, launch through host verification | 509 | 524 | 518 |
| Status and 12 adds, guest Git | 1,041 | 723 | 767 |
| Status and 12 adds, launch through host verification | 1,113 | 859 | 910 |

For status and adds, checkpoint WAL saved a paired median **190 ms**
(95% interval **155–230 ms**), or **18.1%** as the median of per-block
reductions. It finished sooner in 17/18 blocks. Immediate WAL saved
226 ms (199–279 ms), or 21.0%, also in 17/18 blocks. The checkpoint-minus-
immediate difference was +20 ms (−19 to +71 ms). For adds alone, the
checkpoint-minus-control difference was +39 ms (−46 to +80 ms).
An independent preliminary block series produced a 172 ms paired saving
for checkpoint WAL on the mixed workload. Its samples are kept separately.

### Request counts and stage contents

A separate mixed-workload profile counted worktree `LOOKUP` requests
dropping from 3,207 to 1,024 and `GETATTR` from 4,350 to one in either
WAL arm. The 12 `CREATE`, 24 `WRITE` and 12 `RENAME` requests dropped to
zero. This macOS run used the fallback importer, with 12 `READDIR` and no
`READDIRPLUS`. Against the control, checkpoint WAL took a paired median
54 ms longer to reach guest ready and 13 ms longer from exit through host
verification on the mixed workload.

Both WAL modes produced 48 records occupying 10,672 bytes and left the
baseline unchanged. The checkpoint cursor was zero after guest Git completed
and contained the full prefix after exit. A separate live `syncfs` probe
also verified all 96 rename/unlink records in a host stage while the VM
was still running.

Local evidence is in `benchmark/.data/arm64-wal.mW1D9m/`. The measured
rows and paired intervals are in `criterion-samples.csv` and
`criterion-summary.json`. The directory includes the Rust Criterion runner,
per-VM logs, profile runs, fixture, artifact digests and kernel receipt.

### Same-host Linux ext4 reference and pVisor file placement

Two independent Criterion 0.7.0 runs on the same M4 used the same aarch64
Git 2.49.1 executable, ELF dependencies, probe, frozen workspace and Git
index. Each timed command sequence started with the alternate index absent
and used `core.fsync=none`. All twelve blobs already existed. These clocks
cover Git commands inside the guest. VM startup, file import, checkpoint
publication and host verification are outside that interval.

| Guest and file placement | 12 adds, median ms | Status and 12 adds, median ms |
| --- | ---: | ---: |
| Linux, all files on ext4 | 5.67 | 9.21 |
| Linux, worktree and alternate index on tmpfs, other files on ext4 | 4.67 | 8.15 |
| pVisor, checkpoint WAL, Git, libraries and Git metadata on virtio-fs | 274.97 | 736.43 |
| pVisor, checkpoint WAL, Git, libraries and Git metadata in guest tmpfs | 73.13 | 454.30 |
| pVisor, Git, libraries, Git metadata and whole worktree in guest tmpfs | 64.54 | 120.61 |

Linux 7.0.9 ran in a prebooted aarch64 Podman VM. The runner and its children
were pinned to one CPU in a 256 MiB cgroup. A fresh loop-backed ext4 image
held the common root. For the tmpfs arm only the worktree mount changed.
The cache was warm and each arm reused its tree across iterations. There
were 18 Criterion samples per workload, containing 72 measured ext4/tmpfs
pairs for adds and 54 for status and adds. Each iteration checked the
resulting modes, object IDs and paths against the frozen oracle.

The pVisor run used 18 randomized three-arm blocks per workload, with a
fresh 1-vCPU, 256 MiB HVF VM for every arm. A wrapper placed each selected
file set in tmpfs before running the unchanged Git probe at its original
paths. Both WAL arms exported and verified the complete stage. The tmpfs
control copied the final index out after timing for verification. Absolute
Linux/pVisor times include differences in guest kernels and cache lifetime.
Only comparisons within a cohort are paired.

Moving Git, its libraries and Git metadata into guest memory saved a paired
median 206 ms for 12 adds (95% bootstrap interval 184–221 ms) and 247 ms
for status and adds (225–344 ms). Moving the worktree into tmpfs as well
saved another 335 ms (315–370 ms) on the mixed workload. Eagerly copying
the whole tree pushed median launch-to-ready to 924 ms there, versus
141 ms with only the tools and metadata copied. The tools-and-metadata WAL
arm reached host index verification in 630 ms versus 867 ms with the
ordinary shared root. The fully private tmpfs reference reached verification
in 1,071 ms with its separate copy-out.

In the preceding checkpoint profile, the 10,672-byte stream contained
12 creates, 24 writes with 6,624 bytes of data, and 12 renames. The sole
file in the resulting stage was a 992-byte alternate index. The root-share
profile counted 11,350 READ requests over the VM lifetime in both the
ordinary and checkpoint runs. These counts identify repeated work without
assigning elapsed time to an individual request or frame.

Local inputs, measured rows, paired intervals, runner sources and per-VM
logs are in `benchmark/.data/arm64-linux-git.FXyBAQ/`. The across-cohort
table uses per-operation medians from `measured.csv` and `summary.json`.

### Git process startup and repeated directory scans on aarch64

On the same M4, 12 single-file adds took 19.42 ms with a complete pVisor
tmpfs root and 5.67 ms with a warm Linux ext4 root. Twelve invocations of
`git --version` differed by less than half a millisecond across the two.
An independent Git Trace2 run located the largest observed difference
inside the directory scan repeated by each add.

| Guest wall clock, median ms | 12 × `git --version` | One add of 12 paths | 12 single-path adds |
| --- | ---: | ---: | ---: |
| Linux, ext4 root | 2.26 | 0.54 | 5.67 |
| pVisor, tmpfs root | 2.72 | 1.77 | 19.42 |
| pVisor, tmpfs mounts for tools and repository under the shared root | 12.73 | 5.08 | 57.67 |

All three placements ran the same static timing probe, aarch64 Git 2.49.1,
loader, libraries and 1,024-file fixture. The previous tmpfs layout mounted
Git, libraries, Git metadata and the worktree inside a virtio-fs root. The
complete tmpfs layout also put the root and its lookup paths inside guest
memory with `chroot`. Linux used a temporary loop-backed ext4 image.
The probe checked filesystem types with `statfs`. Each pVisor VM had one
vCPU and 256 MiB. Linux ran in an already booted VM with the runner pinned
to one CPU in a 256 MiB cgroup.

Criterion 0.7.0 collected 24 randomized complete blocks. Each block ran
the three placements serially, using the same shuffled workload order
across placements. Each guest probe warmed all three cases before timing.
The timer covered child launch, output collection and exit. Input import,
output assertions and cleanup were outside the clock. Both add cases
started with an absent alternate index, used the same 12 existing blobs
and ran with `core.fsync=none`. Each result matched the independently
frozen paths, modes and object IDs. The version check validated all 12
outputs and the absence of an index. All measured blocks were retained.

The paired median excess over ext4 for the complete tmpfs root was
0.43 ms (95% block-bootstrap interval 0.34–0.55) for the version sequence,
1.20 ms (1.18–1.26) for the batched add and 13.71 ms (13.28–14.16) for
the separate adds. Batching reduced the cross-system gap by a paired
12.49 ms (12.12–12.99). The version sequence includes the loader, Git
version handling, pipes and exit. It provides a launch-related reference
and cannot isolate kernel exec time.

In a separate Trace2 run, Git reported 1,025 path visits for the batch
and 12,311 across the separate adds on both systems. For the 12 separate
adds, `read_directory` totaled 12.07 ms on the pVisor tmpfs root and
2.31 ms on Linux ext4. The `do_write_index` regions totaled 1.37 ms and
0.60 ms respectively. The directory region includes Git's own traversal
and matching logic. These instrumented clocks identify work to profile
and are separate from the timing sample.

Local evidence is in `benchmark/.data/arm64-git-split.JUNkCU/`.
`measured.csv` and `summary.json` contain the timed blocks and paired
contrasts. The three `trace-*.log` files and `trace-summary.json` retain
the diagnostic events and totals alongside the frozen probes and runners.

### Batching getdents64 copies on the tmpfs root

Batching directory entries closed 64% of the guest-time gap to hot Linux
ext4 for one `git add` of 12 paths and 73% for 12 single-path adds. Both
add workloads finished sooner with the new kernel in all 36 paired blocks.
The version sequence showed no detectable change.

| Guest wall clock, median ms | pVisor before | pVisor after | Linux ext4 |
| --- | ---: | ---: | ---: |
| 12 × `git --version` | 2.725 | 2.822 | 2.391 |
| One add of 12 paths | 1.798 | 0.969 | 0.534 |
| 12 single-path adds | 19.282 | 9.455 | 5.723 |

This M4 run reused the aarch64 probe, Git binary, libraries, 1,024-file
worktree, and index oracle from the preceding experiment. Both pVisor arms
used a complete guest tmpfs root on fresh 1-vCPU, 256 MiB HVF VMs. Linux
used the same warm ext4 setup. Each randomized block timed all three arms
serially, with matching workload order and one untimed warmup of each case
inside each guest probe. All measured blocks and slow values were retained.
Kernel build receipts identify four changed source files, covering the ramfs
directory iterator, visitor and syscall encoder. The encoder issues one
user copy for up to 32 regular directory entries. On a short buffer or a
copy fault, the file position advances only over complete records.

The paired median saving was 0.818 ms for the batched add (95% block-bootstrap
interval 0.791–0.865) and 9.675 ms for the single-path sequence
(9.346–10.159). The paired median excess over Linux fell from 1.244 to
0.446 ms and from 13.536 to 3.717 ms respectively. Gap closure is one minus
the ratio of the new and old paired median gaps, with 95% intervals of
61–68% and 71–76%. For the version sequence, the paired new-minus-old
change was +0.118 ms (−0.065 to +0.319).

In a separate Trace2 run, each arm visited 12,311 paths during the 12
single-path adds. Their cumulative `read_directory` time was 11.900 ms
before batching, 2.019 ms after, and 2.363 ms on Linux. A guest regression
checked differently sized records, holes, short buffers, faults inside and
between batches, and resumption on a duplicated file descriptor. Both
pVisor kernels passed. The candidate also passed the 8,192-entry virtio-fs
cookie and resume regression.

Local timing rows, paired estimates, traces, build receipts and regression
logs are in `benchmark/.data/arm64-dirent-batch.ULCqov/`.

### Where the remaining single-file add time goes

On the post-batching aarch64 kernel, the uninstrumented Git 2.49.1 took a
median 8.72 ms for 12 single-file adds, versus 5.37 ms on Linux ext4. The
paired median gap in these 36 new blocks was 3.22 ms (95% bootstrap
interval 3.02–3.58 ms). The preceding kernel comparison measured 3.72 ms.
The first add found the alternate index absent. The next eleven mapped
and decoded an existing index. Each add exclusively created one lock,
wrote its new index with two writes, and successfully renamed it.

| Operation, µs per add | pVisor tmpfs | Linux ext4 |
| --- | ---: | ---: |
| Read index, including the initial miss | 8.8 | 17.7 |
| Exclusively create `alternate-index.lock` | 5.1 | 7.4 |
| Git index-write phase, no worktree rechecks | 14.6 | 18.9 |
| Git index-write phase, with worktree rechecks | 88.6 | — |
| Rename lock over alternate index | 8.0 | 17.1 |

Each cell is the median block total divided by 12. Git's own performance
timers cover index decoding and the write phase including serialization
and close. Creation and rename are timed around their libc calls. Git's
timestamp rechecks during writing produced two groups. In 20 of 36 pVisor
profile blocks Git made 12 worktree file opens, and in 16 it made 78.
Linux opened 12 in all 36. The existing Linux fixture retained its input
mtimes, while pVisor copied inputs to a new tmpfs during VM setup.

A separate 24-block crossover set the 12 worktree mtimes to the same old
value on both systems, or to the same future value to force checks. Every
add started from the index produced by the preceding add in its sequence.
With future mtimes, each add reopened every previously added path before
its first index write. This totaled 66 extra opens per sequence on each system. Changing the
mtimes raised the 12-command index-write timer by a paired 0.924 ms on
pVisor and 0.459 ms on ext4. The write phase of the twelfth add alone
rose from 14.6 to 166.8 µs on pVisor and from 20.2 to 90.5 µs on ext4.
The two data writes themselves totaled about 0.03 ms per sequence on
pVisor and 0.06 ms on Linux in both timestamp conditions. With old
mtimes, the four requested phases together took 0.43 ms versus 0.75 ms.
The uninstrumented end-to-end gap was still 2.55 ms.

Two broader intervals showed positive paired excess in the original
fixture. From parent launch to lock creation, excluding the timing
library's own initialization, the excess was 1.53 ms (1.40–1.63).
Launch to the library constructor contributed 0.74 ms and the end of its
initialization to the lock request contributed 0.81 ms. These intervals
include loading and Git repository setup. In a separate Trace2 condition,
the interval from the end of `read_directory` to entry into
`do_write_index` cost an extra 0.99 ms (0.91–1.03). It contains worktree
content and packed-object lookup. In the libc-only condition the interval
from opening the multi-pack index to opening the pack index accounted
for 0.46 ms (0.44–0.48), including intervening Git work.

The clean arm used the original Git executable. The diagnostic copy
explicitly linked a timing library and retained byte-identical `.text`
and `.rodata` sections. The probe verified the filesystem type, index
paths, modes and object IDs, success of each operation, and removal of
the lock. Arms and observer conditions were interleaved on the same M4.
The instrumented read/write and locking condition added a paired 0.77 ms
to pVisor and 1.64 ms to Linux per sequence. This difference in observer
cost limits attribution of the clean 3.22 ms gap to exact percentages.

Local evidence is in `benchmark/.data/arm64-index-phases.lFeFaU/`.
`per-add-us.csv` reports all twelve positions, `commands.csv` retains
individual timings, and `mtime/` contains the controlled experiment.

### Process entry, repository setup and pack lookups with matched mtimes

On the same M4, each sequence set and verified the mtime of all 1,024
worktree files and all 29 Git metadata files to 2020-01-01 00:00:00 UTC
before starting the clock. The index was initially absent. Each of twelve
new Git processes added one existing packed blob. Each instrumented process
opened exactly one worktree file. Each sequence verified the twelve staged
modes, paths and object IDs and the absence of the lock. Each placement
reused its previous kernel. Both ran Git 2.49.1 with the same shared libraries.

In 40 randomized paired blocks, stock Git took 7.72 ms on pVisor tmpfs
and 5.47 ms on Linux ext4. The paired gap was 2.30 ms (95% bootstrap
interval 2.13–2.38). Repeating the preceding low-frequency probe with
matched mtimes gave a 1.45 ms pre-lock gap (1.41–1.51). A separate
diagnostic copy timed both ELF entry points and the two setup calls in
Git's builtin dispatcher. Its pre-lock gap was 1.57 ms (1.48–1.63).
An independent 40-block run with the same mtimes gave 1.61 ms with the
preceding probe and 1.68 ms with the entry-point probe.

| Interval, ms summed over 12 adds | pVisor | Linux ext4 | Paired excess |
| --- | ---: | ---: | ---: |
| Parent begins launch to first userspace timestamp in the musl interpreter | 1.448 | 0.640 | +0.814 |
| Interpreter entry to Git ELF entry, including loading and relocation | 1.127 | 1.103 | +0.030 |
| `setup_git_directory()` | 0.584 | 0.247 | +0.333 |
| `setup_work_tree()` | 0.040 | 0.024 | +0.016 |
| Remaining runtime and Git setup before lock creation | 1.011 | 0.632 | +0.370 |

The launch interval includes the parent's stdio and process setup,
scheduling, and kernel work to execute Git and enter the interpreter.
Both repository paths were explicit command-line arguments, so repository
setup measured validation and configuration with a known Git directory.
The diagnostic copy timed the actual setup call sites using matching
Alpine debug symbols, build ID `d0c322073aa13e3504e5e2b14c56a7fee991f1f1`.
Probe initialization and time spent in the two entry markers were excluded.
Each column is a median over blocks, with differences paired before taking
their median.

The low-frequency probe measured a 0.431 ms excess from the start of
opening `multi-pack-index` to the start of opening the pack's `.idx`.
The per-operation probe measured 0.488 ms for that interval with the
ARM virtual counter and 0.485 ms with monotonic timestamps at the same
boundaries. Both arms reported a 24 MHz counter. Individual libc-call
durations below use the counter. All twelve processes had the same pack
layout, call sequence and expected lookup results.

| File operation, ms summed over 12 adds | pVisor | Linux ext4 | Paired excess |
| --- | ---: | ---: | ---: |
| Three failed `access` calls per add for `.keep`, `.promisor` and `.mtimes` | 0.331 | 0.012 | +0.319 |
| `stat` the existing `.pack` | 0.115 | 0.006 | +0.109 |
| Open, stat, map and close `multi-pack-index` | 0.084 | 0.025 | +0.059 |
| Open, enumerate and close the pack directory | 0.105 | 0.057 | +0.049 |
| Subsequent `open` of `.idx` | 0.106 | 0.010 | +0.097 |
| Subsequent `open` of `.pack` | 0.106 | 0.008 | +0.098 |
| Subsequent `utime` of `.pack` | 0.106 | 0.009 | +0.097 |

The three missing paths and the successful pack stat together accounted
for a paired 0.427 ms excess. The `mmap` calls themselves were 0.006 ms
faster for the multi-pack index and 0.015 ms faster for the pack index on
pVisor. A separate condition read one byte from each of the eight pages of
each index immediately after mapping. That first pass took 0.007–0.008 ms
per mapping type over the twelve commands on pVisor and 0.008–0.009 ms on
Linux. The late opens and timestamp update occur after the 0.488 ms interval.

The frozen inputs, instrumentation sources, raw logs and first run are in
`benchmark/.data/arm64-start-pack.Vv7YjZ/`. The reported per-operation
cohort and its independent clock comparison are in `counter-final/`.
The two incomplete counter calibration runs were retained separately and
contributed no samples. Both completed runs validated all 4,800 measured
Git commands apiece, excluding warmup and calibration.

### Warm tmpfs lookup and pathname copy on aarch64

Ordinary tmpfs uses an empty dentry revalidation policy. On the first
`ENOENT`, VFS inserts a negative entry in the parent directory. Subsequent
lookups can return it directly. Creation and rename publish positive
entries under the same directory lock.

A separate cold run of stock Git on the previous kernel traced the VFS
negative-hit branch and the underlying ramfs inode lookup. For each of
`.keep`, `.promisor` and `.mtimes`, the first add reached the inode once.
The next eleven adds hit the cached negative entry, giving three backend
lookups and 33 cache hits across twelve processes. Timing runs used kernels
without these trace points.

An aligned 50-byte relative pathname passed to `faccessat` with an
invalid directory fd took 5.99 µs on the previous kernel. The fd check
stops resolution before the dentry lookup. A valid fd and a warm missing
name took 5.81 µs, and a warm existing name took 5.85 µs. These are
diagnostic medians of three 4,000-call passes on the all-tmpfs guest.
The syscall copied the name from userspace in aligned words with bytewise
edges. Each copy entered and left the arm64 user-access sequence.

The candidate copies at most 128 bytes within the current page, scans
the copied prefix for NUL, and consumes bytes only through the terminator.
The same three controls took 1.05, 1.21 and 1.22 µs. With a 77-byte
absolute path the warm negative lookup fell from 8.51 to 1.48 µs.
The two measured kernel build receipts differ only in `util/read_cstring.rs`.

The table shows milliseconds per sequence of 12 separate single-file
adds. Each of 42 randomized blocks ran both pVisor kernels and Linux
ext4 on the same M4 with the preceding Git binary, verified mtimes and
index-content oracle. The end-to-end row uses uninstrumented Git. File
operations use the separate ARM-counter probe.

| Work per 12 adds | Previous tmpfs | Batched pathname copy | Linux ext4 |
| --- | ---: | ---: | ---: |
| End to end | 8.141 | 6.024 | 5.682 |
| 36 negative `access` calls in the pack directory | 0.339 | 0.057 | 0.013 |
| 12 successful `stat` calls on the pack | 0.120 | 0.029 | 0.005 |
| Multi-pack index open to pack index open, low-frequency probe | 0.706 | 0.253 | 0.257 |

The candidate won all 42 end-to-end comparisons and saved a paired
2.158 ms (95% bootstrap interval 1.964–2.241), or 26.4%. The paired
gap to ext4 fell from 2.438 to 0.299 ms (0.171–0.393). The three
negative checks saved 0.281 ms (0.279–0.285). Other syscalls and
process startup also use the common string reader.

Both kernels passed the guest regression for paths ending at a page
boundary, names spanning mapped pages, unterminated input ending at an
unreadable page, and the exact pathname length limit. A second process
created a previously missing name. Subsequent stat, hard link, rename
within and across directories, and unlink all observed the expected inode
or `ENOENT`. The local raw logs, timings and source receipts are in
`benchmark/.data/arm64-tmpfs-lookup.qRRiJr/`.

### Parent launch to musl entry on aarch64

On the same M4, the current all-tmpfs guest and Linux ext4 ran Alpine
Git 2.49.1 with the same four environment variables and the same Rust
`Command::output()` parent. Worktree and repository mtimes were aligned
before each twelve-command sequence. Every add sequence started with an
absent alternate index and verified all twelve staged entries. Version
queries checked stdout, exit status and absence of the alternate index.
The tables use milliseconds per twelve sequential processes. Each guest
column is a median over 40 measured blocks. Differences are medians of
within-block differences, with 95% paired block-bootstrap intervals.

| Workload and clock | pVisor tmpfs | Linux ext4 | Paired difference (95% interval) |
| --- | ---: | ---: | ---: |
| Single-file adds, stock Git wall time | 6.145 | 5.845 | +0.306 (+0.213 to +0.355) |
| Version queries, stock Git wall time | 2.314 | 2.390 | −0.091 (−0.140 to −0.032) |
| Single-file adds, parent call to interpreter entry | 0.989 | 0.664 | +0.331 (+0.300 to +0.351) |
| Version queries, parent call to interpreter entry | 0.778 | 0.632 | +0.145 (+0.121 to +0.176) |

The entry probe read the arm64 virtual counter at musl's original ELF
entry address, before its first write to stderr. The diagnostic Git
executable changed only the equal-length interpreter pathname. Its argv
and environment were identical to stock Git. Counter samples on either
side of each sequence mapped ticks to the guest monotonic clock. Subtracting
the entry-only launch interval from a separate stock add sequence in the
same block left a paired difference of −0.035 ms (−0.102 to +0.023).

The parent used musl `posix_spawnp` and arm64 `clone` with
`CLONE_VM | CLONE_VFORK` and exit signal `SIGCHLD`. Both guests
confirmed the flags and the child PID. A second 40-block cohort marked
the clone instruction, the child's first return to userspace and its
`execve` call with the same counter on both guests. Kernel tracing was
off for these measurements.

| Interval | Add, pVisor | Add, Linux | Add difference | Version difference |
| --- | ---: | ---: | ---: | ---: |
| Parent call to clone | 0.115 | 0.087 | +0.027 | +0.030 |
| Clone to child's return to userspace | 0.241 | 0.167 | +0.070 | +0.065 |
| Child setup before execve | 0.096 | 0.027 | +0.068 | +0.070 |
| Execve to first interpreter instruction | 0.518 | 0.343 | +0.174 | −0.004 |
| Parent call to interpreter entry | 0.967 | 0.625 | +0.338 | +0.161 |

The two workloads differed by nine argument strings. Plain `--version`
used two arguments totaling 23 bytes including terminators. A third
command used the same Git global options as add, followed by
`--version -- 000.txt`. This produced the same version output and
matched add's eleven arguments and 136 bytes. Extending the version
command increased execve-to-entry time by 0.192 ms on pVisor and
0.017 ms on Linux. Its paired excess of 0.177 ms (+0.163 to +0.188)
reproduced the add effect. Inside pVisor, reading the argv and envp
vectors took 0.337 ms for add and 0.148 ms for plain version. Their
paired difference was +0.189 ms (+0.185 to +0.192). The path reads
one userspace pointer and then its NUL-terminated string per argument.

Separate kernel traces matched events by parent and child PID. On pVisor
the first dispatch interval ran from the call making the child runnable
to the start of its kernel task. Linux used `sched_wakeup_new` to the
first `sched_switch` to the child. For add these intervals were 0.198
and 0.039 ms. After the first dispatch, Linux recorded a further 0.080 ms
off CPU before musl entry, mostly after the successful execve. The
corresponding pVisor median was zero. The paired difference for initial
dispatch plus subsequent off-CPU time was +0.077 ms (+0.069 to +0.083).
The full Linux event set increased measured parent-to-entry time by
0.134 ms in the counter cohort. The stock wall times and common counter
intervals above use separate runs with those events disabled.

A final 40-block run enabled only `sched_wakeup_new` on Linux to locate
the split inside clone. It paired that run with tracing disabled on
Linux and with the pVisor diagnostic kernel. The effect of the Linux
trace on the complete add launch was −0.003 ms (−0.026 to +0.016).
The pVisor ready mark precedes the call to run the child. The Linux
ready event fires after enqueue. The interval from that mark to the first
child userspace timestamp includes dispatch and the return to userspace.

| Interval, ms per twelve | Add, pVisor | Add, Linux | Add difference | Version difference |
| --- | ---: | ---: | ---: | ---: |
| Parent call to clone | 0.112 | 0.085 | +0.027 | +0.032 |
| Clone to ready mark | 0.042 | 0.131 | −0.089 | −0.085 |
| Ready mark to first child userspace return | 0.193 | 0.048 | +0.144 | +0.136 |
| Child setup before execve | 0.095 | 0.026 | +0.068 | +0.068 |
| Execve to musl entry | 0.504 | 0.328 | +0.176 | −0.004 |
| Parent call to musl entry | 0.949 | 0.629 | +0.324 | +0.143 |

Each of the three cohorts excluded warmup and calibration. Together they
validated 14,400 measured Git commands. Frozen probe sources, binary
hashes, Criterion samples and command-level clocks are in
`benchmark/.data/arm64-spawn-split.gl7VMJ/`. The separate counter and
wakeup-only cohorts are in `counter/` and `wakeup/`. The first Linux
trace setup failed before collecting any samples and was retained in
`failed-pid-filter/`.

### Batched exec argument pointers on aarch64

The guest reads up to sixteen pointers at a time from each of the
`argv` and `envp` arrays. Each batch ends within the current page,
except when the next required pointer itself straddles the boundary.
Strings are still copied in order until the first null pointer.

On the same M4, 48 randomized complete blocks compared the previous
kernel, the batched kernel and Linux ext4. Each block also ran three
separate diagnostic arms with the same instruments as the previous
launch experiment. All arms aligned the mtimes of 1,024 worktree files
and 29 metadata files. Each twelve-add sequence started with an absent
alternate index and checked the twelve staged entries against the oracle.
Both version controls checked stdout and absence of the index. The
matched control and add each passed eleven arguments totaling 136 bytes
including terminators. Plain version passed two arguments totaling 23
bytes. All three used the same four environment variables.

Stock Git wall times are in ms per twelve sequential commands. Savings
and gaps are medians of within-block differences, with 95% block-bootstrap
intervals. The individual guest columns are medians for each arm.

| Workload | Previous tmpfs | Batched tmpfs | Linux ext4 | Time saved | Batched minus ext4 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Single-file add | 5.881 | 5.728 | 5.665 | +0.187 (+0.029 to +0.277) | +0.032 (−0.082 to +0.186) |
| Version | 2.212 | 2.162 | 2.264 | +0.077 (+0.026 to +0.124) | −0.080 (−0.174 to −0.045) |
| Version with matched arguments | 2.439 | 2.288 | 2.307 | +0.160 (+0.113 to +0.227) | −0.048 (−0.085 to +0.037) |

The previous kernel's paired add gap to ext4 in this cohort was +0.171 ms
(+0.067 to +0.312). In the diagnostic runs the interval from the child's
execve call to musl entry fell from 0.510 to 0.359 ms. Linux took
0.349 ms, leaving a paired +0.015 ms gap (+0.002 to +0.026).

| Kernel time reading both vectors, ms per twelve | Previous tmpfs | Batched tmpfs | Paired saving |
| --- | ---: | ---: | ---: |
| Single-file add | 0.341 | 0.187 | 0.153 |
| Plain version | 0.150 | 0.087 | 0.062 |
| Version with matched arguments | 0.341 | 0.187 | 0.153 |
| Add minus plain version, within block | 0.189 | 0.098 | 0.091 |
| Matched version minus plain version, within block | 0.191 | 0.099 | 0.090 |

Batching recovered 0.091 ms (0.086 to 0.095) of the incremental
argument cost, or 48% by the median paired fraction. The matched version
control reproduced the saving without staging a file. The remaining
0.098 ms covers the whole vector reader, including per-string work.

Each before/after kernel receipt differed in the exec implementation alone
among the build inputs. Both guest kernels passed the standalone exec
vector regression for multi-batch, unaligned and page-boundary arrays,
empty vectors, missing terminators and overlong strings. The local
sources, receipts, command clocks, index checks and Criterion samples
are in `benchmark/.data/arm64-exec-argv.WFDhxU/`. All 10,368 measured Git
commands passed their checks.

A second 48-block stock-Git run used the release kernel rebuilt after
formatting the Rust source. Relinking changed the address of the vector
reader. The final binary passed the same exec-vector regression. Its
independent release comparison is in `arm64-exec-argv.WFDhxU/release/`
under the same local data directory.

| Workload, ms per twelve | Previous tmpfs | Final tmpfs | Linux ext4 | Time saved | Final minus ext4 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Single-file add | 6.117 | 5.971 | 5.905 | +0.103 (+0.050 to +0.219) | +0.058 (−0.089 to +0.190) |
| Version | 2.264 | 2.250 | 2.357 | +0.027 (−0.038 to +0.094) | −0.118 (−0.178 to −0.074) |
| Version with matched arguments | 2.480 | 2.358 | 2.399 | +0.085 (+0.053 to +0.201) | −0.046 (−0.092 to +0.004) |

### Writable inode pages on aarch64 checkpoint WAL

On the M4 HVF host, 32 randomized pairs compared the prior local byte buffer
with the per-inode page cache. Each arm launched a fresh 1-vCPU, 256 MiB
guest with the same Git executable, repository and frozen 1,024-file
baseline. The worktree and alternate index were on the checkpoint WAL mount.
Sixteen measured pairs ran the previous kernel first. The other sixteen
ran the new kernel first. Both kernels used the same toolchain and release
profile. The kernel receipts differ in nine filesystem and VM source files.

| Time in ms per 12 sequential single-file adds | Previous median | Page cache median | Paired change, after minus before (95% CI) |
| --- | ---: | ---: | ---: |
| Guest Git commands | 231.98 | 233.22 | +0.79 (−0.29 to +3.73) |
| VM launch through verified host stage | 325.85 | 328.12 | +1.43 (−1.50 to +2.64) |

Each interval uses 30,000 bootstrap resamples of the 32 measured pairs.
All measured pairs, including slow observations, contributed. The guest clock
covers the twelve Git commands. The host clock starts just before VM launch
and ends after exit, receiver replay, validation of all twelve index entries
with host Git and the stage directory check. Fixture creation and the
1,024-file baseline audit take place outside that clock.

Both intervals include zero. Every checkpoint cursor was zero at guest
completion before the exit barrier. Every replay consumed 48 frames and
10,672 bytes, covering one create, two writes and one rename per add. The
resulting index grew from 112 to 992 bytes. Each version fit on one guest
page, limiting the bytes saved by removing full-index copies at mmap time.

Separate HVF probes checked resident private mappings across descriptor
writes, private COW isolation, shrink and regrowth, and rejection of shared
maps. Immediate and checkpoint replay both yielded eight frames with the
expected file contents. A full-log write test retained the last accepted
size and bytes in the guest and on replay. Additional probes verified
replacement and unlink with open descriptors, sparse stage contents and
the explicit filesystem checkpoint. The local runner, kernel receipts,
samples and probe logs are in `benchmark/.data/arm64-wal-pages.0msERk/`.

### Cold-boot Linux ext4 and checkpoint WAL on aarch64

The M4 ran 30 randomized three-arm blocks. Each arm booted a fresh
1-vCPU, 256 MiB guest for the same twelve single-file adds. Each of the
six execution orders occurred five times. Git 2.49.1, its libraries, the
probe, all 1,024 worktree files and the packed repository came from the
previous WAL run. Preflight compared all input file bytes and matched
mtimes to nanosecond precision. The host retained its caches across trials.

| Time per twelve adds, ms | Linux ext4 | Previous WAL | WAL with inode pages |
| --- | ---: | ---: | ---: |
| Guest Git commands | 13.91 | 233.02 | 233.36 |
| Launch to guest ready | 484.29 | 56.35 | 56.81 |
| Guest ready to verified host stage | 44.93 | 271.02 | 272.70 |
| VM exit to verified host stage | 22.74 | 22.51 | 22.68 |
| Launch to verified host stage | 528.93 | 328.93 | 330.24 |

The entries are per-arm medians. For WAL with inode pages minus ext4 the
paired guest difference was +219.63 (+216.83 to +231.54) ms and the paired
launch-to-verification difference was -195.32 (-198.49 to -186.46) ms. The intervals
are 95% bootstrap intervals with 30,000 resamples of complete blocks.
The measured WAL page-cache change relative to the previous WAL was
+0.72 (-2.34 to +7.56) ms for Git and
+2.98 (-3.21 to +11.74) ms through host verification.

Linux 7.0.9 booted via vfkit and Apple Virtualization.framework from a
private clone of a journaled ext4 virtio-blk disk. Git, its libraries,
repository and worktree lived on that disk. Shutdown synced the filesystem
and remounted it read-only. A prestarted local Linux helper used debugfs
to extract the named index from the stopped disk, check lock-file absence,
and publish it to a private host stage. pVisor booted the Rust kernel via
HVF with its ordinary virtio-fs tool and repository root and a checkpoint
WAL worktree. Each WAL export consumed 48 frames totaling 10,672 bytes.
The host used the same Git oracle to verify all 12 paths, modes and blob
IDs in every arm. The total clock includes the respective export paths.
All ext4 worktrees and Git metadata passed a separate post-run audit.

The guest clock includes the storage placement and kernel differences.
The full-lifecycle clock also includes VMM startup, guest boot and host
export. The local runner, raw observations, receipts and disk audits
are under `benchmark/.data/arm64-wal-ext4.Kusb1q/aligned/`.

### Where the 227.81 ms ready-to-verification gap occurs

In the 30 blocks above, the twelve adds accounted for a median 96.5% of
the paired ready-to-verification difference. The paired median differences
(WAL minus ext4) were +219.63 ms for Git, +7.94 ms for the remaining time
before VM exit and +0.21 ms for host export and validation after exit.
The 95% bootstrap interval for the last difference was -0.27 to +0.53 ms.
The middle interval includes the guest's extra `git ls-files`, lock check,
handshakes and shutdown. Its timestamps cannot isolate the checkpoint.

Twelve additional randomized six-arm blocks on the M4 kept the same pVisor
kernel, Git binary, timed probe, worktree and checkpoint WAL. Every arm
verified the twelve index entries and replayed 48 frames (10,672 bytes).
Each preloaded arm copied identical inputs with matching mtimes before the
ready marker. The placements below determine which copies Git actually used.

| Placement during the twelve adds | Median guest Git time (ms) | Root share READ | Root share LOOKUP | Root share GETATTR |
| --- | ---: | ---: | ---: | ---: |
| Ordinary virtio-fs root | 239.10 | 9,444 | 1,536 | 1,116 |
| Same root after preload | 237.91 | 9,444 | 1,536 | 1,116 |
| Git, musl and libraries on tmpfs | 95.50 | 276 | 1,464 | 984 |
| Git repository metadata on tmpfs | 189.78 | 9,168 | 948 | 828 |
| Both sets on tmpfs | 61.39 | 0 | 876 | 696 |
| Both sets plus guest-local root | 26.50 | 0 | 0 | 0 |

Against the preloaded shared root, placement of tools saved a paired
142.37 ms (95% interval 129.84 to 158.26), repository metadata alone
saved 46.28 ms (40.78 to 54.27) and both saved 176.94 ms (164.83 to
189.31). Switching from both bind mounts to the guest-local root saved
another 35.22 ms (33.61 to 35.79). The root switch also changes where
ancillary paths resolve. Each placement measures a combined effect.

The request counts come from separate profiled VMs, subtracting a zero-add
control with the same preparation and exit sequence for each placement.
All six stage shares added 12 READ requests and zero WRITE, CREATE or
RENAME requests. The ordinary tool root sets entry and attribute TTLs to
zero. Its macOS passthrough opens omit `FOPEN_KEEP_CACHE`, which causes
the guest to invalidate inode pages on reopen. Serving the tools locally
eliminated 9,168 repeated protocol reads over twelve processes.
Samples, paired intervals, diagnostic sources and protocol counts are in
`benchmark/.data/arm64-wal-placement.gGhClH/`.

### Retaining immutable tool pages across Git processes on aarch64

The M4 ran 24 fresh-VM blocks with one vCPU and 256 MiB per guest. Each
ordering of the four arms occurred once. The two split-share arms used
the same driver and physically stable copies of `/usr` and `/lib`, including
Git, musl and the shared libraries. Both mounts enforced read-only access
with zero entry and attribute TTLs. The immutable arm returned
`FOPEN_KEEP_CACHE` on file OPEN. The private guest root, repository
metadata and checkpoint WAL worktree kept their earlier placement.
The original unsplit WAL driver and the frozen Linux ext4 disk ran in
every block. Each WAL stage replayed 48 frames (10,672 bytes). Host Git
checked all twelve paths, modes and object IDs, with no lock remaining.

| Median milliseconds per twelve single-file adds | Original WAL | Split live tools | Split immutable tools | Linux ext4 |
| --- | ---: | ---: | ---: | ---: |
| Guest Git commands | 260.68 | 258.98 | 137.06 | 14.10 |
| Launch to ready | 63.22 | 65.56 | 65.95 | 532.82 |
| Ready to verified host stage | 301.93 | 304.83 | 171.30 | 47.73 |
| Exit to verified host stage | 25.23 | 25.76 | 26.18 | 25.49 |
| Launch to verified host stage | 363.58 | 371.99 | 236.60 | 580.15 |

Enabling file-page reuse at identical mount placement saved
+115.69 (+101.63 to +126.39) ms for Git and
+125.68 (+108.40 to +143.35) ms from ready to
host verification. Relative to the original WAL configuration the savings
were +136.43 (+118.81 to +147.84) and
+145.98 (+125.04 to +159.42) ms respectively.
Immutable WAL minus ext4 measured +122.40 (+112.01 to +143.22) ms
for Git, +119.79 (+109.99 to +138.72) ms from ready
to verification and -338.77 (-374.60 to -317.15) ms from launch
to verification. All differences are paired medians with 95% bootstrap
intervals (30,000 resamples of complete blocks).

Separate 0-, 1- and 12-add profiled VMs subtracted boot and shutdown requests.
The first Git process issued 764 tool READ requests in both split arms.
The remaining eleven issued 8,404 with live tools and zero with immutable
tools. Across all mounts the twelve-add increment fell from 9,456 to
1,052. The latter comprises 764 tool, 276 ordinary root and 12 WAL
baseline reads. The unsplit control also issued 9,456 reads.
The runner, per-block observations, separate protocol counts, tool hashes
and ext4 disk audits are in `benchmark/.data/arm64-tool-pages.0Yi7FB/`.

### VFS entry and attribute reuse on aarch64 checkpoint WAL

The local M4 ran 24 balanced four-arm blocks with the same Git executable,
input timestamps, guest memory, CPU count and checkpoint workload as the
tool-page experiment. The previous arm used that experiment's signed driver.
The layout control mounted an independent writable repository copy at
`/git-metadata`, with zero metadata validity and tool pages retained.
The candidate used the same layout and gave the physically immutable tools and
VM-private repository 60-second metadata validity. The guest negotiated
virtio-fs bit 18 and cached zero-node FUSE lookup replies by parent and
name. Repository files kept their ordinary close-to-open data policy.
Git issued 36 SETATTRs on the pack across
twelve adds. The pack mtime advanced and every repository file retained its
contents in every measured WAL VM. A shared read-only repository would change
this workload. Each ext4 VM used a fresh clone of the same journaled disk.

| Median time for twelve adds (ms) | Previous tool pages | Split repository, TTL zero | Metadata cache | Linux ext4 |
| --- | ---: | ---: | ---: | ---: |
| Guest Git commands | 135.18 | 137.56 | 104.09 | 14.02 |
| Guest ready to verified host stage | 169.21 | 171.98 | 137.58 | 48.34 |
| VM exit to verified host stage | 26.66 | 25.77 | 26.99 | 25.52 |
| Launch to verified host stage | 233.95 | 235.27 | 204.33 | 573.65 |

Relative to the previous arm the paired savings were 27.80 ms (95% interval
21.69 to 35.63) for Git and 29.70 ms (20.60 to 37.16) from ready through
host verification. At identical mount placement they were 34.29 ms
(29.99 to 37.53) and 36.18 ms (27.13 to 39.04). The previous guest gap
to ext4 was 120.37 ms in these blocks, versus 122.40 ms in the earlier
experiment. The candidate exceeded ext4 by 90.63 ms (87.65 to 97.25)
for Git and 90.99 ms (86.56 to 95.87) from ready through verification.
Intervals use 30,000 bootstrap resamples of complete blocks.
Exit-to-verification savings were −0.41 ms (−1.53 to +0.25).
All stages passed the twelve-path, mode, blob and
lock checks. All checkpoint receipts contained 48 frames and 10,672 bytes.

Protocol traces ran in separate VMs. The counts subtract the corresponding
zero-add boot and shutdown control. The zero, one and twelve prefixes used
the same Git invocation as the timing run. Resolved request paths were
checked against the final per-device protocol totals.

| Scope over twelve adds | Previous LOOKUP / GETATTR | Same-layout control | Metadata cache |
| --- | ---: | ---: | ---: |
| Tool paths including their mountpoint lookups on the root | 228 / 228 | 228 / 228 | 105 / 0 |
| /git-metadata including its mountpoint lookup on the root | 924 / 288 | 924 / 624 | 355 / 12 |
| Other paths | 384 / 696 | 384 / 696 | 384 / 696 |
| All mounts | 1,536 / 1,212 | 1,536 / 1,548 | 844 / 708 |

Inside the tool mounts, LOOKUPs fell from 132 to nine (six on `/usr`, three
on `/lib`) and GETATTRs from 228 to zero. The root received another 96
tool mountpoint LOOKUPs in each arm. Inside the candidate repository mount
there were 19 LOOKUPs and 12 GETATTRs.
The other 336 repository-path LOOKUPs resolved the mountpoint on the ordinary
root. The ordinary root handled 816 of the 844 remaining LOOKUPs, and
all 696 other GETATTRs targeted its root inode. Each of the missing
pack sidecars (`.keep`, `.promisor`, `.mtimes`) fell from twelve host LOOKUPs
to one. The remaining eleven processes reused the absence in the VFS. Total
READs stayed at 1,052. A separate guest verified the second host lookup
after an 80 ms negative TTL expired, creation and rename over cached misses,
hard link, unlink, replacement by a directory, resized file attributes, and
immediate visibility of a host-created name on the ordinary root. A guest
with the previous kernel ran all twelve adds against the final host. It
received plain ENOENT, issued twelve LOOKUPs for the absent `.keep` file
and produced a verified 48-frame checkpoint.
The sources, phase timestamps, per-path counters, receipts and ext4 audits are
in `benchmark/.data/arm64-dentry-lease.1kOlE1/`.

### Live root search and mountpoint revalidation on aarch64

Each Git issued 58 root GETATTRs and 28 LOOKUPs for the name `git-metadata`
in the ordinary passthrough root. The path resolver checks directory search
permission before descending. At the start of an absolute walk there is no
parent lookup reply to supply root attributes, and the root has zero TTL.
The old permission check fetched the mode and owner before checking
`CAP_DAC_OVERRIDE`. The new directory-search check can decide from the
current task's capability and the inode's type. Ordinary permission checks
and explicit stat still fetch live attributes when needed.

The earlier zero-TTL repository control shows the paths behind the 28
mountpoint crossings per Git. Nine ended in or under `objects/pack`,
five in `config`, three in `commondir`, two in `HEAD`, and nine elsewhere
or at the mount root. These are final observed LOOKUP components on walks
in the split layout. Resolving a covered name on the live root still checks
the backing inode and generation before following the mounted filesystem.
An idle queue on an ordinary APFS passthrough root can now perform that
check synchronously on the HVF vCPU using the existing virtio-fs bit 23.

The M4 ran 24 fresh-VM blocks, one per permutation of the four arms, with
one aarch64 vCPU and 256 MiB per VM. All WAL arms used the previous
experiment's private writable repository, immutable tools and checkpoint
fixture. The search-only arm used the candidate executable with
`PVISOR_VM_FS_INLINE_METADATA=0`. Linux ran the same Git on a fresh clone
of the journaled ext4 disk. Profile VMs were separate from timing.

| Median ms per 12 single-file adds | Previous WAL | Directory search only | Search and synchronous root lookup | Linux ext4 |
| --- | ---: | ---: | ---: | ---: |
| Guest Git commands | 88.39 | 71.65 | 67.41 | 13.44 |
| Ready to host stage verification | 117.75 | 100.00 | 95.47 | 46.59 |
| Exit to host stage verification | 23.96 | 23.41 | 23.30 | 23.90 |
| Launch to host stage verification | 178.64 | 157.93 | 155.76 | 528.01 |

Paired medians gave savings of 21.18 ms (95% interval 19.08 to 25.78)
for guest Git and 22.65 ms (19.69 to 28.55) from ready to verification.
The search-only change saved 16.08 ms (14.92 to 20.82) for Git. Enabling
synchronous root lookups then saved 4.61 ms (2.88 to 5.57). Each contrast
uses its own paired differences and 30,000 bootstrap resamples of complete
blocks. The candidate exceeded ext4 by 53.89 ms (52.98 to 57.05) for Git
and 50.70 ms (48.38 to 53.51) from ready to verification. The previous
guest binary's gap remeasured at 74.93 ms in this cohort.

| Workload increment above a zero-add VM | Previous WAL | Search only | Both changes |
| --- | ---: | ---: | ---: |
| GETATTR on the root inode | 696 | 0 | 0 |
| GETATTR across all mounts | 708 | 11 | 11 |
| Root LOOKUP of `git-metadata` | 336 | 336 | 336 |
| All LOOKUPs on the ordinary root | 816 | 816 | 816 |
| LOOKUPs completed on the vCPU | 0 | 0 | 815 |
| All READs / pack SETATTRs | 1,052 / 36 | 1,052 / 36 | 1,052 / 36 |

A host/guest handshake on each version verified creation after a miss, a
host write, replacement and removal of the covered directory, and chmod
of the root. An explicit stat observed the new mode. An unprivileged task
was denied search at 0700 and regained access at 0755 on its next request.
The host restored the mountpoint name before guest shutdown. In every
timed WAL trial the published cursor stayed zero before checkpoint, then
the receiver replayed 48 frames (10,672 bytes). Host Git verified all
twelve index entries and the absence of the lock file in every arm.
Per-block data, the frozen runner, protocol counts, visibility probe and
ext4 disk audits are in `benchmark/.data/arm64-root-walk.n06nEv/`.

### First Git process versus the following eleven on aarch64

The M4 ran 24 fresh-VM blocks, one per ordering of four arms. The live-root
WAL executable and receiver were the binaries used for the 53.89 ms result
above. Linux ext4 and WAL ran the same split probe binary, Git, musl and
libraries with the same fixture bytes and mtimes. The probe recorded a
monotonic timestamp when the first child returned and another when child
twelve returned. Printing, the extra `ls-files`, the checkpoint and host
verification all followed the last timestamp. Each VM had one aarch64 vCPU
and 256 MiB. Cold here describes the guest's tool pages at the first add.

| Guest interval, median ms | Live-root WAL | Linux ext4 | Paired WAL minus ext4, ms (95% interval) |
| --- | ---: | ---: | ---: |
| First single-file add | 20.02 | 5.50 | 13.70 (12.06 to 15.12) |
| Following eleven | 61.81 | 8.71 | 52.69 (49.45 to 54.50) |
| Per add in those eleven | 5.62 | 0.79 | 4.79 (4.50 to 4.95) |
| All twelve | 82.76 | 14.08 | 66.97 (58.63 to 69.99) |

The 53.89 ms was measured in the previous cohort. Every contrast here uses
within-block differences and 30,000 bootstrap resamples of complete blocks.
Medians of individual phases can sum to a different value from the median
of block totals.

Twelve additional fresh VMs recorded aarch64 counter ticks at guest FUSE
submission and completion. Lookup intervals cover the synchronous
`do_fuse_op`, including ENOENT. Tool reads cover submission through
completion of the page callback or return of the synchronous wait. Each
phase uses the union of intervals. The host handler column comes from
twelve separate, interleaved VMs with boundaries acknowledged after the
first and twelfth Git. It covers request decode, passthrough work and reply
construction, with logging after the timed handler. Host and guest
columns measure inclusive portions of the same kind of request.

| Request group | First calls / guest ms | Following eleven calls / guest ms | All calls / guest ms | All host handler ms |
| --- | ---: | ---: | ---: | ---: |
| Immutable tool READ | 764 / 11.06 | 0 / 0.00 | 764 / 11.06 | 1.30 |
| Ordinary-root LOOKUP | 68 / 1.41 | 748 / 12.74 | 816 / 14.15 | 11.84 |
| Of which root lookup of `git-metadata` | 28 / 0.59 | 308 / 5.72 | 336 / 6.31 | 5.38 |
| Remaining ordinary-root LOOKUP | 40 / 0.82 | 440 / 7.04 | 480 / 7.84 | 6.49 |

The Git executable accounted for 581 reads and 8.51 ms of guest request
time, the musl loader for 147 and 2.10 ms, PCRE2 for 18 and 0.25 ms, and
zlib for 18 and 0.25 ms. Each request touched one distinct 4 KiB page. Two
of the four formal arms opened and privately mapped the same four tool
files before READY. Touching just these 764 pages reduced the measured
first-add tool reads from 764 to zero and saved a paired 9.74 ms on the
first add (8.89 to 10.71). The mapping-only arm retained all 764 reads.
The following eleven saw zero tool reads in both arms. Their paired time
difference was -1.27 ms (-4.58 to 0.03). Preloading moves page acquisition
before the measured Git interval.

A separate 18-block Criterion cohort used fresh private root copies whose
names were fixed for each VM's lifetime. All three arms ran the same
diagnostic binary with request tracing disabled during timing. The control
served normal zero-TTL root entries. One arm granted 60 seconds of entry
validity only for the covered `/git-metadata` name. The other granted entry
validity for all names on the private root, including misses. The repository,
tool, data and attribute-cache policies were identical across all three.
The table reports paired savings relative to zero TTL.

| Static-fixture experiment | Root LOOKUP first / following eleven | First saved ms | Following eleven saved ms | Total saved ms (95% interval) |
| --- | ---: | ---: | ---: | ---: |
| Cache only the covered mountpoint | 40 / 440 | 0.65 | 5.76 | 7.19 (0.42 to 10.62) |
| Cache every ordinary-root name | 5 / 0 | 1.32 | 13.30 | 15.27 (8.70 to 19.46) |

Caching just the covered name eliminated all 336 mountpoint checks.
The first-add tool READ count remained 764 in both experiments. The
ordinary live mount needs to observe host replacement and removal on the
next walk. These static-fixture arms quantify the cost of those lookups
under an additional immutability assumption available only to the experiment.
A separate protocol trace confirmed that only ordinary-root LOOKUP counts
changed across these three arms. Root GETATTR stayed at zero in both phases.

A further 18 fresh-VM blocks interleaved the prior byte-for-byte WAL probe,
the split WAL probe and split Linux ext4. The original probe's paired gap
to ext4 was 57.98 ms (55.66 to 66.46). The split probe's was 60.57 ms
(57.62 to 67.27), comprising paired phase gaps of 12.20 ms for the first
add and 48.26 ms for the following eleven. The paired split-minus-original
probe difference was 2.30 ms (-4.13 to 6.95). The magnitude varies across
cohorts. The following eleven accounted for a median 79.1% of the gap in
the 24-block primary cohort. No tool page was read during those eleven adds.

Every WAL run checked the unpublished cursor before checkpoint, then
verified 48 frames (10,672 bytes), twelve indexed blob IDs and no remaining
lock. The 25 primary and 19 probe-check ext4 disks, including warmups,
passed index, repository and worktree audits. The frozen binaries, probe,
page offsets, raw guest/host traces, per-block times and bootstrap summaries
are in `benchmark/.data/arm64-first-add.7yuZMm/`. The main outputs are
`phases.csv`, `requests.csv`, `controls.csv`, `protocol-counts.json` and
`probe-check/summary.json`.

### Batching inode page-cache reads on aarch64 mmap faults

The guest already maps up to 16 nearby pages when a file read faults. Its
ordinary inode-backed mmap path fetched each missing page separately.
The change lets that path submit adjacent misses as a single page-cache
read, as the fixed-EOF immutable backing already did. A populated page,
the existing mapping window and the end of the VMO bound each run. If a
neighbor fails, the guest resolves the requested page independently.

The M4 ran 24 fresh-VM Criterion blocks with one vCPU and 256 MiB per VM.
Each permutation of the previous WAL kernel, candidate WAL kernel and Linux
ext4 occurred four times. All three used the previous experiment's split
probe, Git binaries, timestamps and worktree. The kernel build receipts
differ on one source input, `vm_mapping.rs`. Profiling and fault injection
used separate VMs. Positive savings below are the median of within-block
differences. Intervals use 30,000 bootstrap resamples of whole blocks.

| Median ms | Previous WAL | Batched WAL | Linux ext4 | Paired WAL savings (95% interval) | Paired batched WAL minus ext4 |
| --- | ---: | ---: | ---: | ---: | ---: |
| First single-file add | 15.93 | 8.33 | 5.21 | 7.63 (7.28–7.87) | 3.07 |
| Following eleven adds | 49.05 | 47.68 | 8.06 | 1.76 (0.91–2.19) | 39.54 |
| All twelve adds | 65.23 | 56.00 | 13.27 | 9.53 (8.35–9.92) | 42.58 |
| Ready through host stage verification | 92.32 | 84.01 | 44.59 | 8.90 (8.26–9.76) | 38.72 |

The previous kernel's paired Git gap to ext4 was 52.04 ms in this cohort.
The first add's tool READ count fell from 764 to 61. The Git executable
went from 581 to 40, musl from 147 to 13, PCRE2 and zlib each from 18 to 4.
Both kernels requested 3,129,344 tool bytes and received 3,123,576. The
following eleven adds fetched zero tool pages in either arm. Their reads
of `multi-pack-index` and the pack's `.idx` file each fell from 88 to 11.
A protocol trace matched file offsets and returned bytes at page granularity
on every mount. All non-READ opcode counts matched, including the 816
ordinary-root LOOKUPs and the 336 mountpoint checks.

Host Git verified all twelve blob IDs and the absence of the index lock.
Each WAL sample published 48 frames (10,672 bytes) at checkpoint and the
cursor stayed zero until then. All 25 ext4 disks, including the warmup,
passed the repository and worktree audits. Separate aarch64 probes checked
COW, shared reads, a nonzero mapping offset, zero-fill in the short final
page, host writes across reopen, and immediate visibility of mountpoint
replacement, removal and root permission changes. A test server returned
EIO for reads covering page zero of an otherwise readable file. Reading
page seven then succeeded on the candidate and faulted on the previous
kernel. Reading page zero still faulted on both.

Raw samples, release-build identities, read counts and byte ranges, the
fault-injection probe and replay checks are in
`benchmark/.data/arm64-fault-batch.HXvEEM/`. The main outputs are
`summary.json`, `samples.csv`, `wire.json`, `checked-io.json` and
`check/contract.log`.

### Synchronous revalidation of covered ordinary-root directories on macOS arm64

The native guest reuses a cached mountpoint dentry after the ordinary root
confirms its binding. The host pins the directory and checks its device and
inode with a root-relative, no-follow `fstatat`. A match requires one
request with an empty success reply and acquires no FUSE lookup reference.
A miss takes the existing full lookup path. The guest checks search permission
on the parent before crossing the mount.

The previous fault-batching candidate served as the frozen baseline. The
experiment repeated the same twelve single-file adds on the two WAL arms and
Linux ext4. Each of the six arm orders ran four times, after a warmup block.
Request counts came from separate traced runs.

| Milliseconds | Previous WAL | Mountpoint check | Linux ext4 | Paired saving (95% bootstrap CI) | Paired gap to ext4 |
|---|---:|---:|---:|---:|---:|
| First add | 8.43 | 8.12 | 5.33 | 0.44 (0.11–0.51) | 2.71 |
| Following eleven adds | 48.47 | 42.22 | 8.02 | 5.88 (5.41–7.15) | 34.27 |
| Twelve adds in guest | 57.00 | 50.31 | 13.35 | 6.50 (5.85–7.64) | 36.67 |
| Ready through host stage verification | 84.59 | 77.41 | 44.29 | 6.92 (5.70–7.92) | 33.39 |

The tail gap on the frozen baseline was 40.25 ms in these blocks and
39.54 ms in the preceding experiment. Across all twelve adds the ordinary
root served 240 full LOOKUPs and 576 identity checks, versus 816 full
LOOKUPs previously. Of the 576 checks, 336 were for `/git-metadata` (28
first, 308 tail). The measured saving covers all affected mountpoints.
The number of root name-validation round trips stayed at 816.

In a separate live VM the host replaced and removed the covered directory
between guest accesses and changed root search permissions. Both kernels
passed. Host tests also replaced the name with a symlink to the pinned
directory and verified that checks released with FORGET could no longer
succeed. Both WAL arms replayed 48 frames (10,672 bytes) per sample and
produced the expected twelve staged blob IDs. All 25 ext4 disks passed the
repository and worktree audits. The raw block samples, counters, build
identities and visibility log are in
`benchmark/.data/arm64-mount-dentry.EoT9Ax/`.

### Git status and worktree grep on Apple Silicon

The clean packed repository from the single-file add experiment contains
1,024 tracked files of 23 bytes each. Both guests ran the same aarch64 Git
with explicit git-dir and work-tree, one vCPU and 256 MiB. pVisor mounted
the frozen baseline at /stage with checkpoint WAL, used immutable tool
mounts and gave each VM a fresh private copy of the Git metadata. The Linux
guest ran from its own ext4 disk clone. Each status reported porcelain v1
with all untracked files enabled. Fixed-string grep searched the worktree
for `arm64 WAL fixture` with `-l -F` and checked every output name in order.

Twelve paired blocks followed a discarded warmup block. Each environment
ran its command four times. First is the first invocation in a fresh VM.
Warm is the within-VM median of calls two through four. The table gives
medians across the twelve environments, in milliseconds from spawning Git
through collecting its output. It excludes VM startup, mounting the
baseline, checkpoint and teardown. The host filesystem cache was retained.
All commands passed the output checks; WAL cursors stayed zero. Status
with normal optional locking could refresh its private index; its staged
modes and object IDs were checked against the original after VM exit.

| Workload | pVisor first | ext4 first | pVisor warm | ext4 warm | Paired warm gap (95% bootstrap CI) |
|---|---:|---:|---:|---:|---:|
| status, private index refresh allowed | 287.78 | 38.64 | 10.99 | 2.25 | 8.75 (8.52–8.80) |
| status, --no-optional-locks | 282.56 | 37.42 | 259.47 | 7.98 | 251.29 (250.32–252.34) |
| grep -l -F, worktree | 268.14 | 34.00 | 248.84 | 5.13 | 243.62 (241.75–245.41) |

In separate protocol traces each first command issued 1,024 worktree
OPEN/READ/RELEASE triplets. With index refresh allowed subsequent status
calls issued zero of all three. Warm grep and no-optional-locks status
issued 1,024 OPENs, zero READs and 1,024 RELEASEs per invocation, with
zero worktree LOOKUPs or GETATTRs. The four-call grep trace accounted for
899.6 ms inclusive OPEN handler time across 4,096 calls, 87.8 ms for
RELEASE and 7.3 ms for the 1,024 READs. Traced handler timings include
instrumentation and are independent of the table.

The previous guest delivered SIGILL for fixed-string grep. The new guest
enables EL0 access to CTR_EL0 and user cache maintenance by virtual
address during aarch64 boot. The standalone arm_cache_maintenance probe
exited with status 132 on the old guest and passed on the new guest.
The fixed-string comparison above used the original pattern on both arms.
The old guest failed before producing validated output and has no fixed-string
performance result. The benchmark directory is
`benchmark/.data/arm64-git-read.95pRQE/`; formal.csv, summary.json,
worktree-counts.json and identities.json contain the samples and provenance.

### Resident WAL baseline reads on Apple Silicon

The benchmark reused the previous clean repository, Git, grep pattern, status
options, Linux kernel and ext4 images. Each fresh VM ran its command four
times. Each of twelve measured blocks included the previous release binary,
the previous guest kernel with the same frozen baseline attachment used by
the candidate, the candidate, and Linux/ext4. The four-arm order was balanced
for each command. One warmup block was excluded. First is the median time
of the first invocation across VMs. Warm is the median of the within-VM
medians of calls two through four. The two difference columns report medians
of within-block differences, with paired bootstrap 95% intervals. All times
in this table are milliseconds and exclude VM preparation and teardown.

| Workload | Previous binary | Matched old guest | Candidate | Linux/ext4 | Matched old guest − candidate | Candidate − ext4 |
|---|---:|---:|---:|---:|---:|---:|
| grep -l -F, first | 271.59 | 280.70 | 270.64 | 32.82 | 2.89 (−0.12–13.96) | 238.58 (235.15–242.76) |
| grep -l -F, warm | 291.64 | 280.69 | 7.24 | 5.07 | 273.26 (243.75–312.42) | 2.17 (1.92–2.29) |
| --no-optional-locks status, first | 292.02 | 289.46 | 284.10 | 37.90 | 5.00 (−10.60–27.19) | 244.81 (243.13–254.12) |
| --no-optional-locks status, warm | 311.15 | 273.21 | 15.98 | 7.77 | 256.97 (246.57–459.84) | 8.06 (7.91–8.30) |

Separate diagnostic runs instrumented 3,072 warm OPEN handlers per command
on the original ordinary read-only baseline. The figures below are arithmetic
means in microseconds. Path preparation includes retrieving the inode and
constructing its volfs path. The syscall interval surrounds opening that path
and freeing the path temporary. Other OPEN work includes parsing flags and
registering the returned file handle. Reply time covers response encoding.
These spans stop at the server reply, before virtqueue publication.

| Mean host OPEN time (µs) | Path preparation | Open via /.vol/dev/ino | Other OPEN work | Reply | Total |
|---|---:|---:|---:|---:|---:|
| grep | 0.47 | 221.98 | 0.26 | 0.10 | 222.81 |
| status | 0.45 | 210.02 | 0.23 | 0.09 | 210.79 |

All arms checked Git output. For each command, the candidate and matched
control sent 1,024 worktree OPENs, READs and RELEASEs on the first invocation.
The matched control continued to send 1,024 OPEN/RELEASE pairs per warm
invocation. The candidate sent zero worktree OPENs, READs and RELEASEs on
all three warm invocations. Read-only Git trials left the WAL cursor at zero.

The eligibility test uses the inode's resident baseline-page mask, a
successful host OPEN, the current filesystem UID/GID and the negotiated
immutable passthrough capability. The guest permission check still runs on
each open. A second process with matching credentials opened locally.
Changing GID and then UID each required a new host OPEN. The guest denied
access to a warmed mode-0600 file after dropping privileges and the host
denied two attempts to open a host-write-only baseline for reading.
A partial cache and a nonblocking open took the host path. An ordinary
read-only attachment with the new guest kept sending OPENs. A held resident
descriptor observed truncation, writes and zero-extension. Private-map COW
left the file unchanged. File fsync left the cursor unpublished, and syncfs
published three records (196 bytes) which replayed to the expected file.
The separate twelve-add checkpoint test verified all twelve staged blob IDs,
48 records (10,672 bytes), and absence of a leftover index lock.

Raw samples, handler timings and request counts are in
`benchmark/.data/arm64-wal-open.skiwer/`, including `samples.csv`,
`summary.json`, `open-times.json`, `counts.json` and `probe/`.

### Attributing Git performance to the WAL workspace on aarch64

On the same M4, a four-way comparison varied guest kernel (before or after
resident read-only open reuse) and WAL enrollment independently. The host
binary for each guest used the same frozen read-only backing, immutable
tools, private repository metadata and 1,024-file fixture. Disabling WAL
enrollment left the worktree on ordinary immutable virtio-fs. Each of 12
balanced blocks after warmup ran all four arms. Each fresh VM ran one Git
command four times. Warm times are the medians of calls two through four in
each VM, then the medians across blocks. All Git results matched the fixture.

| Warm guest time (ms) | Prior guest, WAL off | Prior guest, WAL on | Current guest, WAL off | Current guest, WAL on |
|---|---:|---:|---:|---:|
| Worktree grep | 391.63 | 330.41 | 351.46 | 7.27 |
| Status with optional locks disabled | 328.84 | 316.85 | 327.61 | 15.93 |

Enrolling the current guest saved a within-block median of 344.15 ms for
grep (95% bootstrap interval 305.04–396.82) and 311.61 ms for status
(260.11–352.47). Holding WAL enabled and changing only the guest saved
323.20 ms (262.47–412.10) and 301.33 ms (247.74–339.05), respectively.
Enrollment on the previous guest had a smaller, uncertain warm effect
of 27.55 ms (−42.00 to 115.58) and 2.57 ms (−11.63 to 53.87).
The paired medians use 20,000 bootstrap resamples of complete blocks.

On separate traced runs, all three profiled arms sent 1,024 worktree
OPEN/READ/RELEASE triplets on the first command. All three had zero
worktree READs on each warm call. The prior enrolled guest and current
unenrolled guest still sent 1,024 OPEN/RELEASE pairs. The current enrolled
guest sent zero. The WAL cursor stayed at zero in every read trial.
The local open depends on immutable backing, resident pages and permission
checks. The result measures that optimization in its present implementation.

For twelve sequential single-file adds, each measured block used the current
guest in three fresh VMs. All six orders occurred twice after a discarded
warmup. Ordinary virtio-fs wrote an alternate index in a private writable
copy of the worktree. Both WAL arms used a frozen copy and replayed into a
sparse stage after exit. One published its cursor after each frame and one
at the exit checkpoint. All staged modes and object IDs matched the oracle,
all index locks were gone, and each WAL replay consumed 48 frames (10,672
bytes). Before exit the immediate cursor was 10,672 and the checkpoint
cursor was zero. The host clock includes replay where applicable and the
host Git check. Fixture copying and the subsequent full tree audit are
outside the clock.

| Median ms per 12 adds | Ordinary writable virtio-fs | Immediate WAL | Checkpoint WAL | Paired saving, ordinary minus checkpoint (95% interval) |
|---|---:|---:|---:|---:|
| Guest Git commands | 74.84 | 52.89 | 54.24 | 19.96 (17.45 to 22.13) |
| Ready to host verification | 91.71 | 81.32 | 83.38 | 8.02 (3.65 to 10.99) |
| Launch to host verification | 112.18 | 139.15 | 144.75 | −30.86 (−35.08 to −27.51) |
| Launch to ready | 20.85 | 59.37 | 61.36 | −40.17 (−41.54 to −38.72) |
| Exit to host verification | 12.72 | 24.46 | 25.11 | −12.54 (−13.94 to −10.84) |

Checkpoint took a paired 2.16 ms longer than immediate publication in
guest Git time (0.36–5.41), and 6.07 ms longer from launch to verification
(0.40–9.96) in this cohort. The ordinary-versus-WAL comparison includes
metadata import, guest-local filesystem operations and read caching, as
well as the different write paths. It cannot isolate the cost of appending
a frame. The test measures materialization and validation of an index with
`core.fsync=none`; it does not measure crash durability or a merge back
into a live worktree.

Local samples, per-call protocol counts and paired intervals are under
`benchmark/.data/arm64-wal-attribution.5YyJOm/` in `read.csv`, `add.csv`,
`counts.json`, `read-summary.json` and `add-summary.json`.

### Cold WAL admission on Apple Silicon

On the M4 the original macOS passthrough did not offer FUSE READDIRPLUS.
Before guest ready, the WAL importer opened, read and released the root
directory twelve times, then issued one LOOKUP for each of 1,024 files.
The retained host change offers READDIRPLUS on immutable physical
attachments when the guest requests it. A separate protocol trace recorded
one OPENDIR, four READDIRPLUS requests (including EOF), one RELEASEDIR
and zero worktree LOOKUPs before ready. Both paths read file contents on
demand. Twelve worktree READs occurred during the twelve adds.

A separate diagnostic guest timed `WalStage::load` with its monotonic
clock. Ten fresh paired runs followed one discarded warmup pair. Both
arms used the same diagnostic binary and immutable backing. One selected
the original enumeration-plus-lookup branch, the other used negotiated
READDIRPLUS. The importer copied its counters into unused header padding
in the diagnostic window after timing stopped. These probes left the
checkpoint cursor and records intact. The RPC clocks include guest request
submission, transport, host handling and guest-side reply decoding.

| Within guest mount, median ms | Individual lookup | Bulk import |
|---|---:|---:|
| Whole baseline import | 40.848 | 21.978 |
| Plain directory enumeration and name sorting | 4.685 | — |
| All per-name LOOKUP calls | 35.317 | — |
| All READDIRPLUS calls | — | 20.948 |
| Construct and cache guest inodes from replies | 0.324 | 0.289 |
| Other child scanning work | 0.145 | 0.204 |
| Tree admission, maps and WAL writer setup outside child scanning | 0.473 | 0.551 |

Detailed mount clocks are in `phases/times.csv`. Each row above is a
separate median and the diagnostic samples are independent of the Git
timing blocks below.

The final Criterion comparison ran all three arms in each of 18 measured
blocks, cycling through all six arm orders, on one vCPU and 256 MiB. Each
VM used a fresh copy of the same 1,024-file workspace and private Git
metadata with the same Git, libraries and alternate index. The ordinary
arm used the final host binary with writable virtio-fs. The two WAL arms
used the same guest kernel and exit checkpoint. Trace logging and protocol
profiling were off. Every index matched the twelve expected paths, modes
and object IDs. No lock remained. All WAL cursors were zero before exit.
Each sparse stage replayed exactly 48 frames and 10,672 bytes. The launch
clock excludes input cloning, includes replay and the host Git index check,
and stops before auditing the original fixture.

| Median ms per 12 single-file adds | Ordinary virtio-fs | Previous WAL | Retained WAL | Retained minus ordinary, paired ms (95% interval) |
|---|---:|---:|---:|---:|
| Launch to guest ready | 19.88 | 60.03 | 45.08 | +22.47 (+20.92 to +25.20) |
| Guest Git commands | 77.87 | 51.94 | 53.99 | −22.24 (−28.57 to −19.91) |
| Ready through host verification | 93.87 | 78.18 | 81.99 | −11.30 (−16.49 to −7.23) |
| Guest exit through host verification | 11.30 | 22.54 | 23.46 | +11.84 (+11.29 to +13.50) |
| Launch through host verification | 113.50 | 140.11 | 126.59 | +11.41 (+5.04 to +17.08) |

The previous WAL arm reproduced a paired 39.65 ms startup gap
(36.23–41.65). Bulk admission saved a paired 16.48 ms to ready
(13.42–19.74) and 14.44 ms to host verification (6.65–20.85).
Intervals use 20,000 bootstrap resamples of complete blocks. The stage
validates supported types, single-link regular files, names and the tree
bound at mount. Sorted breadth-first traversal assigns the object IDs also
derived by the receiver. A fully demand-loaded namespace would need an
equivalent source of admission and identity before mutations.

On the retained path, a separate nested-tree probe held both file
descriptors across a cross-directory replacement and unlink. Both reported
zero links and replay produced the expected tree (two records, 172 bytes).
Hard-linked and symlinked baselines failed before ready with an empty log.
Credential changes, denied opens, private mappings and checkpoint publication
also passed the resident-open probe (three records, 196 bytes).

An earlier 20-block experiment tested constructing each guest regular-file
inode on first use. It kept the validated FUSE entry and its lookup
reference, served directory enumeration from the admitted metadata, and
transferred the reference when resolving the inode. Holding the host and
attachment fixed, this made startup 1.14 ms longer (−1.06 to +3.05),
guest Git 1.55 ms longer (+0.50 to +3.23), and launch through verification
2.67 ms longer (−0.70 to +7.81). The deferred-inode prototype and a separate
immutable-directory pathname optimization were dropped. These comparisons
isolate inode construction after admission; host metadata discovery still
visited every file in that experiment.

The local arms, Criterion samples, paired effects and independent traces
are in `benchmark/.data/arm64-wal-cold.6DNVGF/`. The final comparison is
in `retained/`.

## zlib incremental build and full stage publication on local arm64 HVF

Each fresh one-vCPU, 256 MiB VM scanned the zlib 1.3.1 release tree, changed the version error string in `zutil.c`, created `SESSION-NOTES.txt`, deleted `FAQ` and ran GNU Make 4.4.1 with GCC 14.2.0 and binutils 2.44. The upstream `Makefile.in` rebuilt exactly `zutil.o` and updated `libz.a` in the workspace on every run. Initial builds and input cloning were outside the clock. The three committed fixtures contained 0, 512 or 2,048 additional unmodified 1 KiB documentation files. Each fixture kept its own packed `.git` inside the measured share. The guest read every regular file outside `.git`, including the existing build products. Both arms used the same frozen VM, tool shares and prebuilt inputs; host page caches were not flushed.

Checkpoint schedules split the same four actions (edit, create, delete, build) after action 4, after 2 and 4, or after every action. The guest called `syncfs` and waited for the host at each barrier. Ordinary virtio-fs exposed its writable private tree directly. The checkpoint receiver published a fresh complete stage from the frozen baseline for every WAL barrier. The timed host oracle ran once at the final checkpoint, checking every path, type, file content hash and executable bit, including unchanged Git metadata and ignored build products. The five expected file differences were the three requested source-tree operations and the two changed build outputs. Build hashes came from a separate ordinary guest run that also checked the archive member against the object and the new string in the ELF object. The WAL input remained unchanged after every run. This measures host visibility and Git-level diff, excluding crash durability, ownership, xattrs, timestamps and VM teardown.

One warmup block preceded ten measured Criterion blocks. Each block shuffled the five conditions and alternated arm order across blocks. Medians are milliseconds per complete workflow. Individual block times varied substantially on this local host. All ten measured blocks are included. The last column is the median of ten within-block differences with a 95% paired percentile bootstrap interval.

| Baseline entries, including directories and Git metadata | Checkpoints | Ordinary launch to verified | WAL launch to verified | WAL host publication, cumulative | WAL minus ordinary (95% interval) |
|---:|---:|---:|---:|---:|---:|
| 329 | 1 | 422.1 | 662.5 | 282.1 | +237.7 (+214.3 to +322.3) |
| 850 | 1 | 679.2 | 1,257.4 | 620.8 | +571.5 (+401.1 to +712.7) |
| 2,410 | 1 | 2,147.7 | 3,789.9 | 2,080.1 | +1,329.9 (+984.2 to +2,439.2) |
| 850 | 2 | 788.5 | 2,410.9 | 1,579.7 | +1,541.2 (+928.5 to +2,243.0) |
| 850 | 4 | 856.7 | 3,693.3 | 2,956.8 | +2,518.3 (+1,772.9 to +2,931.6) |

With one checkpoint, the paired arms spent the following time in each phase. Each cell shows ordinary / WAL, in milliseconds.

| Baseline entries | Launch to ready | Guest scan | Guest edit, create and delete | Guest incremental build | Guest syncfs | Final host full-tree verification |
|---:|---:|---:|---:|---:|---:|---:|
| 329 | 31.78 / 61.10 | 225.85 / 160.80 | 2.20 / 0.17 | 129.87 / 86.45 | 0.03 / 0.36 | 31.80 / 64.95 |
| 850 | 29.69 / 71.65 | 479.07 / 383.22 | 2.77 / 0.14 | 115.98 / 85.60 | 0.04 / 0.29 | 55.81 / 146.60 |
| 2410 | 31.31 / 130.51 | 1773.31 / 1096.07 | 2.97 / 0.19 | 137.51 / 92.22 | 0.03 / 0.30 | 188.58 / 352.29 |

All final WAL windows held 124 frames and 526,849 bytes. Across 1, 2 and 4 checkpoints the receivers consumed a cumulative 526,849, 534,342 and 549,215 bytes respectively. These counts include intermediate compiler and archiver writes. The guest imported the namespace at mount and read clean data on demand. The host receiver enumerated the frozen baseline, copied every regular file into a new stage and replayed from byte zero on each checkpoint. Final verification made a separate full-tree pass on both arms.

Three independent diagnostic runs per condition timed `Stage::create` and `apply_prefix` inside the receiver. Values below are medians of the per-run cumulative phase clocks, in milliseconds. They exclude process startup and the final publication rename.

| Entries | Checkpoints | Rebuild baseline stage | Replay cumulative prefix |
|---:|---:|---:|---:|
| 329 | 1 | 329.3 | 9.7 |
| 2,410 | 1 | 2,832.8 | 12.2 |
| 850 | 4 | 4,156.3 | 17.2 |

The observed guest log volume stayed fixed across these repository sizes. Full host stage construction scaled with both entry count and checkpoint count. This result applies to the prototype’s full receiver on local APFS. Ordinary virtio-fs makes guest writes visible before the barrier and provides a different publication contract. The repository-size series also increases total bytes; it cannot price per-entry and per-byte costs independently.

The local bundle `benchmark/.data/arm64-wal-workflow.djx0zF/` contains `identity.json`, `samples.csv`, `trials.jsonl`, `summary.json`, `diag.json`, guest and host runners, Criterion data and per-VM build logs. The selected VM and receiver are the frozen binaries in `benchmark/.data/arm64-wal-cold.6DNVGF/`.

### Guest completion at the final syncfs return

A separate local arm64 HVF cohort used the same frozen VM, tools, committed zlib fixtures and build oracle. After guest readiness, a guest monotonic clock covered the entire scan, fixed edits, incremental build and all explicit checkpoints. It stopped immediately after the final successful `syncfs` return. The guest advanced directly after intermediate checkpoints. The host materialized and verified the final tree after the guest reported its time. Each ordinary or WAL trial still rebuilt exactly one object and updated the archive. The final WAL cursor and record count matched the previous cohort in every trial.

Each of ten measured blocks ran all five conditions, with shuffled condition order and arm order balanced across blocks. The arm columns are medians of guest elapsed milliseconds. The last column is the median percentage reduction within matched pairs, with a 95% paired percentile bootstrap interval.

| Baseline entries | Guest checkpoints | Ordinary virtio-fs | WAL | Paired time saved |
|---:|---:|---:|---:|---:|
| 329 | 1 | 229.3 | 166.2 | 28.1% (26.8% to 30.9%) |
| 850 | 1 | 497.2 | 356.8 | 28.2% (20.4% to 33.9%) |
| 2,410 | 1 | 1214.9 | 895.2 | 29.1% (25.9% to 34.5%) |
| 850 | 2 | 483.8 | 353.3 | 27.0% (22.2% to 29.9%) |
| 850 | 4 | 494.4 | 353.8 | 28.0% (26.9% to 30.5%) |

This clock starts in an already mounted guest and measures when the application can proceed. The cold mount, any concurrent host-side consumer load, and final host stage visibility are outside this comparison. Raw guest timings, logs, protocol sources and analysis are in `benchmark/.data/arm64-guest-clock.U6QPOk/`.

### Journaled Linux ext4 on the same guest-completion clock

On the local M4, ten measured Criterion blocks interleaved all three arms after one warmup block. Each block shuffled the five conditions and rotated the arm order. Every trial booted a fresh one-vCPU, 256 MiB VM. The Linux arm used Fedora kernel 7.0.9-205.fc44.aarch64 with vfkit, a private ext4 tool disk and a private journaled ext4 workspace on virtio-blk. Both pVisor arms reused the previous VM and immutable tool shares. The three arms ran the identical aarch64 workload binary, zlib fixtures, Make, GCC, musl and binutils. The guest clock started after mount and readiness, immediately before the scan, and stopped at the final successful `syncfs` return. Intermediate checkpoints continued immediately. The guest page caches were fresh; host caches were not flushed. Linux syncfs synchronized the journaled workspace, while the WAL checkpoint published its guest log into the shared window. Actual host stage construction and verification followed the clock.

For every Linux trial the host extracted the whole unmounted workspace from its disk image with debugfs and checked directory membership, regular file hashes and executable bits against the same full-tree oracle used for the two pVisor arms. The unchanged Git database, edited sources and rebuilt object/archive were included. Each trial compiled one translation unit and rebuilt the archive. The comparison covers the entire kernel, storage and tool-loading paths.

Arm columns are medians in milliseconds. Differences and 95% percentile bootstrap intervals use within-block WAL minus Linux ext4 guest elapsed times.

| Baseline entries | Checkpoints | Linux ext4 | pVisor WAL | pVisor ordinary virtio-fs | WAL minus ext4, ms (95% interval) |
|---:|---:|---:|---:|---:|---:|
| 329 | 1 | 299.0 | 195.3 | 271.4 | -98.5 (-127.6 to -87.6) |
| 850 | 1 | 346.9 | 380.6 | 593.0 | +37.3 (+7.3 to +59.7) |
| 2,410 | 1 | 497.2 | 965.9 | 1445.1 | +465.2 (+407.8 to +495.5) |
| 850 | 2 | 346.5 | 386.6 | 589.6 | +35.1 (+0.9 to +68.0) |
| 850 | 4 | 341.3 | 385.6 | 592.8 | +41.5 (+33.0 to +62.3) |

Single-checkpoint phase medians, in milliseconds. Each entry shows Linux ext4 / pVisor WAL.

| Baseline entries | Scan | Incremental make |
|---:|---:|---:|
| 329 | 82.2 / 131.6 | 214.5 / 63.1 |
| 850 | 124.3 / 307.9 | 220.0 / 73.2 |
| 2,410 | 279.8 / 890.0 | 215.1 / 75.7 |

Local raw samples, manifests, runner sources, image recipes and per-trial logs are under `benchmark/.data/arm64-zlib-ext4.A4fpqQ/`.

### Demand-driven reads of the immutable WAL baseline on Apple Silicon

On the same M4, ten new paired blocks compared the previous WAL driver, the new immutable read path and journaled Linux ext4. Each fresh guest ran the zlib scan, fixed edits, incremental build and checkpoints on the guest clock described above. All 150 measured final trees passed the same membership, executable-bit and file-hash oracle. Each WAL run emitted 124 records in 526,849 bytes and retained the original baseline. Repository sizes include the Git database. The extra 512 and 2,048 regular files are 1 KiB fixture documents.

Arm columns give median milliseconds. Differences give median within-block differences and 95% paired bootstrap intervals.

| Entries | Checkpoints | Previous WAL | New WAL | Linux ext4 | New minus previous, ms | New minus ext4, ms |
|---:|---:|---:|---:|---:|---:|---:|
| 329 | 1 | 196.7 | 187.5 | 301.6 | +3.4 (-2.0 to +12.4) | -111.2 (-119.9 to -72.1) |
| 850 | 1 | 384.9 | 335.7 | 336.4 | -54.7 (-98.0 to -32.2) | -1.2 (-17.6 to +30.3) |
| 2,410 | 1 | 888.0 | 715.5 | 500.8 | -177.7 (-269.9 to -157.4) | +220.4 (+211.3 to +285.1) |
| 850 | 2 | 381.3 | 332.1 | 339.2 | -49.1 (-56.4 to -43.5) | -7.0 (-12.2 to +32.0) |
| 850 | 4 | 387.9 | 338.1 | 339.5 | -42.5 (-65.5 to -37.0) | -4.3 (-11.7 to +46.8) |

| Entries, one checkpoint | Previous WAL scan | New WAL scan | ext4 scan | Previous WAL build | New WAL build | ext4 build |
|---:|---:|---:|---:|---:|---:|---:|
| 329 | 132.8 | 125.2 | 83.9 | 63.2 | 62.1 | 216.2 |
| 850 | 313.0 | 260.9 | 121.6 | 73.9 | 74.5 | 214.0 |
| 2,410 | 818.9 | 639.6 | 281.9 | 69.8 | 75.3 | 215.5 |

The host records names and inode IDs during existing READDIRPLUS replies. Two consecutive matching opens in directory-name order trigger a window of up to 16 single-page regular files with up to four concurrent host readers. Speculative bytes remain host-private until a matching UID/GID requests that inode. The host opens each physical file and checks its identity, type and size. The guest installs only the requested file into its inode page cache. Live roots and writable shares do not negotiate this capability. Random access falls back to individual requests. The protocol reads a small eligible file at plain read-only open, even if the application subsequently closes it without reading.

In separate traced large scans, the previous WAL issued 2,317 OPEN, 2,442 READ and 2,317 RELEASE requests on the workspace. The new guest issued 2,155 whole-file requests and 162 OPEN, 287 READ and 162 RELEASE. The merged single-file operation alone produced the same request reduction. Its ten-block paired large-workflow difference against previous WAL was −24.8 ms (95% interval −59.9 to +43.2). Bounded parallel file preparation provided the additional mechanism in the final arm. The timing samples ran without request profiling.

- At 329 entries, VM launch to guest readiness was 49.5 ms on previous WAL and 47.4 ms on new WAL. The paired difference was +0.7 (-0.5 to +4.3) ms.
- At 850 entries, VM launch to guest readiness was 63.4 ms on previous WAL and 62.4 ms on new WAL. The paired difference was +0.8 (-6.6 to +4.6) ms.
- At 2,410 entries, VM launch to guest readiness was 110.0 ms on previous WAL and 111.0 ms on new WAL. The paired difference was -0.6 (-5.5 to +5.7) ms.

The host also tried an independently materialized read-only filesystem image. Creating the three HFS+ images took 6.5 to 16.3 seconds each and mounting took 3.2 to 6.2 seconds. A single large-tree probe through that image gave 784 ms versus 778 ms on the original backing. The measured WAL implementation uses the ordinary immutable directory and builds no image.

A separate byte oracle used 257 files with distinct contents and sizes of 0, 1, 127, 1,024, 4,095, 4,096 and 4,097 bytes. A guest verified every returned byte against a formula independent of its read path. Six paired repetitions followed one warmup. The open/close control requested no bytes. These small-workload medians use milliseconds.

| Guest operation | Previous WAL | New WAL |
|---|---:|---:|
| Read 257 in name order | 122.45 | 96.63 |
| Read 32 in permuted order | 16.19 | 15.75 |
| Open and close 257 in name order | 97.96 | 89.03 |

The credential and replay probe covered host-denied access, changes of guest UID/GID, flagged opens, partial page residency, private mappings, truncation, checkpoint visibility and final stage bytes. The local macOS pvisor-vm library suite passed 588 tests with three skipped. The negotiated read path was exercised on aarch64 macOS HVF.

Raw timings, traces, permission probe results, byte oracle, analysis and the frozen final driver are in `benchmark/.data/arm64-wal-readahead-final.NN8t4g/`. The fused-only comparison is in `benchmark/.data/arm64-immutable-open.bgLbsY/`.

### Returning a directory read-ahead batch to the guest page cache

On local M4 aarch64 HVF, the previous implementation read up to 16 small files with up to four host readers, then returned the data for one inode per guest request. The batch experiment uses the same host concurrency and directory window. A negotiated reply carries the demanded file first and complete, already-opened siblings with their inode IDs and byte lengths. Speculative siblings must come from the same enumerated page, have all three read mode bits, pass a real host open and match the opener’s UID/GID. The guest checks the complete frame before installation, checks each admitted inode’s current size and read permission, and populates only untouched baseline pages. The reply is copied from DMA memory to inode pages. The write log and checkpoint protocol are unchanged.

For attribution a separate build of the previous implementation recorded guest device submission through synchronous wait return. The host recorded monotonic spans for every workspace file request and physical open/read during the scan. An independent scanner verified 2,317 files and 6,739,652 bytes. The six fresh diagnostic VMs followed one warmup. The following arithmetic means form an exclusive wall-clock partition. The previously published 639.6 ms median was measured in a different, uninstrumented cohort.

| Component of the previous scan | Wall time, ms |
|---|---:|
| Host opening files, including inode resolution, with no read in progress | 381.3 |
| Host reading file data, with no open in progress | 55.3 |
| Overlapping host opens and reads on different workers | 101.0 |
| Remaining host file-request handler time | 6.3 |
| Remaining guest submission-to-return time, including transport and scheduling | 45.2 |
| Rest of the guest scan outside these requests | 16.4 |
| Whole diagnostic scan | 605.6 |

The six VMs averaged 589.2 ms from request submission to return, including 544.0 ms in host handlers. Summing native open spans across threads would give 1433.1 ms and double-count concurrency. The host read spans include the ordinary path’s copy into the FUSE reply. The residual request bucket spans both sides of the VM boundary.

For the performance comparison twelve randomized paired blocks followed one warmup. Each of the six arm orders occurred twice. The three arms had one vCPU, 256 MiB, the same large zlib fixture, one explicit checkpoint and the same guest workload. The guest elapsed clock stopped at final syncfs. Every final tree passed the complete host oracle and every WAL run produced 124 records and 526,849 bytes. Timings below are unprofiled arm medians in milliseconds. Intervals use a 20,000-resample paired percentile bootstrap.

| Metric | Previous WAL | Batch WAL | Linux ext4 | Batch minus previous (95% interval) | Batch minus ext4 (95% interval) |
|---|---:|---:|---:|---:|---:|
| First scan | 886.4 | 905.8 | 312.2 | +23.5 (-39.6 to +60.7) | +546.2 (+515.6 to +650.2) |
| Incremental build | 103.4 | 104.6 | 228.5 | -3.6 (-8.1 to +4.3) | -120.6 (-131.4 to -113.1) |
| Full guest workflow | 991.4 | 1011.0 | 546.8 | +26.5 (-47.7 to +79.3) | +413.1 (+386.6 to +538.5) |

Separate trace VMs recorded 2,155 single-file requests versus 216 batch requests. Both scans also issued 162 OPEN, 287 READ and 162 RELEASE requests. Workspace file requests fell from 2,766 to 827. In the additional scanner-only pairs, native opens fell from 2,354 to 2,317 and native reads from 2,479 to 2,442. Each scanned file still required a physical open.

The permission probe checked host refusal, changed opener credentials, partial page residency, mmap and truncate. A second probe dirtied one sibling, truncated and regrew another, renamed over an open inode and unlinked a neighboring file before scanning. It checked guest bytes and the old open handle, non-root refusal of a private file, zero published bytes before syncfs, then exact replayed stage contents. The macOS pvisor-vm library suite passed 591 tests with three skipped.

| Separate application control, six repetitions after warmup | Previous WAL, ms | Batch WAL, ms |
|---|---:|---:|
| Read and check every byte of 257 mixed-size files | 104.31 | 95.53 |
| Read and check 32 files in permuted order | 15.30 | 15.73 |
| Open and close 257 files | 92.95 | 89.50 |

Six additional alternating scanner-only pairs traced physical I/O in both implementations. These arithmetic means exclude the warmup pair. The second guest used the regular batch kernel, so only the previous guest exposed a synchronous-request counter.

| Diagnostic wall time, ms | Previous WAL | Batch WAL |
|---|---:|---:|
| Scan | 930.2 | 815.0 |
| Host request handlers | 836.1 | 762.3 |
| Host opens only | 664.1 | 600.6 |
| Host reads only | 54.5 | 53.8 |
| Overlapping opens and reads | 108.2 | 99.9 |

The batch variant missed the 425 ms scan target. Neither the paired first-scan nor full-workflow interval established an improvement. The local PR retains the previous single-file return path. The tested batch implementation is preserved in changes.patch and the frozen candidate binary.

Local binaries, source patch, reproduction instructions, timings, spans and checks are under `benchmark/.data/arm64-wal-page-batch.SoMbTb/`.

### Direct native file opens during the first large zlib scan

On the same M4, a single-threaded Rust probe scanned fresh private copies of the 2,410-entry fixture on macOS 27.0.1 APFS and in a fresh Fedora aarch64 VM (one vCPU, 256 MiB, journaled ext4 over virtio-blk). The APFS controls opened regular files by ordinary pathname or by the device and inode from directory enumeration, as used by the local passthrough backend. Each scanner descended in the same filename order, skipped `.git`, opened each file once, checked its identity and size with fstat, read its bytes, and closed it. Every pass matched the independent digest over filenames, lengths and contents for 2,317 files and 6,739,652 bytes. Each block used a fresh APFS directory clone for each macOS arm and a private disk clone for Linux. Host caches were left in place. Setup, VM boot and digest calculation were outside the clock.

After one warmup block, 12 balanced blocks covered all six arm orders twice. First-pass arm medians are milliseconds for the whole tree. Other time includes directory traversal, sorting, allocations, path construction and instrumentation. Each column is summarized independently.

| Direct scan | Open | Fstat | Read | Close | Other | Wall |
|---|---:|---:|---:|---:|---:|---:|
| macOS APFS by name | 659.2 | 2.0 | 160.1 | 18.0 | 28.8 | 872.2 |
| macOS APFS by inode | 658.6 | 1.8 | 157.0 | 17.1 | 27.7 | 867.5 |
| Linux ext4 by name | 11.5 | 4.3 | 99.8 | 4.9 | 14.9 | 135.3 |

For APFS by inode minus ext4, the paired median gap was 731.8 ms overall and 647.2 ms for open. The median within-block share explained by open was 89.1% (95% paired bootstrap interval 87.3% to 90.1%). Paired read and close differences were 57.7 and 12.1 ms. The macOS inode-minus-name difference for open was −1.0 ms (−10.8 to +28.6). An immediate second scan reduced median read time to 5.3 ms on both APFS by inode and ext4; open still took 722.1 and 6.9 ms, respectively.

The earlier WAL and ext4 guest scan medians differed by 357.7 ms. The direct open penalty has sufficient magnitude to account for that gap. This serial probe cannot assign an exact share to the parallel guest workload. Its earlier diagnostic trace measured 381.3 ms exclusively opening files plus 101.0 ms overlapping reads, with up to four host workers. The direct measurements include this computer's host file-access environment and do not isolate a cause inside APFS or macOS.

Probe source, input identities, per-pass logs, paired samples, analysis and reproduction commands are in `benchmark/.data/arm64-host-open.6cMD40/`.

### Ownership changes at a checkpoint on aarch64

On a local M4, the RNGK `ownership` probe changed an open baseline inode's
owner and group, linked it into a setgid directory, followed a symbolic link
for a group change, then removed the original name. An unprivileged child
successfully selected a supplementary group, received EPERM for two disallowed
changes, and created a file that inherited the directory's GID. The guest
checked its original 06755 file mode before chown and 0755 afterward.

Fsync on the stage directory left the published cursor at zero. Mount syncfs published 13
transactions in 934 bytes. The macOS receiver and an aarch64 Linux receiver
running as UID 65534 on ext4 independently replayed the same two windows.
The two regular files and the moved directory all had guest IDs 1101:2202, with
modes 02775 on the moved directory, 0755 on its linked baseline file and
0400 on the new file. Both receivers verified the contents and retained
native host ownership. APFS reported native directory mode 0775 in this
environment and preserved 02775 in the guest metadata xattr. Ext4 retained
02775 in both views.

The raw windows, session IDs, candidate trees and Linux replay log are in
`benchmark/.data/arm64-wal-ownership.zmtgdu_h/`. The fixture and handshake are documented in
[the WAL design](../filesystem/GUEST_WAL_DESIGN.md).

## Large-file WAL edits on a local aarch64 guest

A 256 MiB, one-vCPU RNGK VM on M4/macOS mounted a frozen APFS directory
through `VmBuilder::checkpoint_workspace`. Each size used a fresh VM and
a fully allocated regular file. The guest overwrote the aligned middle
4 KiB, read it back, called file fsync and waited for the observer. After
mount syncfs, an independent receiver replayed the window. Both the
original baseline and the entire stage were checked against SHA-256
oracles before and after publication. Every pre-checkpoint cursor was zero.

| Baseline | New guest cache pages | Baseline READ payload | Published WAL bytes | Host stage materialization, ms |
| --- | ---: | ---: | ---: | ---: |
| 1 MiB | 1 | 0 | 4161 | 11.06 |
| 100 MiB | 1 | 0 | 4161 | 10.91 |
| 1024 MiB | 1 | 0 | 4161 | 8.03 |

Page counts are the change in populated VMO slots across the write.
A separate diagnostic build counted bytes returned by the baseline FUSE
reader. A two-byte overwrite inside a cold page of the 100 MiB file
added one page, read 4096 bytes and published a 67-byte record.
The host column is one uninstrumented receiver invocation per size,
including process startup and private stage construction. Full-file hashing
ran after the timed invocation. These APFS observations do not
establish host copy cost on another filesystem.

The 100 MiB private mapping survived closing its only descriptor, a 2 MiB
scan under clean-page pressure, and subsequent writes. Its COW page kept
the private byte while a neighboring unmodified mapping observed the file
write. Truncate and re-extension returned zeros. A new 200 MiB sparse file
had the expected final three bytes. The host verified both complete files.
The budget probe dirtied 256 distinct pages with one byte per page. The
next page failed with ENOSPC. Rewriting an existing page succeeded, and
truncation released capacity for a high-offset write. Filling the session
log then rejected another full-page write without changing EOF. The host
replayed 507 records in 1,044,942 bytes and checked the complete file.

Guest phases are in [the tree probe](../filesystem/wal_tree_probe.rs).
Raw windows, kernel IDs, counters, hashes and receiver timings are in
`benchmark/.data/arm64-wal-sparse.6p9u39yl/`.

## Continuous writes across two checkpoints on local aarch64

A fresh M4/HVF RNGK VM with one vCPU and 256 MiB RAM used the implicit
checkpoint workspace. The guest created one file, wrote 4 MiB of distinct
16 KiB blocks, called file fsync and then mount syncfs. It reopened the file
with O_APPEND, continued to 320 MiB, and overwrote ten bytes across a block
boundary near its beginning. It reread and checked every block before the
second checkpoint. A supervisor holding the read-only log descriptor sampled
four boundaries and passed each published prefix to an independent receiver.

| Guest boundary | Physical log file, bytes | Published payload, bytes | Records replayed | Host stage output |
| --- | ---: | ---: | ---: | --- |
| 4 MiB written, file fsync complete | 4,149,326 | 0 | 0 | absent |
| First mount syncfs complete | 4,215,122 | 4,211,026 | 257 | 4 MiB |
| 320 MiB written and verified, file fsync complete | 336,863,249 | 4,211,026 | 257 | same 4 MiB |
| Second mount syncfs complete | 336,879,773 | 336,875,677 | 20,482 | 320 MiB |

Host hashes matched a separately generated oracle at all four boundaries.
The final SHA-256 was `8d67c1e05a366080b07ce9755cac9c8a2e1baa610da36a2e0fa2591b0e22fa67`.
The frozen baseline retained only its original file. A second probe repeatedly
overwrote one 4 KiB page after truncation and a sparse write, replaying 773
records in 2,147,673 bytes. The explicit fixed-window diagnostic still returned
ENOSPC at its original limits and replayed 507 records in 1,044,942 bytes.
This experiment measures capacity and checkpoint visibility. The append-only
backing retains overwritten history for the lifetime of the session.

The [guest probe](../filesystem/wal_tree_probe.rs) supplies the `stream` phase.
The samples, final published prefix, independent oracle and reproduction steps
are in `benchmark/.data/arm64-wal-stream.io522bpu/`.

### Apple Silicon rootfs upper and independent volumes

A native aarch64 guest mounted overlayfs over a frozen lower and an explicitly
attached WAL upper. The workload switched its root to that overlay before editing
files. A writable bind at `/work` and a read-only bind at `/ro` had separate
virtio-fs connections. The original launch root remained virtio-fs.

After the workload changed `/base`, created `/newdir/file`, and removed
`/control`, root `syncfs` published 20 records (1,710 bytes). Replaying the
prefix with `--rootfs-upper` produced exactly four entries: `.wh.control`,
`base`, `newdir`, and `newdir/file`. The changed contents and baseline bytes
matched the oracle. The write in `/work` reached the host volume. A write in
`/ro` failed and its host contents stayed intact. A separate aarch64 boot with
the replayed upper on the ordinary root overlay confirmed the deletion, file
contents, and fall-through to an untouched lower file.

A further check removed the last lower file in a directory, then tried to
remove the directory. The latter returned `EOPNOTSUPP`. This path requires
a persisted opaque directory marker and an atomic exchange. Docker and the
VM executor still select their ordinary root overlay. The test covered
filesystem checkpoint replay and a fresh VM boot; it did not exercise a
product launch with automatic rootfs WAL selection. Local probe sources and
results are in `benchmark/.data/arm64-root-wal.a00xyM/`.


## Rootfs directory checkpoints through the product launch paths

On Apple Silicon/HVF, both the Docker CLI and an SDK Session using a prepared
rootfs and private RAM selected the root WAL implicitly. The workloads checked
the kernel command line. Neither launcher configured a diagnostic WAL window.

| Check | Local aarch64 result |
| --- | --- |
| Remove the final lower file and its directory | Both guests completed `unlink` and `rmdir`. The host upper contained `.wh.deleted`. |
| Recreate a deleted directory | Both uppers contained `recreated/.wh..wh..opq` and `recreated/new`. Docker restart saw the new file and the old lower child stayed hidden. |
| Exchange a directory and regular file across parents | VM executor verified the child, file contents and both link counts after `renameat2(RENAME_EXCHANGE)`. |
| Materialize during execution | After explicit root `syncfs` the host read the executor upper while the guest was still running. The independent workspace upper held `volume-only`. The guest also checked that creating an excluded host-control path failed. |
| Finish and reopen the Docker stage | PID 1 published a file written after explicit sync. `pvisor start -a` reopened the populated upper through the ordinary overlay and read that file. |
| Separate Docker volumes | The rw bind received `outside`, the ro bind retained `frozen`, and neither bind's data appeared in the rootfs upper. |

The Docker upper had seven entries, including PID 1's `etc/hosts` and its parent.
The SDK upper also contained the supervisor's temporary mountpoint. The test
covered a Docker bind on macOS and the ordinary executor's independently staged
workspace. Docker's Linux-only `:stage` bind and Linux KVM were outside this run.
Local guest sources, host observations and upper listings are in
`benchmark/.data/arm64-root-stage.U7CYK2/`.
