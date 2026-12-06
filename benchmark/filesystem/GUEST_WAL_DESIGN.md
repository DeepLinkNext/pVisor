# RNGK guest-written workspace WAL

**Status:** proposed, opt-in engineering design ([B-FS-ENG](../REGISTRY.md#b-fs-eng)).
This is not a new filesystem mount or a replacement for the live-share path.

## Goal and scope

Replace synchronous, file-by-file writes across the VM boundary for an owned
staged workspace. Do not export a second copy of an index that already went
through ordinary virtio-fs. There is no guest-local workspace filesystem:
RNGK continues using its existing VFS inode, dentry, and page-cache machinery.
The guest writes the shared log itself; the host consumer reads it without
writing a second log or replaying edits onto the working tree.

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
| **Sealed** | The host can read a complete segment and expose its changes in `review`. It is not necessarily durable. |
| **Durable** | The guest has completed a persistence barrier for the necessary records and chunks on a transport with that guarantee. |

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
uses the same writer for regular-file creation, rename and unlink in
an enrolled directory tree, and for writes and truncates on new objects
and eligible bounded baseline files. Partial writes fetch only the
untouched bytes' boundary pages; fully overwritten pages need no fetch.
Later reads fill remaining clean spans from the frozen backing. Only
changed ranges enter WAL, and shrinking the object lowers the baseline
visibility limit permanently. Private mappings see a snapshot and do not
write back to the object. The adapter publishes after admission and before
changing the view, with both operations serialized under the namespace
lock. A publication error does not advance the local view. The
[host receiver probe](wal_stage_receiver.rs) follows the shared cursor
asynchronously and applies namespace records and data chunks to
a scratch stage, not the baseline or user working tree. The receiver
tracks writable objects by descriptor, including after rename or unlink.
Its optional new-files-only layout materializes a private delta instead
of cloning baseline bytes. It rejects mutations that require baseline
copy-up or tombstones; those use the full scratch-stage receiver.
A prebuilt metadata manifest, production receiver, chunk acknowledgements,
space reuse and durable replay remain future work.

```sh
mise exec -- rustc --edition=2024 -D warnings --test \
  benchmark/filesystem/wal_namespace_model.rs -o /tmp/wal-namespace-model
/tmp/wal-namespace-model
```

## First real workload: Git index

Use an enrolled test directory and exercise the generic regular-file
operations with Git. Do not introduce a Git-specific command, reserve
index filenames in the kernel, or use process identity as eligibility.

1. Guest `O_CREAT|O_EXCL` on `index.lock` reserves the name under the same
   VFS serialization as a normal lock file. Its writes update the guest
   view and reserve log space; they do not also write a host `index.lock`.
2. File `fsync` covers the lock object's bytes and required metadata under
   the declared persistence contract. Preserve any distinct directory sync
   boundary. A file `fsync` before rename does not make a future rename durable.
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
3. **Persistence and fair A/B.** Establish a guest-controlled durable
   transport, then inject interruption before and after payload, seal,
   and persistence boundaries. Run paired fresh VMs with the same Git
   commands, fixture, storage and sync promise. Measure command time,
   time blocked on sync, full session through validated `review`, bytes
   moved, and protocol operations from separate profile runs. Keep explicit
   `apply` timing and correctness separate. If fewer requests do not improve
   session time, investigate the measured cost before expanding the scope.

Out of scope for the first implementation: general Linux namespace
coverage, multi-writer coherence, snapshot/restore, cross-session log reuse,
arbitrary writable mappings, hard links, persistent compaction, and enabling
the feature by default.
