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
