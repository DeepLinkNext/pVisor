# RNGK WAL stage engineering evidence

The rootfs results below cover admission, commit, restart and image reads.
Earlier experiments used different storage contracts and fixtures. The archived
record includes their source links, raw evidence locations and reproduction
commands at the revision that produced them.

- [Transport and Git index experiments](https://github.com/DeepLinkNext/pVisor/blob/8b9bc9491f9a7d7d8aff89f737be9f6051485818/benchmark/evidence/rngk-guest-wal.md#git-index-snapshot-handoff)
- [Independent WAL workspace on Apple Silicon](https://github.com/DeepLinkNext/pVisor/blob/8b9bc9491f9a7d7d8aff89f737be9f6051485818/benchmark/evidence/rngk-guest-wal.md#apple-silicon-guest-checkpoints)
- [Repository-size scaling and full stage verification](https://github.com/DeepLinkNext/pVisor/blob/8b9bc9491f9a7d7d8aff89f737be9f6051485818/benchmark/evidence/rngk-guest-wal.md#zlib-incremental-build-and-full-stage-publication-on-local-arm64-hvf)
- [Large and continuous file writes](https://github.com/DeepLinkNext/pVisor/blob/8b9bc9491f9a7d7d8aff89f737be9f6051485818/benchmark/evidence/rngk-guest-wal.md#large-file-wal-edits-on-a-local-aarch64-guest)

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

## First zlib scan with a pinned image directory on the WAL root

On Apple M4/HVF, four fresh 1-vCPU, 512-MiB guests per block scanned the same
2,410-entry zlib fixture under the same arm64 Docker image and RNGK. Each guest
read 2,317 files totaling 6,739,652 bytes, then made the same edits, rebuilt
one object and archive, and committed its changes. Host checks verified the
root stages or the replayed workspace. The scan timer starts after mounting.
The independent workspace used a frozen clone of the image build input and
spent a median 53.2 ms on its separate guest mount in the phase cohort.
Runs retained the host cache between guests.

| Path | First scan, ms | Directory enumeration, ms | File content reads, ms |
| --- | ---: | ---: | ---: |
| Ordinary rootfs stage | 1,676.3 | 1,166.2 | 74.7 |
| Default WAL rootfs before | 1,971.0 | 1,369.6 | 303.9 |
| Default WAL rootfs with directory reuse | 1,883.7 | 83.1 | 1,446.5 |
| Independent WAL workspace | 219.3 | 3.4 | 49.8 |

Scan times are medians from twelve balanced, untraced blocks. The phase
columns use eight separate balanced blocks with an instrumented probe.
Enumeration includes opening directories, advancing their iterators and
querying entry types. File content reads measure the guest's allocation and
read_exact, with the EOF request timed separately.

Within paired blocks, the WAL root saved 1,282.3 ms in enumeration and spent
1,141.1 ms more on file content reads. Its net scan saving was 80.6 ms
(95% paired bootstrap interval 52.0–122.0 ms). It still trailed the ordinary
root by 201.7 ms and the independent workspace by 1,665.6 ms. In a separate
trace per arm, the two root WAL builds each issued 2,458 LOOKUPs and 4,634
each of OPEN, READ and RELEASE. Directory reuse allows the image to answer
LOOKUP without creating each child's native placeholder. The existing file
access path still requests that projection when it needs the backing file.
The independent workspace issued 2,155 whole-file requests, served 1,933
prefetch hits, and used 162 ordinary OPENs, 361 READs and 162 RELEASEs.

A separate root WAL container overrode lower file contents and mode, deleted
a lower file, and removed and recreated a populated lower directory. The
guest, host stage after syncfs, and restarted guest agreed on the override,
whiteout and opaque directory. The archived inputs, raw samples, checks and
reproduction steps are in `benchmark/.data/arm64-wal-root-enum.AVOZKF/`.

## Guest page-cache reads from the pinned root image and private WAL replay

On an Apple M4, a private RNGK root stage can serve a file offset directly from
its authenticated image lower. Public regular image files can share inode cache
pages between ordinary reads and private mappings. The local Image Pack reads
the requested range from its decoded frames. Stage replay can retain the
currently writable file within a batch. These paths use layer eligibility,
object identity and permission checks across workloads.

| Guest elapsed time, ms | Prior WAL root | Updated WAL root | Linux + ext4 |
| --- | ---: | ---: | ---: |
| First zlib repository scan | 1,885.6 | 192.3 | 99.1 |
| Incremental zlib build after the scan | 438.2 | 296.2 | 60.0 |
| Complete zlib workflow, one commit | 2,333.7 | 494.9 | 160.7 |
| Complete zlib workflow, four commits | 2,331.7 | 491.5 | 160.9 |
| First 384 random reads on a 32.6 MiB file | 581.8 | 410.3 | 47.8 |
| Same 384 reads on the same descriptor | 568.4 | 5.2 | 4.3 |
| Private mmap scan following the two read passes | 133.9 | 80.5 | 16.0 |
| Create 128 files, one commit | 21.4 | 17.2 | 3.5 |
| Create 128 files, four commits | 34.6 | 32.3 | 5.5 |
| Create 128 files, sixteen commits | 40.6 | 37.0 | 11.0 |

Each cell is a median of six fresh 1-vCPU, 512-MiB aarch64 guests with balanced
arm order. The two root stages use the same Docker image and probe. Linux uses
the matching repository and compiler on a private journaled virtio-blk disk.
All arms retain the host page cache. The complete workflow runs through the
return from its final syncfs. Linux commits to ext4; the WAL stage acknowledges
an atomic host directory exchange. Wall times do not compare power-loss guarantees.

The paired median saving on the one-commit scan was 1,694.3 ms (95% bootstrap
interval 1,669.6–1,698.0). The workflow still took 332.5 ms longer than ext4
(313.2–343.0). The incremental build accounted for 236.1 ms of that difference,
the first scan for 91.6 ms, and syncfs for 3.0 ms. The 16-commit file workload
spent 34.1 of 37.0 ms in syncfs, compared with 8.7 of 11.0 ms on ext4.
Cold random reads still trail ext4 by 362.1 ms. Repeated random reads differ by
0.93 ms (0.67–1.01). The independent offsets probe checks the bytes read and
touches every page of its private mapping.

The host checked every changed repository entry, compiled object, archive and
whiteout, and all 128 file payloads. Separate fresh guests verified protected
image paths after root warmed them, upper mode and contents, an opaque recreated
directory on restart, and separation of writes to an rw bind. Populated stages
still reopen on the host overlay. The scripts, raw clocks, ablations, hashes
and logs are in `benchmark/.data/arm64-wal-image-io.2akZRS/`.

## PR cleanup on local aarch64

Compared the product baseline at `95ebdefa` with the standalone replay moved
out of the VM crate. Twelve paired blocks per workload used the same kernel,
OCI images and guest probes as above, with alternating arm order. Each cell
is a guest median in milliseconds. The last column is the 95% paired bootstrap
interval for the change in elapsed time (after minus before).

| Workload | Before | After | Paired interval, ms |
| --- | ---: | ---: | ---: |
| First zlib scan | 185.92 | 181.74 | −4.67 to +1.97 |
| Incremental zlib compile and archive | 285.30 | 285.67 | −1.36 to +2.90 |
| Complete zlib workflow, one batch | 474.78 | 472.35 | −5.65 to +0.82 |
| Complete zlib workflow, four batches | 481.53 | 479.52 | −22.75 to +5.86 |
| Create 128 files, one / four / sixteen batches | 20.77 / 31.29 / 37.26 | 18.61 / 31.54 / 37.51 | [−4.48, −0.17] / [−1.01, +0.90] / [−0.56, +1.73] |
| First / repeated random reads | 402.77 / 4.98 | 402.22 / 5.03 | [−6.79, +4.70] / [−0.08, +0.09] |
| Private mmap scan | 77.59 | 77.80 | −5.44 to +1.22 |

A separate candidate that also refactored the live replay helpers repeatedly
took about 630 ms on cold random reads. The retained version uses the original
live batch code and guest read path. All formal runs passed their content
checks. Separate boots checked restricted reads, upper permissions and bytes,
whiteout and opaque directory behavior after restart, and bind-mount isolation.
The raw runs, build identities and ablations are in `benchmark/.data/arm64-wal-pr-trim.qyBaeF/`.

## Reusing verified Image Pack pages on the WAL rootfs

On Apple M4/HVF, twelve paired blocks per workload compared the unchanged
kernel with the old and new local image readers and a stock Linux guest on
ext4. Each run had one vCPU, 512 MiB, a fresh guest and warm host input.
The private host backing was created afresh in each candidate run. Table
entries are guest medians in milliseconds.

| Workload | Prior rootfs | Updated rootfs | Linux + ext4 |
| --- | ---: | ---: | ---: |
| First 384 random reads | 402.00 | 85.29 | 47.23 |
| Repeat the reads on the same descriptor | 5.00 | 4.80 | 4.44 |
| First pass with the same offsets sorted | 63.83 | 63.46 | 41.01 |
| Incremental zlib build with make -j1 | 286.93 | 166.30 | 59.22 |
| Complete scan, edit, build and syncfs | 481.29 | 358.46 | 160.39 |

The paired median saving for random reads was 315.13 ms (95% bootstrap
interval 313.82–318.06). The gap to ext4 was 37.90 ms (35.62–40.55).
The zlib build saved 119.96 ms (118.03–122.16) and remained 107.38 ms behind
ext4 (105.00–108.68). Separate make invocations placed most of the remaining
build difference in producing zutil.o, with a paired 102.42 ms gap on the
first compile and 4.45 ms in archiving. Both artifacts passed the host oracle.

In three separate counter runs per arm, random reads loaded the same 33 compiler
chunks 281 times before and 45 times after the change. Verified plaintext
decoded fell from 279.22 MiB to 44.64 MiB. The candidate allocated 32.64 MiB
of temporary file backing. Sorted offsets loaded 33 frames in both arms and
allocated zero backing bytes. The separate compile probe loaded compiler frames
124 and 35 times respectively. The updated reader's temporary file peaked at
29.00 MiB in that probe.

The eager admission trial also wrote chunks during the sorted pass. The final
reader waits for a second decode of a partially read chunk before retaining
verified ranges for that file. Restart, namespace and permission checks passed.
An additional 32.6 MiB copy-up probe failed at write-mode open with EIO in
both the baseline and candidate. The raw samples, counter runs, reproduction
instructions and failure logs are in `benchmark/.data/arm64-wal-verified-pages.knYkkl/`.

## Copy-up into a WAL upper with short writes

OverlayFS reads up to 64 KiB at a time. A WAL upper can accept 16 KiB in
one write. On aarch64 the old kernel returned EIO at write-mode open of a
34,230,272-byte image file, before the first user write. The updated copier
drains each read buffer at successive offsets. The probe patched across
16 KiB in the first batch and across 64 KiB and 1 MiB in the second batch.
After each syncfs the live guest waited while the host compared every byte in
the stage against the original plus the requested edits. The restarted guest
checked the entire file against its immutable twin with the edits applied.

On the same M4, twelve counterbalanced blocks per workload used fresh
1-vCPU, 512 MiB guests with warm host input. Times below are guest
milliseconds. The last column gives the median within-block difference
(fixed minus prior) and its 95% bootstrap interval.

| Workload | Prior WAL | Fixed WAL | Linux + ext4 | Paired change |
| --- | ---: | ---: | ---: | ---: |
| First 384 random reads | 79.54 | 80.39 | 47.90 | +0.83 [−1.42, +3.74] |
| Incremental zlib build, make -j1 | 154.77 | 153.10 | 60.76 | −1.64 [−2.87, +0.65] |
| Complete scan, edit, build and syncfs | 326.73 | 325.77 | 161.46 | −0.55 [−7.27, +2.70] |

All random-read digests and zlib artifact checks passed. The final syncfs
alone increased by a paired 0.22 ms [0.01, 0.28] in this run. The samples,
probe and reproduction steps are in `benchmark/.data/arm64-wal-copyup.lBVsLf/`.

## WAL read contention across different inodes

A WAL read held the mount's stage mutex throughout page faults, journal reads
and copying into the caller. The updated reader takes the inode's page lock
while its EOF snapshot is still protected, then releases the stage mutex.
Writes and truncation continue to acquire the locks in stage-to-inode order.

On M4/HVF with one vCPU, one thread checked 48 MiB of positional reads from
a 24 MiB WAL file. The other made 64 fstats of a different WAL file on an open
descriptor, requesting a 1 ms sleep between calls. In twelve alternating
paired blocks, the median of each VM's longest fstat went from 80.97 ms to
0.008 ms. Median elapsed time for both threads fell from 199.53 to 128.48 ms
(paired change −68.96 ms, 95% bootstrap interval −74.72 to −67.40). The
read loop took 82.73 and 82.32 ms, respectively.

With an unpaced fstat loop that stops only when the reader finishes, the
metadata thread completed a median 1,102 calls before and 2.88 million after.
The read loop then went from 84 ms to 3.07 s on the shared vCPU. This measures
the fairness cost under a continuously runnable competitor. The work performed
by the metadata thread differs substantially between arms.

A separate three-arm comparison also included the host fix that gives an
immutable decoded frame a stable verification charge per slot. Twelve balanced
blocks used fresh VMs and checked every random-read digest and zlib output.

| Guest median, ms | Baseline | Guest lock change | Both changes |
| --- | ---: | ---: | ---: |
| First 384 random reads | 89.62 | 88.23 | 87.94 |
| Incremental zlib build | 173.76 | 173.43 | 173.13 |
| Complete zlib workflow | 372.30 | 373.69 | 370.70 |

The commit path still holds the stage lock during host materialization.
On the final version, eight paired blocks issued a 24 MiB commit while the
other thread periodically called fstat. The median longest overlapping fstat
was 35.84 ms for another upper inode and 0.0024 ms for an open procfs fd.
The respective median syncfs times were 37.76 and 37.26 ms. These are guest
call latencies, including scheduling. Raw samples and reproduction details
are in `benchmark/.data/arm64-wal-read-lock.tZy13E/`.
