# RNGK WAL stage

The [VM contract](../../crates/pvisor-vm/README.md#rngk-rootfs-stage)
defines which rootfs stages and explicit workspaces can use the guest-written
log. The [kernel implementation notes](../../pvisor-kernel/README.md#rootfs-stage-checkpoints)
describe namespace operations, permissions and page-cache behavior. Rootfs
staging and applying a reviewed diff to a host workspace have separate
destinations and commit boundaries.

## Volatile checkpoints

The guest appends object operations against a frozen baseline. A frame binds
the baseline, session generation, sequence number, operation, expected outcome
and checksum. The streaming window carries `GWNSPL01` at bytes 8–15. Its
payload starts at byte 4096. The first MiB is mapped and subsequent bytes
are appended to a per-session host spool. A retried append at an existing
offset must match the existing bytes.

A consumer reads the published length at byte zero and validates complete
frames up to that offset. File data or frames staged past that boundary can
already exist when the consumer starts. The replay model checks frame bounds,
sequence, names, object identities and operation outcomes. An invalid frame
stops replay. Loss of the volatile backing loses the uncommitted batch.

For a rootfs stage, `syncfs` returns after the host atomically exchanges the
validated upper with the visible one. A failure before the exchange leaves the
previous upper in place. The retired upper catches up asynchronously. A later
changed batch waits before reusing it. User volumes keep their own mount and
staging behavior.

## Independent receiver

The [standalone receiver](wal_stage_receiver.rs) can replay an explicitly
enrolled workspace into a new private directory. Pass the frozen baseline,
destination, read-only window, baseline ID, generation and expected record
count or `checkpoint`. The latter samples a published prefix and makes the
completed stage visible at the destination. Its `--new-files-only` mode
rejects changes to baseline objects. `--rootfs-upper` produces an ordinary
upper from a completed root-stage prefix for offline comparison.

Run the wire-model and standalone receiver contracts from the repository root.

```sh
rustc --edition=2024 -D warnings --test benchmark/filesystem/wal_namespace_model.rs -o /tmp/wal-model-tests
/tmp/wal-model-tests
rustc --edition=2024 -D warnings --test benchmark/filesystem/wal_stage_receiver.rs -o /tmp/wal-receiver-tests
/tmp/wal-receiver-tests
```

[Rootfs measurements](../evidence/rngk-guest-wal.md) · [Original experiments and protocol design](https://github.com/DeepLinkNext/pVisor/blob/8b9bc9491f9a7d7d8aff89f737be9f6051485818/benchmark/filesystem/GUEST_WAL_DESIGN.md)
