# RNGK guest-written workspace WAL

**Status:** opt-in engineering prototype ([B-FS-ENG](../REGISTRY.md#b-fs-eng)).
This is not a new filesystem mount or a replacement for the live-share path.

## Goal and scope

Replace synchronous, file-by-file writes across the VM boundary for an owned
staged workspace. Do not export a second copy of an index that already went
through ordinary virtio-fs. There is no guest-local workspace filesystem:
RNGK continues using its existing VFS inode, dentry, and page-cache machinery.
The guest writes the shared log itself; the host consumer reads it without
writing a second log or replaying edits onto the working tree.

For an agent session the checkpoint is the recovery boundary. Its conversation
and tool history can guide a retry of interrupted work. Exact file bytes for
a completed phase come from the validated stage. Commands that depend on time,
network responses or other external state can produce different bytes on retry.

The [WAL transport probe](../evidence/rngk-guest-wal.md) used one ordinary
virtio-fs file and is not this transport. Its real Git follow-up lowered the
extra log cost by batching but left all 12 original `FSYNC` and `RENAME`
requests. The [S01 locality probe](../evidence/rngk-git-scan.md#run-s01-on-guest-private-files)
showed that removing file-level round trips matters, but its tmpfs arm is
not the product design.

## Ownership

| Component | Owns |
| --- | --- |
| Host provider | Frozen baseline ID, initial namespace, baseline data, and session eligibility |
| RNGK VFS | Directory and inode lifetime, permissions, open handles, page cache, and session-visible state |
| Guest WAL writer | Allocation, ordering, payload chunks, and publication of segments for that session |
| Host consumer | Opens the WAL read-only, validates a prefix against the exact baseline, and can materialize it into a separate private stage; never writes the WAL |
| Explicit `apply` | Existing authority to publish selected changes against the current target after conflict checks |

Reuse the virtio-fs mount. The guest may overlay a small session index of
namespace changes and changed byte ranges on the existing caches; it does
not materialize a directory tree on another filesystem. Bind the feature
to a frozen baseline and an exclusive stage, not a writable live lower or
multi-writer stage. Changes to the real target during the session are
detected by `apply`; they are not live changes to the session baseline.
Initially use ordinary authenticated reads for baseline data misses. The
diagnostic requires a complete metadata snapshot. The loader requests
`READDIRPLUS` in bounded batches per directory, falling back to
enumeration and individual lookups when negotiation is unavailable.
It is not a single whole-tree manifest or a lazy snapshot.

## Segments and visibility

Use a fixed-capacity append-only region, bound to one session generation
and baseline. For the first version, do not overwrite, compact, or reclaim
segments. The guest reserves admission capacity before accepting a mutation;
leave enough reserved capacity to seal already admitted work. On exhaustion,
return an explicit capacity error for further mutations. Do not split one
workspace between silently diverging ordinary and WAL-backed write paths.

A segment has a bounded header (generation, baseline, sequence, lengths),
payload chunks, an ordered mutation list, and a seal binding those parts.
Records refer to objects or parent/name pairs within the stage, not arbitrary
host paths. The writer writes bodies before publishing the seal via a
release/acquire boundary. That publication protocol is for cooperating
readers and writers; it is not a security boundary. The host bounds all
offsets and sizes, copies the bounded segment into host-owned memory for
validation, checks continuity and integrity, and applies the complete segment
to its in-memory view or none of it. A checksum detects accidental corruption,
not authorization. Validate every operation against the stage scope;
never use WAL-supplied paths or IDs as host authority. `apply` works from
an independently validated view, not from bytes the guest can subsequently
change under the reader.

| Point | Guarantees |
| --- | --- |
| **Guest-visible** | VFS has accepted the change; later guest operations see it according to ordinary inode, locking, and namespace rules. |
| **Published** | The guest has advanced the window cursor. The host can read and validate complete frames through that offset. |
| **Staged** | The receiver has validated the prefix and published a private candidate that can be inspected on the host. |

Short or unsealed tails do not extend the last valid prefix. Invalid
sealed records fail closed; the observer must not skip a corrupt sequence
and continue. A retry of a host read does not repeat writes. A new VM gets
a different generation; replay of a previous durable generation is a
separate recovery path, not an implicit continuation of a volatile log.
Memory-only transport does not promise recovery through loss of the shared
region. A durable transport must give the guest a way to order payload
persistence before the commit boundary and obtain flush completion; the
host observer still does not act as a second writer.

## Namespace operations

Enroll by directory and a complete baseline name set, not by application
or filename. A command carries directory IDs, raw name components and
operation-specific conditions (for example, destination must not exist).
Create allocates a fresh object ID; unlink detaches a name; rename changes
the source and destination as one transition, returning the identity it
detached, if any. The inode/object layer owns data lifetime independently
of those names.

Treat the namespace as an index `(directory ID, name) → object ID`, not
as the object table itself. A cached directory page can answer a negative
lookup only if it covers that name in the frozen baseline; an entry missing
from an unloaded page is not a negative result. The session delta takes
precedence over baseline ranges, and a removed name is represented explicitly.
Permission checks, open references and dirty data remain associated with
the VFS and the object, not the name in this index.

The [executable namespace model](wal_namespace_model.rs) implements these
rules over a complete baseline name set for each enrolled directory.
The [transaction frames](../../pvisor-kernel/kernel/core/src/fs/fs_impls/virtiofs/wal_namespace_wire.rs) bind operation and
result to the baseline ID, session generation and sequence. The producer
checks the encoded byte budget before changing the model. The observer
checks bounds and the seal before replaying each frame; it does not skip a
bad frame to reach a later one. Several frames can be published by advancing
the shared-window cursor once, without making every syscall into a host call.

This implements a record-level transaction model with bounded guest object
buffers, not a durable metadata database. There is no crash durability or
fault-recoverable memory allocation yet. The [window probe](wal_namespace_probe.rs)
exercises the protocol directly. The opt-in
[VFS adapter](../../pvisor-kernel/kernel/core/src/fs/fs_impls/virtiofs/wal_stage.rs)
uses the same writer for mkdir, empty rmdir, chmod, regular-file creation,
regular-file hard links, symbolic links, rename and unlink. Directories retain their object IDs across subtree moves.
The writer also records writes and truncates on new objects
and eligible baseline files with signed 64-bit sizes. Partial writes fetch only the
untouched bytes' boundary pages; fully overwritten pages need no fetch.
Later reads fill remaining clean spans from the frozen backing. Only
changed ranges enter WAL, and shrinking the object lowers the baseline
visibility limit permanently. The fixed-window diagnostic charges modified
pages against a 1 MiB budget separately from its cumulative log. In the
implicit workspace, an extent index maps the latest written byte ranges
to log offsets. Reclaimed pages can be reconstructed from the staged log,
the pending guest buffer, and the surviving frozen baseline or zero-filled
holes. Sparse extension does not allocate data pages. Each writable inode holds one page cache. Private mappings share those frames with buffered I/O until the
mapping writes a page. The resulting private copy never enters WAL. The
baseline reader fills missing pages on demand for both reads and faults. Truncating
whole pages invalidates existing private mappings over the discarded range.
The mount targets 1 MiB of idle clean pages. Reclaim removes mappings of
the clean frame and preserves private copies. Resident read-only opens pin
the baseline pages they need until the open file and its mappings are released.
On macOS the frozen physical baseline may use an immutable read-only attachment
with stable backing permissions. After a successful ordinary read-only OPEN for
a filesystem UID/GID, a fully resident baseline of up to 256 pages can serve later
plain read-only opens for that pair from its WAL pages. Each open still passes
guest VFS permission checks. The host capability excludes synthetic entries
and PID-dependent open policies. A change of filesystem UID/GID, an incomplete
baseline, or a request with other access/status flags takes the host-open path.
Ordinary read-only shares retain their original open behavior.

The [resident-open probe](wal_resident_open_probe.rs) runs as `/probe` with
a private baseline holding `world` (0644, `public`), `secret` (0600,
`secret`) and `partial` (0644, 12,288 bytes of `P`). Reply with `!` to each
phase on stdout. The WAL cursor must remain zero through `PENDING`; after
`PUBLISHED`, replay yields a four-byte file containing `PA` and two NULs.
A separate run with nonce `host-denied` uses a host-write-only file named
`denied` to check the host's EACCES path.

In immediate mode the adapter publishes after admission and before changing
the view, with both operations serialized under the namespace lock. A publication error does not advance the local view. The
[host receiver probe](wal_stage_receiver.rs) follows the shared cursor
asynchronously and applies namespace records and data chunks to
a scratch stage, not the baseline or user working tree. The receiver
tracks writable objects by descriptor, including after rename or unlink.
Its optional new-files-only layout materializes a private delta instead
of cloning baseline bytes. It rejects mutations that require baseline
copy-up or tombstones; those use the full scratch-stage receiver.
Pass `--publish-on-complete` to give the probe an explicit host visibility
boundary. Use a fresh stage name under a caller-owned directory. The
receiver replays into a private sibling directory, then renames the
completed candidate to the stage path after the expected record count
has been validated and applied. Ordinary replay failures discard the
candidate. A killed receiver can leave a `.pending` directory, which the
caller must remove before retrying. Publication is atomic for path
visibility and has no crash-durability guarantee. The expected record
count is supplied by the probe driver.
A prebuilt metadata manifest, production receiver, chunk acknowledgements,
space reuse and durable replay remain future work.

```sh
mise exec -- rustc --edition=2024 -D warnings --test \
  benchmark/filesystem/wal_namespace_model.rs -o /tmp/wal-namespace-model
/tmp/wal-namespace-model
```

## Volatile checkpoints

An implicit RNGK checkpoint workspace has a growable per-session backing file.
Bytes 8–15 contain `GWNSPL01`. The first MiB of payload is guest-mapped;
beyond it only the enrolled stage transport accepts appends, in batches of up
to 64 KiB. A retry at an existing offset must match the staged bytes. The
guest keeps up to 1 MiB of pending frames and can spill them before a
checkpoint. The supervisor samples the published length at byte zero and
replays complete frames beginning at byte 4096 up to that length. Appending
and reclaiming guest pages never advances the cursor. The backing file grows
with all session writes, including overwrites across checkpoints, and depends
on host capacity. File fsync remains local; mount syncfs publishes the prefix.

For the fixed-window diagnostic, set
`PVISOR_DIAG_NATIVE_WAL_STAGE=BASELINE,GENERATION,checkpoint` with the
same frozen baseline, read-only share and fresh private window as the immediate
diagnostic. The guest reserves space and encodes each accepted mutation directly
into its bounded log. Other guest operations see accepted writes and renames
immediately. File and directory `fsync` / `fdatasync` operate on guest RAM.
`O_SYNC`, `O_DSYNC` and direct writes remain unsupported.

At a phase boundary the guest calls `syncfs` on an open descriptor for the
mount. A filesystem-wide `sync` that reaches the mount also publishes it. Under
the stage lock, the writer copies the pending suffix to the window and advances
the cursor once. An empty checkpoint does no transport work. A failed copy
leaves the old cursor visible and the full pending suffix available for retry.
Checkpoints share the session's 1 MiB append budget. PID 1 checks the final
`syncfs` result before reporting workload exit.

After the guest confirms the boundary, hold it before the next checkpoint or
wait for its exit report. Run the receiver once per requested stage with a fresh
destination in a caller-owned directory.

```sh
wal-stage-receiver "$baseline_dir" "$new_stage" "$window" "$baseline_id" "$generation" checkpoint
```

The receiver samples the cursor once, validates the copied prefix and publishes
the complete candidate by rename. A zero cursor yields the baseline (an empty
delta with `--new-files-only`). The caller supplies the window identity and the
completion signal. A VM that has never checkpointed also has a zero cursor. A later guest phase can append while the host validates this
copy. Losing the guest before its next checkpoint discards its unpublished
tail. Losing the shared window discards the available WAL. Applying a stage to
the user's working tree remains a separate decision.

The `directories` phase of [the tree probe](wal_tree_probe.rs) creates
`build/obj/result` under an empty baseline. At `WAL_DIRECTORY_BUFFERED`, replay
a fresh stage and check that it is empty. Acknowledge with one `!` byte to
release the guest into syncfs. At `WAL_DIRECTORY_PUBLISHED`, replay into a second
destination, compare directory modes 0750 and 0751, file mode 0640 and the
12 bytes `object\0data\n`, then acknowledge again to let the guest exit.

The `links` phase takes a baseline with one mode 0600 file named `base`
containing the six bytes `before`. Use the same two acknowledgements at
`WAL_LINK_BUFFERED` and `WAL_LINK_PUBLISHED`. The first stage contains the
baseline. In the second, `links/two` and `links/three` share the edited
inode. `links/one` and `links/kept` share the replacement inode. Check both
link counts and read the target text of `links/renamed` and `dangling`
with `readlink`.

The `ownership` phase requires a baseline regular file named `base` containing
`baseline` with guest-visible UID 1100, GID 2201 and mode 06755. Use
`WAL_OWNERSHIP_BUFFERED` and `WAL_OWNERSHIP_PUBLISHED` for the same handshake.
In the final candidate, read `user.containers.override_stat` on `moved`,
`moved/alias` and `moved/new`. Each has guest UID 1101 and GID 2202. Their
octal modes are 02775, 0755 and 0400. The new file contains `private`.
The probe exercises fchown through an open descriptor, chown through a symlink,
denied changes and supplementary-group membership. The receiver writes these
guest identities into its private stage and retains the host account's ownership.
A receiver that cannot store the xattr fails before publishing the candidate.

The standalone host test exercises checkpoint publication and replay.

```sh
mise exec -- rustc --edition=2024 -D warnings --test \
  benchmark/filesystem/wal_stage_receiver.rs -o /tmp/wal-stage-tests
/tmp/wal-stage-tests
```

For the x86_64/KVM or Apple Silicon/HVF VFS probe, use the `vfs-wal` arm and `checkpoint` as its
probe argument with the matching stage setting. At `WAL_VFS_BUFFERED` the 64
renames and 32 unlinks are guest-visible and the fresh window cursor is zero.
After acknowledging that marker, wait for `WAL_VFS_DONE` and use the probe's
`verify WINDOW` command before sending the final acknowledgement.

## First real workload: Git index

Use an enrolled test directory and exercise the generic regular-file
operations with Git. Do not introduce a Git-specific command, reserve
index filenames in the kernel, or use process identity as eligibility.

1. Guest `O_CREAT|O_EXCL` on `index.lock` reserves the name under the same
   VFS serialization as a normal lock file. Its writes update the guest
   view and reserve log space; they do not also write a host `index.lock`.
2. In checkpoint mode, syncing the lock file or directory completes against
   guest RAM. After the rename, a mount checkpoint publishes both the index
   contents and the namespace replacement in order.
3. `rename(index.lock, index)` changes the guest namespace atomically and
   records one atomic replacement. A host reader sees the old index or the
   complete new index; the host must not show a partial replacement or reuse
   the old index's object identity for existing open handles.
4. Handle abandoned locks and failures explicitly. Before enrolling the
   workflow, enumerate the operations it uses. An unsupported operation
   touching WAL-backed state must fail explicitly in the probe, not fall back
   to a host view missing guest mutations. Unenrolled paths keep their
   existing behavior when they do not depend on this state.

The first test leaves Git objects and ordinary worktree files on stage.
The alternate path **replaces** the enrolled index operations, never forwards
them first and then reads back and copies the staged index. Trace the
enrolled transactions to prove this independently of elapsed time.

## Implementation and acceptance

1. **Transport and prefix probe.** Use a small opt-in KVM shared region with
   a guest writer and read-only host observer. Validate ordering, bounds,
   capacity, generation mismatch, corrupt and truncated segments, and
   reading a sealed prefix while the guest continues. The currently exposed
   immutable DAX path is read-only and the raw disk SDK is not a Linux/KVM
   attachment API; do not silently substitute the existing virtio-fs file
   transport and call it direct shared memory.
   The [direct RAM diagnostic](../evidence/rngk-guest-wal.md#direct-ram-transport)
   validates guest stores and a read-only host prefix, but its test-only RAM
   scan is not suitable for runtime discovery. The
   [dedicated window diagnostic](../evidence/rngk-guest-wal.md#dedicated-wal-window)
   removes that scan using a fixed registration, but still uses a guest
   kernel copy and does not offer a production mapping or durable transport.
2. **Volatile index replacement.** Exercise real `git add`, competing
   exclusive opens, old fds, abandoned locks, and a host reader at the
   replacement boundary. Compare with an equivalently volatile control;
   do not report a durability speedup by suppressing ordinary `fsync` in
   only one arm. Verify the complete staged index with Git and confirm the
   original repository has not changed. No cross-VM sharing or reuse.
3. **Checkpoint interruption and fair A/B.** Compare per-mutation and
   checkpoint publication under the same volatile contract. Interrupt a
   phase before and after cursor publication and verify the exact host
   candidate in each case. Run paired fresh VMs with the same Git commands,
   fixture and resources. Measure guest command time, checkpoint time and
   full session through host validation. Count bytes and cursor publications
   in separate profile runs. Measure explicit `apply` separately.

Out of scope for the first implementation: general Linux namespace
coverage, multi-writer coherence, snapshot/restore, cross-session log reuse,
arbitrary writable mappings, importing aliased baselines, persistent compaction, and enabling
the feature by default.
