# pvisor-overlay-core

FUSE-neutral overlay mechanics and file-operation service shared by host FUSE
and VM virtio-fs, plus changeset review, apply, conflict detection and recovery.
Adapters own protocol inode identifiers, handles and permission translation.

Writable callers must exclusively own their upper/work/journal until teardown;
read-only observers do not acquire write ownership. Backing admission
canonicalizes upper/work once and validates their separation,
same-filesystem placement and lower/target isolation in Core. Reopening existing
backing validates work but does not enumerate or recover its temporary entries.
Read-only adapters open existing upper backing with no work or preimage journal;
they must reject view mutations themselves and do not promise fresh observations.

## Validation

Non-test code denies Clippy's `unwrap_used` and `expect_used` lints at the crate
root. Tests retain assertion-style unwraps; explicit non-panicking fallbacks remain allowed.

```sh
mise run test -- pvisor-overlay-core
mise run test-doc -- pvisor-overlay-core
mise run lint-rust -- -p pvisor-overlay-core
```

### Test layers

Internal tests use `rstest` fixtures and parameterized cases for input boundaries,
publication failures, journal formats and stage/open combinations. Fault injection
and private-state assertions stay beside their implementations. Public interface
examples are executable doctests on the public exports.

The [contract test map](tests/README.md) identifies owners, oracles and targeted
commands. Crate-level `proptest` tests cover namespace transitions, selective
apply and content receipts. They use the runner's default case budget (256), shrinking
and source-local `*.proptest-regressions` seeds. `PROPTEST_CASES` and
`PROPTEST_RNG_SEED` control the budget and reproducibility, for example:

```sh
PROPTEST_CASES=1024 PROPTEST_RNG_SEED=42 mise run test -- pvisor-overlay-core -- \
  --test namespace_recovery --test selective_lifecycle --test content_receipts
```

### Namespace and first-touch observations

`resolve_checked` is the optional namespace-selection query; it preserves policy,
traversal and I/O errors and does not record an absence. Namespace mutations
must propagate failed probes before publishing upper entries, rather than
treating failures as missing names.
Remove/replacement checks reuse metadata from their checked resolution.
Remove and rename check physical lowers even for a copied-up source. A required
whiteout is installed before removing the upper name. A failed removal rolls
back only a marker created by that attempt; this is not crash atomic.

An explicit drain of an open compact journal syncs only when records extend
beyond its last durable prefix. Recovery still syncs on open, and a failed
sync still poisons the writer. This does not skip file or directory syncs on
the backing tree.

Ordinary rename between two names of the same regular-file hardlink is a no-op,
including a lower alias whose sibling has already copied up. NOREPLACE still
returns EEXIST, and a missing source returns ENOENT even when both names match.

`tests/namespace_recovery.rs` compares a fixed 28-operation, small in-process
namespace trace with a disposable native filesystem tree. Fourteen ordinary
type/existence/nonempty-directory errors are interleaved with successful retries,
rename replacement, whiteouts and file/directory recreation. Every step compares
errno, visible names/types/bytes and unchanged lower contents, then reopens the
same backing and compares again. The trace runs without preimages and with both
legacy and compact journals; journaled runs retain the original first-touch
baseline. Only for unlink of a pre-proven directory, the native oracle accepts
POSIX/macOS EPERM or Linux/LSB EISDIR while requiring Core's EISDIR and unchanged
trees. All other error comparisons remain exact. It does not mount FUSE, apply
changes or claim arbitrary POSIX coverage.

The additional generated namespace test varies sequences of create, mkdir,
rename, remove and truncating writes, including binary payloads and Unicode
names. Every sequence runs without a journal and with both journal formats;
each step checks visible state, lower contents and reopen. Failed calls must
leave the visible tree unchanged. Generated sequences compare success/refusal,
not native errno precedence when multiple rejection conditions overlap: for
example, renaming `dir/inside` onto `dir` returns Core's `EISDIR` but can return
native `ENOTEMPTY`. The fixed trace retains its exact errno checks.

A separate generated positive control executes an entirely successful lifecycle:
create, rewrite, rename, remove, recreate as a directory, move its child tree and
recreate a lower file hidden by a whiteout. Binary payloads vary independently;
all three journal modes must complete without a refused operation. At every
reopen, every journal entry must retain its original lower fingerprint or
original absence. Entries cannot duplicate or disappear between checkpoints.

### Selective apply lifecycle

Callers with a durable workspace binding can use `apply_overlay_selected_checked`
to validate it under the target lock, before recovery and new intent. The lock
serializes pVisor applies, not unrelated filesystem writers.

`tests/selective_lifecycle.rs` exercises a generated, mount-free acceptance
lifecycle in private temporary directories with legacy/compact journals and
checkpoint/strict durability. A host content edit between successful preview and
execution must reject the conflicting selection without publishing intent or
consuming candidates. Seed-permuted healthy batches then accept an ordinary
modification, caller-paired rename, deletion and a file requiring new ancestors,
while conflicts and unselected bytes/baselines remain staged. Committed recovery
must not replay over later host edits; final drop and stale handles retain the
terminal decision. The expected target tree is maintained independently of the
planner. Default coverage is six seeds across four journal/durability variants;
`PVISOR_CHAOS_FIRST_SEED` / `PVISOR_CHAOS_SEED_COUNT` select a finite reproducible
interval (1–65536 seeds). Linux covers raw-byte and Unicode rename destinations;
macOS uses Unicode names because APFS rejects invalid UTF-8 names. Failed fixtures
are retained. This does not inject process death, mount FUSE, promise automatic
rename-selection closure or claim transactionality against writers running during
publication.

The additional lifecycle property samples arbitrary u64 seeds and both journal
and durability modes through the same independent tree oracle. Seeds vary binary
payloads, destination names, directory depth and healthy apply order; failures
shrink to a replayable seed/configuration. The fixed seed interval and all its
four journal/durability combinations remain a separate regression.

Zero and maximum-u64 seeds also run as explicit `rstest` cases across all four
persistent configurations, independent of random sampling.

### Content receipts

`tests/content_receipts.rs` checks order-independent encoding, duplicate-path
rejection for arbitrary digests, verified receipt consumption and corrupted
receipt refusal. Generated file bytes are hashed independently, then checked
against native first-touch fingerprints and copied contents. A changed receipt
must fail before publishing the file observation or upper entry, without changing
the lower. These tests use public exports; private parsing faults remain in
`content_index.rs` tests.

## Prepared guest whiteout publication

`create_guest_whiteout` and `rename_with_whiteout` accept a caller-owned regular
file in the upper root's reserved `.wh..pvisor-node-` namespace, already carrying
`user.pvisor.virtual_node=c:0:0`. The adapter holds exclusive mutation ownership
and removes the temporary name after the call. Core records preimages and
publishes only the fully typed node. Failed creation restores a pre-existing
lower-hiding marker. Rename retains any overwritten upper entry until the
whiteout is installed; failed installation restores source, destination and
markers before returning the original error. Failed rollback is reported with
both diagnostics and retains available replacement backups for reconciliation.
This is live-error recovery, not a process-death/power-loss transaction.

Private fault tests cover missing/lower/upper/hidden targets, lower/upper sources,
reopen, unchanged lower bytes and explicit successful retry. Protocol lookup and
handle ownership remains in adapters; preparing a node acquires neither.

## Incremental image writes

Use `FilesystemService::new_for_image` for an exclusive unjournaled image
root. A positive percentage admits new deltas. Zero leaves new writes on
the ordinary path and binds existing deltas at a 100% coverage threshold.
Only stable backends that
explicitly bind a revision to the same names and content across reattachment
qualify. The first non-truncating writable OPEN or CREATE of a visible image
file can use a sparse upper. Files must be regular, single-linked, at least
1 MiB and owner-readable/writable without set-ID bits. The initial encoded
index must fit in 1 KiB. At most 128 pending inodes are retained per owner.
Ineligible opens use the existing copy or truncate path.

The private `user.pvisor.image_delta_v1` inode xattr identifies the immutable
revision, original path bytes, size, surviving prefix and ranges still inherited.
Native holes outside those ranges read as zero. At 32 or more missing ranges,
a write that adds coverage may copy the shortest interior gap of at most
512 KiB between two upper extents. Edge ranges and larger gaps stay on the
image. The optional `bridged` ranges record clean upper bytes, so copying a
gap never advances the guest coverage threshold. A failed merge keeps the
published guest write and reads the whole gap from the image. Indexes without
`bridged` remain readable. Older builds that reject unknown fields cannot
open bridged indexes. Finish outstanding deltas before downgrading.

The encoded index is limited to 64 KiB and the backing filesystem's xattr
capacity. If publishing an acknowledged native write's index fails, Core
attempts to complete the inode before returning success. If that also fails,
the write reports an error. Monitor `delta_index_fallbacks` for this path.

The root format marker
`user.pvisor.private_backing=pvisor.image-delta/1` prevents a legacy reader
from treating placeholders as complete files. Preserve both xattrs. Never
consume live upper files directly. The image service checks the marker at
startup and binds each indexed inode on first use under the namespace fence.
An invalid index or unavailable revision fails access to that file. Unused
bindings can be evicted on a cold root. If all 128 slots are pinned, binding
another pending inode returns `EMFILE`. Ordinary native constructors and
snapshot preparation still complete the tree, including unopened files.
Read-only and restore-only opens reject a pending format.

Adapters pin the delta by the descriptor's device and inode. Keep that
reference through the last detached lookup or open handle. Use the adapter's
namespace and inode fences for size changes and snapshotting. Each delta
serializes reads, writes and promotion. FSYNC includes index metadata. As with
native writes, unsynced writes have no crash durability guarantee. Conversion
writes only inherited ranges in chunks up to 128 KiB, synchronizes the inode
before removing its index and preserves the inode number. A failed required
conversion aborts the requesting operation. An opportunistic conversion after
an indexed write can be retried without losing the acknowledged prefix.

## Explicit private VM backing metadata (Linux)

`OverlayLayout::with_private_backing()` opts an exclusively owned fresh upper
into separate physical and logical metadata **before** Core imports lower-root
permissions. The adapter must enforce guest DAC using logical identity. Ordinary
Core/host FUSE and image constructors do not opt in. Native VM host-root layouts
(target `/`, single lower `/`) opt in both during mountless runtime preparation
and VM device construction; other layouts retain their defaults.

Core stores `user.pvisor.private_backing=1` on the upper root. Copied directories
remain host-owner-owned 0700 and regular files 0600, with their original logical
UID/GID/full Unix mode in `user.containers.override_stat`. No lower is chmodded
or chowned. Private imports require successful xattr publication, not best-effort
ownership loss. Failed parent imports remove their newly created empty directory;
construction failure may retain initialization metadata and journal observations.
Symlinks and special files retain the existing native ownership limitations.
The serving adapter must keep guest CREATE/MKDIR/CHMOD identities virtual too.

This first version rejects private root/directory/regular-file metadata imports
containing `system.posix_acl_access` or `system.posix_acl_default` with
`io::ErrorKind::Unsupported`. The complete source xattr-name list is checked
before changing destination permissions or installing any source attributes, and
that same checked list is used for the copy. Native POSIX ACL installation can
rewrite physical mode bits; silently dropping ACLs or chmodding after installing
them would instead alter logical ACL semantics. Neither is supported. Failed
copy-up/preparation leaves no published entry, and failed parent import removes
the newly created empty parent. Root ACL rejection leaves an existing upper's
permissions/attributes unchanged and publishes no private marker or identity;
initialization may still leave empty backing directories or journal observations.
Ordinary non-opt-in overlays retain their existing ACL-copy behavior.
`tests/private_backing.rs` installs real Linux binary POSIX ACL xattrs through
syscalls (no libacl/setfacl dependency) and covers both ACL names, file/directory
and prepared copy-up, parent cleanup, root rejection and native defaults.

Persisted private roots retain the flag and logical identity across repeated
initialization, even when upper contains no directory entries. Opening existing
backing performs no permission conversion. An invalid marker, missing private
root identity, foreign-owned private upper, or conversion of an unmarked nonempty
upper fails. Explicit existing-open opt-in requires a persisted marker; legacy
unmarked native VM snapshots are not automatically migrated. Private backing is
Linux-only; other platforms return Unsupported.

Shared helper contracts exported at the crate root:

- `PRIVATE_BACKING_XATTR` and `OVERRIDE_STAT_XATTR` name the two controls.
- `logical_identity(path, &metadata) -> io::Result<backend::UnixIdentity>` uses
  backend attributes, then parsed override identity, then supplied native
  metadata. Permission-only override modes retain native type bits. Missing or
  unsupported attributes fall back; malformed values and other I/O errors fail.
  Callers retain no-follow path/metadata identity and synchronization ownership.
- `is_private_metadata_xattr(&OsStr)` recognizes exactly those controls. Logical
  fingerprints exclude both names from ordinary xattrs, but still compare the
  logical mode/UID/GID and all other supported user xattrs. Thus creating an
  equivalent virtual identity is not itself a conflict.
- `STORED_OVERLAY_XATTR_PREFIX`, `STORED_FUSEOVERLAYFS_XATTR_PREFIX`,
  `stored_overlay_xattr_name`, `guest_overlay_xattr_name` and
  `is_stored_overlay_xattr` translate guest overlayfs control xattrs
  (`trusted.overlay.*`, `user.overlay.*`, `user.fuseoverlayfs.*`) into the
  private `user.pvisor.overlay.*` stored namespace and back. The VM virtio-fs
  adapter uses them so a guest kernel can mount overlayfs on the served view
  (for example dockerd's overlay2 graph driver). Both overlay xattr classes
  share one stored name; listings report the `trusted.overlay.*` spelling.
  Stored names survive copy-up as ordinary user xattrs, and Core's own
  opaque-dir interpretation never reads them, so the nested overlay's control
  state cannot alter the merged view. Adapters must reject direct guest access
  to stored names so control state cannot be forged or enumerated;
  `validate_guest_xattr` keeps rejecting the reserved overlay spellings for
  adapters without translation (Host FUSE staging path).
- `ResolvedMetadata::is_upper_opacity_hint` identifies the reserved opacity
  xattr by value on a whiteout-marked upper directory for merged-view readers.

Review reports logical modes, including permission-only override modes. Apply
publishes logical UID/GID/mode through `copy_host_metadata` and strips both
controls from native target metadata (including pre-existing destination
controls); other supported user xattrs remain intact. Failure to remove a private
control is an error, not permission to leave it on the target. Native
symlink/special-file and unprivileged ownership limitations are unchanged.
When a non-root caller owns the physical backing and the guest UID differs,
publication uses the caller's effective UID and GID. A guest-root file thus
becomes an ordinary project file. Batch verification and Prepared recovery
derive the same ownership from the source and caller. Run recovery with the
same credentials. Source observations and target conflicts still compare
the original fingerprints, including ownership.
Malformed identities and non-missing identity-read errors fail review/planning;
Prepared execution/recovery preflights the upper identities before restoring
backups or writing any target. This requires exclusive upper ownership, not a
promise of atomicity against concurrent upper modification.

**Raw snapshot copies instead retain physical metadata and both controls** so
reopening preserves backing access and identity. `copy_snapshot_metadata`,
`snapshot_overlay_upper` and `restore_overlay_upper` do not translate identities
or filter private controls; failure to publish a control is propagated. These
are distinct copy contracts, not a blanket replacement of native copying.
`tests/private_backing.rs` covers initialization/reopen, parent and regular-file
copy-up, lower isolation, explicit defaults, control filtering, corrupt state
and raw snapshot metadata. Apply's temporary-directory regressions cover logical
review/publication, control removal, full raw snapshot/restore and fail-before-write
behavior for corrupt identities in fresh apply and Prepared recovery.
VM mutation regressions cover guest modes, chmod, access denial and control-xattr
protection. Native KVM stage tests never apply to the real host root.

## Physical lower immutability (conservative first version)

`backend::BackendAttachment::new_stable_namespace` separately registers a trusted
fixed logical revision whose private native projection can still grow. Exact-root
`stable_namespace` leases pin that backend and prohibit overlapping registrations,
but the producer still owns the projection directory lifetime. This never enables
physical lower metadata caching or makes placeholder bytes readable natively.
Consumers must keep policy/upper composition and reject unsupported snapshots.
Ordinary registration grants no stability; no contract is inferred from read-only
permissions, an arbitrary path, or a backend merely returning attributes.

Backend routing derives relative paths during component-prefix matching, selects
the longest matching attachment root, then validates its relative path without a
second prefix lookup. Invalid relative paths return EINVAL rather than falling back to
an ancestor backend. In-flight calls pin their selected attachment after the
registry lock is released. `tests/backend_routing.rs` checks raw path bytes,
nested-root retirement and a blocked read versus registration handoff through
the public backend functions.

Stable leases can return regular-file logical object/length identities for an
independent guest content cache; these are revision-scoped and never native
placeholder inode proofs. `ReadOnlyBackend::read_into` delivers verified chunks
to a synchronous borrowed sink (partial verified bytes may remain on error).
An explicitly stable producer can separately advertise direct-copy capability:
Core fills only its private temporary upper, validates complete length and source
receipts, then applies the existing metadata/publication path. Capability defaults
off; native/legacy materialization stays unchanged. An error cannot publish a
partial upper and does not mark lower placeholder content complete.

`LayerMutability::{Mutable, Immutable}` is the shared contract. Build a layout
with `OverlayLayout::with_lower_mutability(Vec<LayerMutability>)`; entries match
`lowers()` in highest-to-lowest priority order. Empty means all mutable for old
callers; nonempty length mismatch is `InvalidInput`. `lower_mutability()` returns
the validated declarations. Immutable is a caller promise that contents,
metadata, namespace, physical ancestors, mount identity and all hardlink aliases
stay stable for the entire overlay lifetime. A read-only mount or content-addressed
pathname does not prove this. `frozen_baseline` only changes baseline observation
semantics and never infers this promise.

New host/VM mount APIs default to Immutable and resolve that declaration before
Core construction. Low-level Core constructors and legacy saved empty lists
retain mutable semantics; runtime transparent rootfs/live workspaces explicitly
pass Mutable. No source is inferred immutable from a read-only path or apply policy.

By default, only successful physical immutable-lower metadata/path/parent identity
results are cached, scoped to one Core owner and keyed by lower index and relative
path. `PVISOR_IMMUTABLE_LOWER_NEGATIVE_CACHE=1` additionally caches a checked
physical `MissingLeaf` for an eligible immutable lower, retaining its parent
identity vector. Unset or `0` keeps this experiment disabled; other values fail
with `InvalidInput` before upper/work/journal creation. Disabling the positive
immutable-lower cache also disables this extension. A negative hit continues to
later lowers; every request still checks upper, whiteouts, opaque markers, higher
mutable layers, policy and journal observations. It cannot hide a later mutable
or upper creation, and never grants authority to a future operation.
This lower cache never retains merged winners/absence, unavailable parents,
errors, directory inventories, upper, whiteouts, opaque probes, policy,
hardlink authorization or read/preimage observations. Every request still walks
merged prefixes and higher mutable layers. A live target still needs a first
observation even if the caller promises an immutable physical lower. A distinct
immutable baseline instead supplies fingerprints at checkpoint or seal. Keep
its lease until all stages and branches referencing it are retired.
The mutex-protected cache retains at most 4096 entries, clears on capacity, and
bypasses keys whose root plus relative path exceed 4096 bytes or whose relative
path exceeds 256 components (bounding parent identity storage too). First misses
collect complete parent identities; this can cost more than an uncached shallow
stat. No kernel TTL, KEEP_CACHE or content caching policy changes are made.

For same-artifact/same-input A/B, keep the immutable declarations identical and
set `PVISOR_DISABLE_IMMUTABLE_LOWER_CACHE=1` in the serving host process before
Core construction for the uncached control. Unset it for caching. This only
disables optimization, not the caller's contract. `PVISOR_FS_PROFILE=1` emits
`overlay-core` measurements: `immutable_lower_cache_hits`,
`immutable_lower_cache_misses`, `immutable_lower_cache_evictions` (in `units`),
plus existing `layer_parent_stats`, `layer_leaf_stats` and mount identity counters.
Misses include uncached absence/errors; mutable/disabled/bound-bypassed probes
are not cache misses. Profiles are diagnostic, not performance acceptance.
Each eligible miss is also classified in `units` as
`immutable_lower_cache_misses_present`, `_missing_leaf`, `_unavailable_parent`
or `_error`. These partition misses without treating a missing physical parent
as a proven permanent absence. `immutable_lower_negative_cache_hits` counts
physical MissingLeaf hits separately; they are also included in the general
`immutable_lower_cache_hits`. Each Core emits an
`immutable_lower_negative_cache_enabled` measurement with units `0` or `1`,
including the zero value, describing its effective construction-time setting.
Positive and negative entries share all existing capacity/path bounds. The
experiment changes neither guest negative-dentry TTL nor the number of guest
LOOKUP requests. Creating a formerly missing name inside a declared immutable
physical lower violates the caller contract; discard that owner and construct a
new one for a new baseline rather than expecting this cache to observe it.
Each environment-enabled profile emits `pvisor-fs-profile-start` once at owner
construction with its PID, component and instance. Complete diagnostic coverage
requires final cumulative records for the entire registered set and all expected
component families. A missing instance is unknown work, never a zero request count.
Legacy logs without registration remain partial evidence. Disabled profiles and
explicit in-memory test profiles emit no registration.
The [owned-lower host FUSE experiment](https://github.com/DeepLinkNext/pVisor/blob/555e750105e8072e0b85030dfb36226c66dae206/benchmark/pvisor/IMMUTABLE_LOWER_CACHE_REPORT.md)
records same-contract cache-off/on engineering measurements; it does not establish
OCI/VM performance or review-journal costs.

`tests/lower_immutability.rs` covers contract validation, external live changes,
mixed precedence, upper mutations, hardlink denials, capacity and disabled control.

## Explicit exclusive-upper absence experiment

`metadata_for_backing_lookup_optional(rel)` on Core and `FilesystemService`
returns `Ok(Some(BackingResolution))` for the same checked positive resolution
as `metadata_for_backing_lookup`, or `Ok(None)` only after a successful merged
absence check and successful required absence-observation publication. Policy,
alias, traversal and journal errors surfaced by the existing resolver retain
their original order and errno, including exclusion/journal ENOENT. That resolver
already interprets a backend NotFound as physical-candidate absence: the original
method returns ENOENT while the new method may return None after observation.
EIO/permission backend errors remain errors. Thus None does not prove permanent
physical or remote absence; a caching adapter must separately exclude or own
backend projections. Neither result reserves a namespace or
authorizes a future operation; adapters own any additional caching contract.

`FilesystemService::validate_exclusive_upper_namespace()` reuses the canonical
upper/preimage separation check without enabling a cache or changing its
configuration. Equal, ancestor/descendant and symlink-alias overlap is rejected.
`backend::attachment_overlaps(canonical_root)` reads the attachment registry
without invoking backend metadata/materialization, including for missing paths.
Both ancestor and descendant attachments count; relative/parent-component input
is invalid. Its result is instantaneous, not an attachment lease: a caching
adapter must independently forbid new overlapping attachments for its entire
owner lifetime. `tests/checked_backing_lookup.rs` exercises the optional result,
successful observation, native/backend/journal errors, policy/exclusions,
read-only overlap query and validation without implicitly enabling Core caching.

`FilesystemService::configure_exclusive_upper_absence_cache(bool)` is a
once-before-requests preference, disabled by default. It does not expand the
ordinary Core/HOST upper-ownership contract. The admitting adapter must guarantee
that upper namespace and directory-permission mutations use one exclusive
operation lock, with all cached queries holding its matching shared lock. Upper
root/physical ancestor/mount identity must stay stable for that owner. External
writers, lazy upper projections and hidden shared-operation namespace mutations
are unsupported. Existing descriptor-bound regular-file I/O may overlap if it
cannot change namespace or directory traversal permissions. The VM adapter owns
its explicit exclusive-upper preference and platform permission checks; physical
upper caching does not require immutable lowers or guest cache negotiation.

After acquiring the exclusive lock, hold
`FilesystemService::upper_namespace_mutation()` until publication, failure
cleanup and cancellation finish, then drop this opaque guard **before unlocking**.
It takes no adapter lock and drains no I/O. Construction suspends and clears the
cache; drop clears again and resumes the configured preference, even after a
partial failure. Enabled-owner mutation guards must not nest. Disabled owners
accept a no-op guard. Snapshot capture/restore and teardown follow the same
exclusive protocol. Cache state is private to one owner and is never serialized.
`exclusive_upper_absence_cache_enabled()` reports the configured preference,
including during temporary mutation suspension.

Enabling canonicalizes both upper and preimage directory paths and rejects equal,
parent/child or symlink-alias overlap with `InvalidInput`: read observations may
create journal names under a shared operation lock. A failed initial validation
leaves caching disabled and unconfigured. Disabled configuration preserves old
layouts. Reconfiguration is `InvalidInput` and preserves the prior preference.

Only the physical upper probe in merged component resolution retains
`MissingLeaf` or `UnavailableParent`. Complete successful parent identities up
to the missing leaf/unavailable ancestor are collected without request-local
prefix shortening and restored on hits. Entry attributes, errors, merged winners
or absence, policy, alias authorization, whiteout/opaque probes and journal
decisions are never retained. A MissingLeaf hit still checks whiteout/opaque
markers and later lowers. Mutex-protected entries are bounded to 4096, clear on
capacity, and bypass root-plus-relative paths above 4096 bytes or relative depth
above 256 components. Epoch checks reject insertion across any mutation boundary.
Guest metadata TTLs and data caching are unchanged.
Cache hits copy parent identities only when the request asks for them. Misses
retain a second vector only when both cache publication and evidence output need it.

Profiles retain explicit `exclusive_upper_absence_cache_enabled` units `0`/`1`.
`exclusive_upper_absence_cache_hits` partitions into `_hits_missing_leaf` and
`_hits_unavailable_parent`; `exclusive_upper_absence_cache_misses` partitions into
`_misses_present`, `_misses_missing_leaf`, `_misses_unavailable_parent` and
`_misses_error`. Disabled, suspended and bounds-bypassed probes are not hits or
misses. `_evictions` counts capacity clears; `_invalidations` counts enabled-owner
mutation begin/end clears, one each even if the map is already empty. Counts are
software-query diagnostics, not elapsed time or disk I/O.

## Copy-up and truncation

The compact log acquires a nonblocking exclusive file lock once at open and
retains it until drop. Competing writable handles/processes, including hardlink
aliases, get `WouldBlock`. Open replays and validates the log, repairs only an
incomplete tail and persists the recovered prefix. The owner then uses its
in-memory index without per-operation file locks, binding checks or external
tail refresh. Keep backing bindings stable and close the writer before sealing.
The compact log uses the existing length-checked PVR2 frames with the
`pvisor.observations/1` header. Each frame carries one first observation.
Duplicate paths and previous compact log headers fail validation. The separate
per-path format also supports sealing. A sealed journal rejects writer opens.

Read-only log observers take no writer lock and neither repair nor sync. They
read a complete prefix, which may be stale; incomplete final frames are ignored,
complete corrupt frames still fail. Sealing requires a complete log after writers
have stopped. Read observations are not a snapshot or durable completion proof.

Compact frame lengths are decoded once from the fixed-size header.
Private regressions cross the 1-byte/4-MiB record bounds with 8–12 available header
bytes and corrupt each known complement byte. Read-only observation and sealing
checks never change bytes; writer recovery truncates only a valid incomplete tail.
Invalid lengths/complements preserve the complete file and release writer ownership
on error, allowing explicit repair and retry without changing earlier observations.

A repeated compact-log read can use the owner's published membership to skip
pre-publication resolution. Every request still resolves the live merged path
and checks policy, hardlink aliases and symlinks. Both formats retain process-local
journal locking around missing-entry checks and publication, releasing it during
fingerprinting. Compact same-path captures share temporary admission; unrelated
paths proceed. The first publication wins and durable promotion syncs that winner.
Capture failure publishes nothing; append/sync failure poisons the handle until
reopen. Pending paths are released on success and failure; fingerprints are never
cached. `coalesced_fingerprints` counts skipped captures after same-Core publication.
Shared-Core concurrency and apply-conflict coverage remains for both formats.
Legacy durable-membership state is valid until that owner closes too: apply
consumption starts after owner teardown, and a new owner observes the next
generation. Concurrent requests still arbitrate first publication on one owner;
a non-durable losing read does not invalidate a durable winner's membership.

On Linux, the internal
`failed_sync_retains_staged_candidates_and_reopen_promotes_complete_frames`
regression injects `EBADF` through the private sync seam using an `O_PATH`
descriptor for the owned log inode, after Core has accepted staged bytes and a
later complete observation awaits sync. The original writer stays locked and
writable. Repeated sync, observation/promotion and consumption calls reject the
poisoned owner without altering frames or existing candidates. Drop/reopen drains
and adopts the complete observations; Core retry and another reopen retain the
original baselines and staged bytes. This tests explicit sync-error handling,
not device failure, partial writes, power loss or Core-level fault propagation.

The internal `preimage_publication_directory_race_preserves_candidates_and_reopens`
regression inserts a small owned nonempty directory at a legacy preimage's final
name after the missing-entry check, after another file's staged bytes have been
accepted. Both read-observation rename and durable mutation link publication
reject the invalid winner. Repeated public copy-up calls propagate the error
without publishing the new candidate, consuming existing staged bytes, modifying
host sources or removing the obstruction. Failed publication cleans its temporary
entry; removing only the fixture obstruction permits retry and owner reopen with
both original baselines retained. This is deterministic private-seam scheduling,
not process interruption, compact-log failure, or a device/fsync fault.

`FilesystemService::prepare_copy_ups(paths, truncate)` prepares durable baseline
observations and regular-file bytes without publishing upper entries or changing
hardlink groups. Physical hardlink aliases share one prepared copy but retain
per-path observations. `use_prepared_copy_ups` installs opaque receipts for one
serialized operation; its guard cancels unused copies on drop. Normal operations
retain their own policy checks, journal ordering and upper publication. The
adapter must serialize mutations throughout preparation, installation and drop;
metadata queries may continue. Receipts belong to one Core owner (foreign
installation is EINVAL, overlapping installation EBUSY), and changed mutable source
identity/size/mode/ownership/link count/mtime/ctime fails consumption with EAGAIN.
Remote read-only projections use their logical attributes for nlink/ctime:
projecting another native cache alias must not look like a content mutation.
Backing identity and content metadata still have to match. This checks observed
changes rather than locking external mutable lower writers.

Preparation resolves each candidate once, sharing metadata with the hardlink
query. An Immutable selected lower reuses that metadata and skips repeated source
stats before/after copying and at publication. Mutable sources retain fresh
validation. Receipts still check owner, selected source identity and truncation;
namespace selection, permission checks, baseline observations and apply conflicts
are unchanged. `copy_source_revalidations` counts mutable source rechecks; the
immutable path performs none, including with metadata caching disabled.

Preparations use exclusively created random private directories in work, or
upper when work is absent. A batch shares one directory descriptor across all
receipts, so large directory renames do not consume one FD per file. The held
descriptor prevents directory identity reuse during cleanup. Names are hidden
from merged enumeration; cleanup never
adopts unrelated reserved-looking paths. Cancellation/failure may retain journal
observations, and interruption can leave private directories for manual recovery.
Review/apply ignore reserved copy-up directories instead of interpreting them as
deletion whiteouts; ordinary file whiteouts keep their deletion semantics.
They do not adopt or sweep those leftovers.
The host adapter reserves cache pending before preparation and owns request
ordering; VM callers retain their ordinary copy-up path. `copy_up_prepare`
profiles prepared byte work, while `copy_up_bytes` counts both serving paths.
Ordinary copy-up also cleans a temporary entry only after successfully creating
it. A name collision fails without deleting the pre-existing file, symlink or
directory; retry may use a fresh name. Failure cleanup removes only an owned
empty directory, never recursively sweeps a reserved-looking tree.
`tests/prepared_copy_up.rs` checks publication, cancellation, source changes,
owner isolation, hardlink reuse/deduplication, remote projection aliases,
truncation, baseline ordering and 300-file publication with a 48-FD limit.

Fresh regular-file copy-up for `O_TRUNC` can omit the content copy only when the
source has one link. Baseline preimage capture and journal ordering precede
upper publication. Existing uppers and shared hardlink inodes keep the normal
path; adapters perform the actual open and truncation after inode/handle
rebinding. `metadata_with_copied_hard_link(rel)` returns physical metadata and
optional surviving copied-up hardlink metadata from one checked resolution.
The group belongs to the Core owner and survives adapter FORGET
or inode reclamation; no adapter inode/canonical path is proof of content identity.
The query follows tracked upper renames/removals, propagates policy/I/O errors,
and does not materialize aliases or alter generic `metadata()` resolution.
HOST FUSE uses it to bind late aliases and select current inode attrs after
recursive materialization, including when the canonical node path is still lower.
Host LOOKUP, path-based
GETATTR and READDIRPLUS share this result within the request; mutations still
perform their own validation and publish aliases before returning upper attrs.
The fresh single-link O_TRUNC path skips the copy. Live baselines still require first-touch hashing.
Baseline capture and content copying are separate: any descriptor-bound fingerprint callback must
prove baseline/source identity and preserve first-observation publication
races, composed lowers, remote backing and hardlink ordering.

## Apply inventory and publication

Every publishable stage owns a `preimages/` directory. Under the stage lease,
`stage::begin` creates it exclusively. `stage::resume` requires a matching
persistent policy, a verified baseline and a durable seal before consuming
that seal. Stop all writers and call `stage::complete` before reuse. Apply
requires an original state for every selected path, including deletions.

Workspace supplies one path lookup for classification, selection and conflict
checking. The source depends on the apply baseline at the bottom of the stack.

* A live target or a distinct lower without a stability promise keeps the
  first observations in a journal. The ChangeSet at `preimages/sealed-v1`
  binds that journal by digest.
* A distinct baseline declared `LayerMutability::Immutable` binds the canonical
  root, device and inode, target path and index reference in a checksummed
  `preimages/workspace-v1`. Sealing publishes this binding and the ChangeSet
  atomically. Mixed journals, a changed source or a bad index block use. The
  source owner must keep the tree and its aliases unchanged. Device and
  inode checks detect root replacement. In-place edits violate the lease
  and can leave indexed fingerprints stale.

The immutable writer holds a nonblocking exclusive lock on the existing
`durability-v1` file. This inode stays stable across manifest rotation.
A competing writer or persistent seal returns `WouldBlock` until the writer
drops. Inspection takes no writer lock. The caller still holds the stage
lease and quiesces all writers before capturing a live checkpoint.

The immutable writer performs no first-touch logging. Import calls
`encode_workspace_index` with verified regular-file digests and binds the
result through `OverlayLayout::with_workspace_index`. Each raw name points to
one inode state. Hardlinks share that state. Binary search resolves exact names
and prefix ranges enumerate displaced descendants. A miss checks native case
and normalization aliases against the pinned tree. The owner keeps the index
and tree available through audit and recovery of all descendants.

Without a complete import, the first quiesced checkpoint or seal builds one
full index at `preimages/baseline-v1`. A file-only receipt can supply the
digests. Otherwise this reads every regular inode, including unchanged files.
Descendants hardlink the read-only index or copy it across devices. A corrupt
bound index fails closed. The reader verifies the serialized index before
decoding it in memory. It caches one verified generation up to 64 MiB encoded,
keyed by digest, file identity, length and change and modification times.
Larger indexes up to 1 GiB are decoded on each new handle.

An active checkpoint retains path keys and subtree flags for inspection.
Once sealed, the ChangeSet supplies these directly. `load_preimages` resolves
the required names, ancestors and displaced subtrees on demand. The ledger
refers to rows by index digest and position, preserving alias spellings.
Absences and post-publication directory states have no original row and stay
inline. The mutable host and proposed upper require separate integrity checks.

Both seals use a `pvisor.stage.changeset/1` header and SHA-256 checksum.
The ChangeSet fixes a generation ID, raw paths, operations, types, payload
digests and hardlink membership at completion.
Review of a sealed inventory reads the manifest and ledger without walking the
workspace. Preview, execution and Prepared recovery check selected payloads.
Link groups are bound by their member paths so a checkpoint copy may allocate
new inodes. The old constant completion marker is rejected. Losing the seal
blocks publication. Live and ephemeral inventory still inspect the upper.

Only the last batch may be pending. Prepared binds the generation, target and
upper directory identities, selection, scope and preimages. The ledger records
where decisions for this ChangeSet start. A newly sealed generation can propose
a previously accepted path again after writer resume. Sealing a stage with an
active ledger source is rejected to prevent resurrecting accepted names.
TargetApplied and Committed subtract whole dependency-closed selections from
the proposal, including all operations at each selected path. TargetApplied recovery never rewrites the host.

### Immutable workspace and remaining views

The lease protects the stopped upper and workspace metadata. Admission,
checkpoint and writer reopen verify the seal. Partial acceptance leaves the
sealed baseline intact. A new edit based on a stale frozen lower can still
conflict with a previously accepted edit.

Ordinary and project-scoped batches share one state machine. The target scope
controls validation and publication. The same transitions run on recovery.

| Durable phase | Evidence | Next action |
|---|---|---|
| Prepared | Selection, scope, original target, upper and journal identities, selected preimages | Reconcile publication receipts and publish outstanding names |
| TargetApplied | Confirmed target and affected directory fingerprints | Finish stage metadata and commit without touching host contents |
| Committed | Accepted paths and effective directory baselines | Retire owned backups |

The ledger checksums the workspace identities, committed decisions, directory
updates and any in-progress resume. Only commit releases observations for
accepted paths and collapsed descendants. A remaining child still needs its
parent's published fingerprint. `load_preimages` derives this effective view
from the original observations. No tombstone or directory update enters the log.

Partial acceptance leaves the upper intact. Review and recovery select the
remainder from the ChangeSet and ledger. Treat the raw upper as private backing
because it can still contain accepted names. Full acceptance retires it after
the durable Applied decision. Unselected payloads and accepted bytes share the
original stage's lifetime until resume, full acceptance or discard.

* Read-only inspection after partial acceptance owns a temporary filtered tree
  for the lifetime of its mount.
* Exclusive `stage::resume_at` reserves private siblings for the remaining
  upper and journal. It records both pairs of device/inode identities before
  building either view. The upper reuses leaf inodes and restores directory
  metadata bottom-up. The detached seal carries the index reference and
  effective directory overrides or binds a fresh compact journal.
  Each exchange syncs its parent before retiring the displaced directory.
  The detached seal is published last. A retry checks each pair, finishes any
  interrupted retirement and clears the old projection before consuming the
  seal. A mismatched identity blocks recovery. This requires stage storage
  with hardlinks and directory exchange. The two names switch separately
  under the exclusive stage lease.
* `ImmutableWorkspace::capture` validates a stopped source or drains a quiesced
  live source once. Keep the lease and exclude writers through export.
  `checkpoint` and `branch` share the same writer. It copies only remaining
  entries and their required parents, preserves internal hardlink groups,
  carries forward the effective baseline and seals a new generation using
  verified payload digests. Writable children own private upper inodes.
  No source ledger or accepted observations travel
  with the child. The owner publishes the enclosing directory after success
  and cleans up unpublished outputs on failure.

The workspace freezes the proposal and its conflict evidence. External lowers
and the apply target remain subject to their original mutability contracts.
A checkpoint or writable branch still costs a traversal of the remaining
payload and a private tree. Partial apply defers this cost to readers needing
a filesystem view.

Compact journals record the confirmed byte boundary in each pending batch.
Only recovery of that batch can trim an incomplete append beyond the boundary.
A lost prefix, any extra complete frame or a missing journal blocks recovery.
Preview and ordinary stage admission remain read-only and require a complete log.
Raw snapshot restore requires disjoint source and destination trees. Keep
both paths stable during the copy. A destination symlink is rejected.

### Local storage cost diagnostic

Run `CARGO_PROFILE_RELEASE_LTO=false cargo run --release --locked -p pvisor-overlay-core --example workspace_cost -- 64 4096`
and repeat with `8 1048576`. The example emits file count, bytes per file
and microseconds for seal, one acceptance, ten inventory reads, checkpoint,
branch and writer resume. The last column measures the compact log size change
in bytes across acceptance. It checks visibility, child write isolation and
the reopened journal. Each sample uses a fresh compact checkpoint-durability
stage of added files. Timings exclude fixture creation, VM, mount, CLI,
runtime metadata publication and subsequent workload operations.

#### Complete immutable workspace index

Run the example with `64 4096 indexed`, `8 1048576 indexed` and
`8 4096 indexed 512`. Repeat with `snapshot` for an immutable lower without
an import receipt. The fourth argument sets total file count. All changed
files are copied up and overwritten. Each run accepts one file, reads the
remaining inventory ten times, checkpoints, branches and resumes the writer.
The example checks visibility, isolation and reopened evidence.

The control is the working tree saved immediately before this change. Both
builds use the same harness with the respective receipt APIs, matching locked
dependencies and release settings with LTO off. On arm64 macOS 27.0.1 and APFS,
each configuration ran one warm-up pair and ten alternating measured pairs.
[Raw results](examples/workspace_index.csv) include warm-up pair zero.
Times are medians in milliseconds. Stage time sums write, seal, acceptance,
ten reviews, checkpoint, branch and resume per run before taking the median.

For `indexed`, setup measures encoding, writing and hashing the shared receipt
given trusted file digests. The control encodes file digests alone. The new
encoder also reads metadata. Neither measures source import, whole-tree audit,
VM startup or mounting. For `snapshot`, the first seal includes initial index
construction. Private bytes sum file lengths under `preimages/` after sealing,
excluding the shared index. Ledger bytes are measured after resume. Shared bytes
count one index and exclude the control's separate native inventory, so they
cannot establish the total footprint of a managed base.

| Mode | Changed / total | Version | Setup | Seal | Stage | Stage + setup | Private B | Ledger B | Shared B |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| indexed | 64/64 × 4 KiB | before | 0.10 | 20.86 | 314.45 | 314.55 | 39786 | 1856 | 4118 |
| indexed | 64/64 × 4 KiB | after | 1.40 | 19.59 | 300.48 | 301.88 | 18439 | 1229.5 | 20856 |
| indexed | 8/8 × 1 MiB | before | 0.09 | 21.26 | 255.55 | 255.63 | 5458 | 1858 | 534 |
| indexed | 8/8 × 1 MiB | after | 0.29 | 20.87 | 240.16 | 240.50 | 2788 | 1231.5 | 2887 |
| indexed | 8/512 × 4 KiB | before | 0.15 | 16.06 | 209.89 | 210.04 | 5434 | 1855 | 32790 |
| indexed | 8/512 × 4 KiB | after | 9.85 | 16.96 | 205.85 | 215.30 | 2768.5 | 1229.5 | 166313 |
| snapshot | 64/64 × 4 KiB | before | 0.00 | 20.71 | 306.75 | 306.75 | 39620.5 | 1856 | 0 |
| snapshot | 64/64 × 4 KiB | after | 0.00 | 29.87 | 314.82 | 314.82 | 18398.5 | 1230 | 20856 |
| snapshot | 8/8 × 1 MiB | before | 0.00 | 25.90 | 245.24 | 245.24 | 5315.5 | 1858 | 0 |
| snapshot | 8/8 × 1 MiB | after | 0.00 | 32.90 | 255.06 | 255.06 | 2744.5 | 1231 | 2887 |
| snapshot | 8/512 × 4 KiB | before | 0.00 | 16.93 | 204.04 | 204.04 | 5297 | 1855 | 0 |
| snapshot | 8/512 × 4 KiB | after | 0.00 | 38.60 | 229.59 | 229.59 | 2715.5 | 1230 | 166313 |

Private metadata shrank by 48–54% and the one-file ledger by about 34%.
The first-touch log was already empty in both controls. With a prepared
index, median stage time fell 1.9–6.0% and the new build won nine of ten
pairs for each input. Most of the improvement came from writer setup and
copy-up. Checkpoint and branch times were mixed.

Sparse changes expose the cost of indexing every name. With 8 of 512 files
changed, including receipt setup raised the indexed median from 210.04 to
215.30 ms. Without a receipt, the first seal went from 16.93 to 38.60 ms
and total time rose 12.5% across the medians. The latter path also allocated
166,313 shared bytes for this small change. Reuse the prepared generation
when creating multiple stages. The sample does not measure cold filesystem
caches or multi-process contention.

Source counts compare the touched Rust files against the same saved control,
including runtime integration. Excluding blank lines, line comments and test
blocks, production grew from 13,567 to 14,194 lines (+627). Unit and integration
tests grew by 304 lines and the example by 25. The new code covers full index
construction and validation, baseline resolution and ledger references.
The shorter `apply/workspace.rs` also reflects moving baseline ownership to
`apply/baseline.rs`.

#### Earlier comparison of sparse workspace baselines

This historical comparison predates the full index and uses the earlier CSV layout.

Use the same example with a third argument, `snapshot` or `indexed`.
Both copy up and overwrite existing files against a distinct immutable lower.
The indexed case uses a SHA-256 receipt created before timing. Write includes
stage initialization, receipt binding and all copy-ups. Each sample accepts one
file, reads the inventory ten times, checkpoints, branches and resumes. Metadata
bytes sum file lengths under `preimages/` immediately after sealing, including
the policy, seal and any log. They exclude the shared import receipt, ledger,
upper and filesystem allocation overhead.

Both builds use the same example, dependencies and release options with LTO
disabled. The control uses the working sources saved before the baseline change.
Unrelated concurrent image work is excluded from both. On arm64 macOS 27.0.1
and APFS, each configuration ran one warm-up pair and ten measured pairs with
alternating order. [Raw results](examples/workspace_baseline.csv) include pair
zero. Times are medians in milliseconds. Total uses the median of per-run sums.

| Input | Index | Build | Write | Seal | Accept | Review ×10 | Checkpoint | Branch | Resume | Total | Metadata bytes |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 64 × 4 KiB | No | Before | 35.67 | 19.66 | 73.29 | 1.03 | 52.01 | 50.28 | 63.92 | 284.18 | 42322 |
| 64 × 4 KiB | No | After | 35.37 | 20.23 | 74.09 | 2.73 | 50.43 | 47.25 | 51.40 | 290.23 | 39619.5 |
| 8 × 1 MiB | No | Before | 31.81 | 19.57 | 78.69 | 0.50 | 21.99 | 27.47 | 57.64 | 243.00 | 5605 |
| 8 × 1 MiB | No | After | 28.34 | 22.12 | 74.61 | 1.06 | 18.52 | 23.25 | 59.06 | 224.39 | 5326.5 |
| 64 × 4 KiB | Yes | Before | 33.93 | 20.76 | 75.53 | 1.11 | 55.40 | 50.78 | 62.25 | 312.26 | 42320 |
| 64 × 4 KiB | Yes | After | 42.44 | 19.91 | 73.89 | 2.64 | 49.08 | 45.81 | 67.96 | 306.94 | 39770 |
| 8 × 1 MiB | Yes | Before | 28.40 | 20.44 | 83.11 | 0.52 | 22.42 | 26.58 | 60.32 | 238.91 | 5607.5 |
| 8 × 1 MiB | Yes | After | 38.19 | 21.46 | 81.46 | 1.21 | 20.42 | 24.33 | 58.23 | 247.50 | 5452 |

Across every pair, the separate log fell from 24,056 or 3,006 bytes to zero.
The manifest still stores path fingerprints and proposal metadata. In a separate
`PVISOR_FS_PROFILE=1` run on eight 1 MiB files, the unindexed writer's
`fingerprint_bytes` fell from 8 MiB to zero. The first checkpoint or seal now
reads uncached baseline content in this mode. Both indexed builds reuse import
digests. Host validation and verification of the proposed upper still read data.

Checkpoint and branch medians fell in all four samples. Inventory reads now
decode the baseline together with the ChangeSet. Ten reads took an extra
0.56–1.70 ms. Indexed startup includes a second atomic manifest publication
when the receipt is first bound. Write medians in that mode rose by 8.51 and
9.79 ms. The full sequence was faster in 23 of 40 measured pairs. Median
changes ranged from 7.7% faster to 3.6% slower. These local samples show no
consistent overall speedup.

#### Earlier comparison of eager and on-demand storage

These older samples end at branch creation and exclude writer resume.

Local arm64 macOS on APFS, release builds, one warm-up and seven measured
pairs per size, alternating order. The earlier binary used eager upper exchange,
a raw journal copy and reseal for checkpoints, then two raw copies for a branch.
[Individual samples](examples/workspace_cost.csv) include warm-up pair zero.
Medians in milliseconds follow. Total is the median of per-run sums.

| Input | Storage | Seal | Accept one | Review ×10 | Checkpoint | Branch | Total |
|---|---|---:|---:|---:|---:|---:|---:|
| 64 × 4 KiB | Eager | 25.06 | 141.90 | 1.88 | 364.30 | 291.05 | 834.94 |
| 64 × 4 KiB | On demand | 31.19 | 90.11 | 1.52 | 96.33 | 108.01 | 348.08 |
| 8 × 1 MiB | Eager | 18.47 | 99.00 | 0.51 | 84.29 | 58.07 | 265.26 |
| 8 × 1 MiB | On demand | 17.83 | 83.07 | 0.54 | 38.36 | 42.87 | 183.01 |

Checkpoint and branch times fell in both samples. The small-file seal median
rose 6.12 ms and one new seal took 335.90 ms. Background builds and device
drain latency varied. These observations cover one machine and omit the
deferred writable reopen. They do not predict end-to-end execution times.

#### Earlier comparison of immutable first observations

Both builds use the on-demand workspace. The baseline is a snapshot of the
working sources immediately before this refactor. Both use the extended
`workspace_cost` example, identical dependency locks, independent release
build directories and LTO disabled. On arm64 macOS 27.0.1 with APFS, run
one warm-up pair and 20 measured pairs per size, alternating order.
[Raw timings and log byte changes](examples/immutable_preimages.csv) include
warm-up pair zero. The table gives medians in milliseconds. The last two
columns use per-run sums through branch and through resume, respectively.

| Files | Journal | Seal | Accept one | Review ×10 | Checkpoint | Branch | Resume | Through branch | Through resume |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 64 × 4 KiB | Mutable | 16.288 | 80.482 | 1.139 | 68.579 | 67.974 | 47.745 | 233.826 | 282.069 |
| 64 × 4 KiB | Immutable | 15.758 | 78.040 | 1.125 | 53.567 | 50.438 | 70.226 | 199.286 | 270.036 |
| 8 × 1 MiB | Mutable | 20.220 | 89.594 | 0.757 | 42.225 | 47.053 | 37.784 | 199.249 | 236.720 |
| 8 × 1 MiB | Immutable | 20.225 | 86.165 | 0.772 | 27.550 | 30.954 | 63.155 | 165.969 | 229.820 |

Acceptance grew the old log by 75 bytes in every run. The new journal stayed
the same size. This measures only the log. The ledger still records the batch.
Resume includes publishing a second directory for the new journal. Checkpoint,
branch and resume create the private files exclusively and sync the directory
before publication. The original live stage still publishes its seal atomically.

Checkpoint and branch were faster in all 40 pairs. Writer resume was slower
in every pair, adding about 22–25 ms to the two medians. Through branch, the
medians fell by 14.8% and 16.7%. Including resume, they fell by 4.3% and
2.9%. This sequence performs both exports before resume. It does not measure
a workload that reopens immediately after every acceptance.

### Apply failures

Apply and recovery errors after allocating an intent identity carry
`OverlayError::ApplyFailure`: `apply_id`, the last successfully written or
recovery-read `ApplyRecordState`, and the original source error. `None` means
intent persistence did not confirm success, not that no record is visible.
Prepared can already have partial target effects; a failed stage update can
already be visible. Retain the stage and reconcile through
`recover_pending_applies` under exclusive ownership. Committed cleanup errors
identify the completed apply and do not authorize replay over later host edits.
Admission errors before allocating an identity retain their ordinary variants.

Same-user processes sharing /tmp coordinate apply, recovery and discard
through a private lock directory independent of TMPDIR. Lock canonical paths
from root to target, then device/inode pairs in sorted order. Shared ancestor
locks and an exclusive target lock exclude overlapping trees while admitting
siblings. Recheck target identity and conflicts after waiting. Callers must
still hold the stage lease and stop writers. External writers and processes
in separate lock namespaces are outside this protocol.

Directory removal, rename/replacement, exchange and opaque materialization
validate physical descendants, including excluded names hidden from enumeration,
before publishing upper mutations. A hidden empty view is not authority to
delete the physical tree. A rejected parent operation leaves ordinary sibling
changes eligible for review/apply. Symlink targets are not traversed.

Apply planning and Prepared recovery independently check protected effects:
selected entries cannot affect excluded/denied paths, and whole-directory
replacement cannot contain reserved excluded paths. Denied descendants and
apply-selection exclusion globs are checked against the physical target tree,
including after restoring an interrupted replacement. Unsafe older stages fail
without silently dropping protection. This conservatively rejects replacement
of an ancestor of a reserved exclusion even when that excluded path is absent.

Ordinary lower metadata import filters the opaque control attributes recognized
by the merge algorithm. Other user xattrs are retained. Raw upper snapshots and
reopening an existing upper preserve legitimate control attributes.

macOS uses the same ASCII case-insensitive exclusion matching as the serving view.

Preview and execution collect current upper metadata to verify payloads,
logical identities and hardlink dependency closure. Ancestor closure includes directories
that must be created or converted from a non-directory, not independent metadata
changes on directories that already exist. Select an existing directory explicitly
to apply its staged metadata; selecting only a child leaves that metadata staged.
Existing upper directories are independent `Modified` candidates only when
logical mode/UID/GID or ordinary xattrs differ from the recorded first-touch
preimage, or when an explicit metadata-intent marker exists. Live inventory can
compare a structural parent without an observation against the visible lower.
That comparison never supplies a missing apply preimage. Private backing controls and
opaque control xattrs are not ordinary metadata differences. Incidental copy-up
and child-publication directory timestamps are not independent changes; review,
selection, preview candidates and post-apply remaining counts share this rule.
`prepare_metadata_change` records the reserved `ROOT_METADATA_NAME` marker for
all directories, not just the root, so explicit directory time operations remain
staged and restricted project apply still rejects them. Preparation can retain
intent even when the subsequent syscall fails. Historical non-root directory
mtime-only operations without a marker cannot be distinguished from incidental
timestamps and are not independent candidates; no operation history is inferred
from mtime/ctime. Raw snapshots retain both timestamps and intent markers.
Recorded existing-parent preimages remain conflict checks without becoming
publication dependencies. Child publication advances the effective parent mtime
in the ledger. Recovery tolerates this timestamp change and rejects parent
permission, ownership or xattr changes. Opaque-directory and
hardlink dependency checks remain unchanged.
For directory backup and installation, each rename captures the parent identity
and new timestamp through an open descriptor. Only those parents can use the
updated timestamp on the next check; the original metadata fences still apply.
The Linux `preview_existing_parent_conflicts_preserve_host_and_stage` regression
documents this conservative fence with legacy and compact journals, file and
directory-prefix selectors, sibling namespace changes and real metadata/content
conflicts. Editing an existing unselected sibling's contents does not itself
change the parent timestamp and does not block preview. These checks distinguish
current behavior from any future decision to admit unrelated namespace changes.
Host checks run again at publication. Remaining changes are derived from
the sealed generation and ledger, independently of physical reclamation.

### Concurrent host publication

Ordinary apply uses the same exchange operation for file replacement,
opaque directory replacement and conversions between files and directories.
Project-scoped apply shares the leaf protocol and keeps its narrower
admission rules. A new name uses exclusive rename. A pure deletion moves
the original into private storage. Existing names exchange with complete
candidates through held directory descriptors using Linux `RENAME_EXCHANGE`
or macOS `RENAME_SWAP`. Neither replacement nor compensation unlinks the
live name. An unsupported exchange, cross-mount operation or missing target
fails without a two-rename fallback.

The ownership receipt binds the claim name to the original and candidate
versions. Each version includes device, inode, mtime and fingerprint. A
directory digest also covers its sorted raw child names and their recursive
versions, including hardlink identities. Symlinks are leaves. Before replacing
a tree, apply checks that the journal covers the physical descendants.
A restored directory mtime cannot authorize dropping an unrecorded child.

Leaves use a claim in their parent and replacement trees use a private sibling
backup of the target root. Candidate and receipt enter the claim together.
A shared claim compares the live name and private slot with the recorded versions.
The original live with the candidate held permits publication. The reverse pair
identifies a completed publication. Recovery syncs and reuses installed objects
and their hardlink sources. Other pairings block replay. An unstarted leaf
still requires its baseline. Matching the proposed bytes alone grants no
authority to consume or replace a host file.

Before a leaf slot retires, a durable stage receipt binds the batch and path
to the installed version, including an explicit absence for deletion. Recovery
can retry an in-place reset to the baseline on the installed inode. Newly
created directories have identity receipts because adding children changes
their timestamps. These receipts survive through TargetApplied. Existing
directory metadata changes preserve unselected children in place.

The tree slot survives until Committed. Cleanup rechecks the displaced
version before retiring its entire claim by rename. Recursive deletion
then runs outside the recoverable name. An old descriptor write detected
during committed cleanup leaves the backup for inspection and the ledger
committed. Recovery never republishes the target in this state.

An exchange is unconditional. If the displaced original fails validation,
the publisher exchanges back only while the live version still matches
its candidate and verifies the returned entry before unlinking it. A
second edit may end up in the private slot. Preserve the stage and inspect
both names on conflict. A reader can observe a rejected candidate before
compensation. Leaf claims retain originals through later sibling writes.
Inside explicitly selected directories they retire before final permissions
and timestamps are set. An open descriptor can still write after retirement.

Before TargetApplied, the publisher compares selected host entries with
their desired state, checks deletions and hardlink groups, and checks
both sides of tree exchanges. It rechecks inode, size and
change/modification times after collecting the affected directory fingerprints. A conflict leaves
Prepared and the upper available. Previously published names may remain
visible. Recovery revalidates the batch, without unconditional rollback.
These checks cost extra file reads, directory syncs and temporary disk space.
They do not provide snapshot isolation, a multi-file atomic switch, or a
filesystem compare-and-swap against independent writers.

Entry publication exclusively creates a private random temporary directory;
reserved-looking host names are never cleanup authority. Interrupted copies can
leave these directories behind, and retries do not sweep them. Replacement
backups publish an initialized, synced ownership receipt by no-replace rename
before reuse or cleanup. Failed initialization cannot publish the apply ID;
abandoned private initialization siblings are not adopted or swept. Target locks
use the fixed `/tmp/pvisor-apply-locks-<effective-uid>` namespace across TMPDIR
settings and remain private, no-follow, single-link files. Legacy
backups without that receipt are retained and require manual inspection, not
automatic adoption. Terminal `overlay.json` publications are authoritative over
an older matching Run overlay identity/generation. While the apply ledger is
pending, runtime reads project the terminal state to block drop but retain the
original generation for recovery. Apply reconciles under the Session mutation/Run
lease and target lock, then publishes the new runtime fence only after ledger
commit. Recovery failures are errors, not `AlreadyApplied`. This does not make
`run.json` and the core ledger an atomic publication.

Drop refuses pending apply intents. It publishes `Discarded` in `overlay.json`
before removing upper or work data. A cleanup failure after that decision
does not restore the proposal: review excludes leftovers and apply refuses
them. Repeat drop on the same stage to finish cleanup and publish the Run
projection without advancing its generation again. A retry must not clean
a replacement workspace or undo already accepted target files.

Run the process-death matrix with
`mise run test -- pvisor-overlay-core pvisor-journal pvisor -- --lib -E 'test(process_death)'`.
It kills test children at atomic file publication, apply ledger, target,
view construction, exchange, discard and Run publication boundaries. Fresh processes reopen
the stage and repeat recovery; confirmed targets must retain later edits.
This tests process loss on a live filesystem, not power loss or a device
that ignores sync requests.

Private backup helpers require a named leaf and an explicit nonempty parent;
bare relative names are rejected before initialization. Generated apply backups
already use canonical parents. Receipt names and backup parents are checked before
cleanup, and destination parents before replacement renames. Existing directory
sync barriers still run and propagate errors. Private regressions cover path-byte
preservation, rejection before initialization, receipt refusal/repair and lock
ownership through drop; scoped fingerprints retain root, absence and no-follow
behavior without writing target or staged data.

Private `apply.rs` fixtures cover repeated Prepared recovery conflicts,
TargetApplied metadata failures and interruption before ledger commit in
both journal formats. They compare the original journal across acceptances,
check later host edits and verify that a new writer observes accepted paths
again. Process-death tests cover directory removal, a recreated host name and
both sides of the upper and journal exchanges.

Backup cleanup happens after ledger commit. Its failure remains an error, not
a warning or a rollback: committed recovery retries cleanup without replaying
target writes or consuming candidates again. If recursive removal fails after
unlinking the verified ownership receipt, cleanup exclusively recreates and
syncs that receipt through the still-held original directory descriptor. It
never overwrites a collision or authorizes a rebound pathname during receipt
restoration. The preceding pathname-based cleanup is not protected against all
concurrent hostile namespace changes. The non-root permission regression covers
both journal formats, later host edits and unselected candidates; a separate
fixture checks restoration collisions and rebinding.

This live-error repair does not close the process-death/power-loss window
between receipt removal and directory removal, or guarantee successful receipt
restoration. A failed write can leave an incomplete receipt that subsequent
validation rejects; a sync failure can leave a complete readable receipt that
later recovery accepts. There is no persistent sync-failed marker or new crash
protocol. Successful restoration preserves the original cleanup error, including
its raw errno. Failed restoration wraps that error, retaining its kind and both
error messages, but not its raw errno structure. Logical commit idempotence is
not a promise of exactly-once filesystem writes.

### Restricted filesystem-root apply

A canonical apply target of `/` supports ordinary file additions, modifications
and deletions without a backup beside the filesystem root. Per-leaf claims stay inside
existing target parents. The runtime/CLI must separately
require explicit `--rootfs`, effective UID 0 and root-controlled stage storage;
this low-level mechanism does not grant privileges or bypass ownership/locks.

Root-target planning rejects selected directory deletions, opaque/whole-directory
replacements, type changes involving directories and root-directory metadata
changes before publishing any new Prepared ledger or changing the target. Select
ordinary file paths separately to leave unsupported changes staged. In particular,
a staged `ROOT_METADATA_NAME` marker is not an implicit dependency of a selected
file: the file can apply while the marker and root metadata remain staged and the
target root's ownership/mode remain unchanged. Explicitly selecting `.` or using
`--all` still selects that root metadata and fails before ledger/target writes.
Creating new directories and explicitly updating non-root directory metadata
remain subject to the normal
preimage, dependency-closure, exclusion and access-policy checks. Opaque root
application remains unsupported.

Prepared and TargetApplied recovery rechecks these root restrictions before
restoring/replaying effects or switching the upper. Root transactions do not look
up, create, adopt or clean sibling replacement backups; unsupported older records
remain pending for manual inspection. Ordinary directory targets retain their
existing backup ownership, recovery and cleanup behavior. System directories on
other filesystems are not made transactional by this restriction.

This is not an atomic system upgrade or a multi-file transaction against other
writers. Stop concurrent writers. Selecting package files independently of their
package metadata can leave the system/package database inconsistent. Tests use
pure canonical-path classification and the same private root policy against
temporary-directory targets, never apply to the real `/`.

### Read-only preflight and project-scoped root stages

`plan_overlay_apply` remains the selection/dependency planner, not a conflict
check. Use `apply::preview_overlay_apply(record, lowers, selection)` for actual
preflight. It shares execution preparation: stage durability/terminal/immutable
admission, dependency closure, exclusions/policy, logical upper identity and
recorded target preimage validation. A pending Prepared **or TargetApplied**
record fails rather than being recovered. Preview takes no target lock and writes
no target, journal, overlay metadata or ledger; it neither repairs nor consumes
observations. Stop stage writers first. A successful preview is an observation,
not a reservation: execution checks again under the target lock. Legacy ordinary
apply retains its existing explicit execution-time implicit recovery behavior.

`apply::check_apply_inventory(record, boundary)` exposes only the shared global
admission checks for frontend inventory: sealed stage, mutable nonterminal target,
no pending intent, and (when scoped) a valid project binding with complete
preimages. It performs no selection/dependency or target-conflict checks and
does not authorize execution. This lets pickers refuse global failures while
still allowing users to adjust a conflicting selection; full preview and
execution remain mandatory.

`apply::CompiledApplySelection` owns path and glob matching, including ancestor
exclusions. Pickers use the same matcher as the planner. For a stopped stage,
`apply::ApplyInventory::read` supplies the classified changes for one request;
`preview` checks that same inventory in overlay coordinates. Keep writers
excluded and discard the inventory before publication. Execution and recovery
never accept a caller-supplied inventory as authority.

The returned `ApplyPreview` separates `selected` (requested matches after
exclusions) from `required` (implicit dependency entries). Their union is the
execution plan. `candidates` is the scope's full change list before selection and
exclusion filtering, including changes this restricted apply mode may not support.
All paths, including scoped results, remain in original overlay/root coordinates;
runtime is responsible for mapping them for project-relative display and input.
Empty `paths` and `includes` means all eligible changes even with nonempty
`excludes`; excluded ancestors exclude their entire subtree.

Linux root-target stages can use `preview_overlay_apply_scoped` and
`apply_overlay_selected_scoped` with an explicit `ProjectApplyBoundary`:

- `target`: the absolute project directory, necessarily equal to `/` joined with
  `overlay_prefix`; this is not an arbitrary destination override.
- `overlay_prefix`: the nonempty relative project prefix in the original overlay.
- `device`/`inode`: the durably recorded project directory identity.

**Runtime must validate this boundary against its durable stage/project record**,
not manufacture it from an apply argument or a newly observed replacement root.
These APIs require the original overlay target `/`; they do not grant privileges,
use sudo, or relax ordinary system-root apply admission. Complete first-touch
preimages are mandatory for scoped apply (no legacy apply-time baseline fallback).
The first implementation admits ordinary file additions, modifications and
removals, plus newly created supporting directories. It conservatively rejects
symlinks, special files, directory deletion/type replacement, opaque effects and
existing-directory/project-root metadata publication. Selecting an ordinary child
does not implicitly select existing-parent metadata. Dependencies must stay
strictly below the prefix: hardlinks crossing scope are rejected, never expanded
outside the project. Selection exclusions and overlay policy still take priority.
Children inside opaque directories cannot be accepted separately in rootfs or
project-scoped mode. Retain those directories staged or discard the remaining
changes; selecting their parent directory does not enable publication.
Scoped apply, like preview, refuses pending work; explicit global recovery must
complete it before preparing a new batch.

Scoped publication acquires each temporary entry's sync/hardlink FD **before**
installing final logical metadata, and syncs that held FD without reopening a
possibly unreadable pathname. File xattrs are copied while the temporary file is
owner-readable/writable, then final mode is installed through the held FD. Newly
added directories use their desired metadata with temporary owner `rwx` access
until every selected child is durable. Final directory metadata is installed
bottom-up, with xattrs copied before restricting permissions; a logical `0555`
new directory with children is supported, as is ordinary `0755` publication.
Prepared recovery accepts either final or this narrowly defined working mode
**only for added directories**, restores their working access top-down, replays
children, then performs the same bottom-up finalization. Existing-parent
permission/ownership/xattr fences are not relaxed.

Non-root preflight conservatively returns Unsupported for files whose logical
mode lacks owner-read permission (including private logical `0200` files), and for
new directories that lack owner read/search access or whose logical owner is not
the caller. These checks run in both preview and execution **before Prepared**:
private physical `0600` storage is not evidence that a published write-only file
can later be read and hashed during crash recovery. Supporting such files requires
a further recovery protocol, not merely fixing the publication-time fsync.
Recovery of older unsupported Prepared intents fails before target/journal writes
and leaves the intent pending for inspection; it does not chmod unreadable target
files to bypass preimage validation. No root privilege is requested or simulated.

Target access opens the project path component-by-component with
`O_DIRECTORY|O_NOFOLLOW`, checks the recorded device/inode, and holds directory
FDs. Descendant traversal uses the same no-follow opens; target operations use
single-component names beneath held proc-fd parents. Publication rechecks root
and parent bindings, never recursively deletes a target directory, uses no-replace
publication for new directories, and pins in-scope hardlink source inodes instead
of following mutable target names. Symlink/replacement rebinding fails closed.
This remains a non-transactional filesystem apply: stop concurrent editors,
namespace movers and other writers. FD anchoring does not lock out a writer
moving an already-open directory or creating new hardlink aliases, nor does it
turn multi-file application into an atomic transaction against hostile same-user
processes. Other platforms return Unsupported for project-scoped apply.

The original root-coordinate upper, journal and overlay record are never rebased
or copied into a temporary subtree. Private ledger schema **3** atomically records
the boundary by apply ID alongside a schema-3 scoped `ApplyRecord`; the shared
`ApplyRecord` DTO has **no new fields**. Ordinary records remain schema 2. Ledger
state updates retain every boundary; a scoped record missing its boundary fails
closed. Older core readers reject schema 3 rather than interpreting it as root
write authority. `recover_pending_applies` uses each recorded boundary for
Prepared replay and TargetApplied completion, checks identity/protection before
mutation or view publication, and preserves original root-coordinate paths
across partial acceptances. Project batches never create or clean system-root
sibling backups. After TargetApplied, recovery publishes stage metadata and
commits the ledger without repeating target writes.

`apply.rs` temporary-directory root-mimic regressions cover zero-write previews
(success, conflict, dirty stage, Prepared and TargetApplied pending), requested
versus supporting new directories, exclude-only selection/excluded ancestors,
cross-scope and in-scope hardlinks, deletions/unsupported types, partial multi-apply,
partially published Prepared recovery, interrupted TargetApplied metadata publication,
missing durable boundaries, and root/ancestor symlink or identity rebinding.
They never apply to the actual host `/`. Non-root permission regressions use
private logical `0200` files to check zero-write Unsupported preview/execution and
older-intent recovery admission, and logical `0444` files below new `0555`
directories to check fresh publication, working/final-directory Prepared recovery,
post-publication Prepared recovery, final modes, xattrs and control filtering.
These DAC-specific tests run as the real non-root caller (not under sudo); root
runs skip their bodies because root would mask the permission failures.

## Directory enumeration

Visibility enforcement validates the path and runs the file access check once,
then checks excluded prefixes without reevaluating the same access policy.
Directory filtering still hides denied entries; Ask/Warn enforcement, hardlink
checks and error precedence remain unchanged. No authorization decision is
cached between operations.

Host FUSE uses the service's names/type directory candidates and loads
attributes on demand for READDIRPLUS. Protected directory views validate
children at snapshot creation to hide denied hardlink aliases. See the host
adapter README for cookie and inode lifetime details.

Existing upper parents are checked with one no-follow metadata query during
create/copy-up preparation;
non-directories and I/O errors are not treated as absence.
Missing parents reuse checked resolution metadata instead of resolving and
statting the same source again. Directory enumeration reuses layer metadata and
collects whiteouts during its upper scan; it retains no directory snapshot across
requests. Attribute-bearing child queries still resolve fresh backing. Tree
operations use names only.

## Experimental parallel stage sealing

`PVISOR_STAGE_SYNC_WORKERS=2|4|8` in the supervisor opts into a bounded pool
for regular-file `sync_all` during `stage::seal`. Unset or `1` retains the
original serial traversal; other values fail explicitly. Journal validation and
persistence still finish first. All independent upper-file drains must succeed
and all workers must join before bottom-up directory drains, parent persistence
and atomic `sealed-v1` publication. Errors (including worker startup/panic) do
not publish a new seal. Explicit workload fsync and journal synchronization do
not use this pool. The caller still owns the stage lease and must stop writers.

`tests/seal_publication.rs` obstructs the final `sealed-v1` replacement with a
small owned nonempty directory after staged writes and compact-journal drain,
for checkpoint and strict policies. Repeated completion failures retain candidate
bytes/inode ownership, backing directories, policy and observations, and clean
the atomic writer's temporary entry. The invalid seal blocks writable reopen
and reuse. Removing only that obstruction does not establish completion:
an exclusively owned unsealed reopen can resume mutations, but reuse remains
rejected until completion succeeds. Successful retry blocks mutations on reopen;
explicit same-policy reuse clears the seal. This covers a real namespace
publication error, not host storage failure, power loss or runtime receipts.

The inventory holds O(files + directories) paths and inode identities; regular-file
descriptors and worker threads are bounded by the selected worker count. Directory
iteration additionally holds O(tree depth) directory descriptors. Hard links are deduplicated, symlink/FIFO/device targets are never synced, and reopened
entries must retain their inode identity and type. This is an opt-in experiment,
not a change to the persistence contract or the default. Measure fresh-stage,
same-binary serial/parallel trials without tracing; retain failures and verify
lower immutability, upper bytes and completion markers before claiming a gain.

## Ephemeral stage completion

`stage::begin(journal, StageDurability::Ephemeral)` explicitly selects a fresh,
non-reusable stage. The policy marker is still durably published before exposing
writers. Existing stages cannot be converted to this mode.

After all writers stop, `stage::complete` validates the complete observation log
and upper directory, then writes `completed-volatile-v1` without syncing the
journal/upper tree. It never writes `sealed-v1`. Interrupted or corrupt journals
still fail completion. Successful completion leaves workload output available
for immediate inspection; it does not promise its survival after a host crash.
`OverlayState::Staged` alone is not a durability assertion.

`stage::seal`, `require_sealed`, apply, checkpoint and stage reuse reject this
policy even if a seal file exists. A completed ephemeral stage admits no further
writes. Default checkpoint and strict stages still seal through `complete`.
Explicit workload fsync and `sync_journal` retain their existing behavior;
preimage capture/hashing, initialization, metadata/audit writes, copy-up, RAM
writeback and offload safety are not disabled. This option isolates the cost of
the automatic stage completion barrier; it is not a no-I/O or no-journaling mode.

### Unrecorded ephemeral stages

`stage::begin_with_recording(path, Ephemeral, StageRecording::Off)` admits a fresh
metadata directory. Durability and recording are bound by one atomically written
`durability-v1` marker (`pvisor.stage.ephemeral-unrecorded/1`). Existing policies
retain recording; incompatible settings, nonempty metadata, unknown markers and
mixed observation data are rejected. Keep this metadata path in host/VM configs:
it enforces the ephemeral lifetime and checkpoint/apply refusal even though
`entries`, `log-v2` and the observation-completeness marker are never created.

Core construction matches the optional journal and its recording policy together.
A fresh empty upper with a supplied, absent journal path initializes Strict.
Opening existing backing never initializes metadata. Only an explicit Off policy
can disable observations, after checking for mixed observation data. Policy and
mixed-state errors precede upper/work creation in legacy, compact and existing-open
constructors. `tests/recording_admission.rs` checks all three entry points,
policy-marker bytes, retained baselines and rejection without changing journal
names, inode identities, modes, file bytes or symlink targets.

Core skips first-observation fingerprints, journal publication and the directory
walk used solely for descendant preimages. Access/path/alias checks, copy-up,
whiteouts, permissions, hardlinks and normal writes remain. Explicit filesystem
fsync still reaches the backing file/directory; only the absent observation
journal drain becomes a no-op. Workload output is retained for inspection, but
there is no first-observation history, apply/conflict detection, checkpoint or
cross-run reuse. Initialization/audit metadata remain durable. This does not
disable integrity hashes used by images or other unrelated subsystems.

`tests/unrecorded_stage.rs` covers retained file semantics and lower isolation,
zero observation fingerprints/publications, concurrent copy-up, access denials,
policy admission, corrupt/mixed state and read-only completion. Stage tests also
exercise apply/reuse refusal with both ephemeral recording settings.

`LayerMutability` is defined by `pvisor-core::overlay` and re-exported unchanged
here, so portable VM configuration does not require the Unix filesystem driver.

### Malformed compact logs

Read-only preimage validation opens logs with `O_NOFOLLOW | O_NONBLOCK` and
checks the opened descriptor is a regular file before parsing. A FIFO without
a writer is rejected without blocking sealed-stage review/apply/recovery.
Validation does not repair malformed files or follow replacement symlinks.
`tests/preimage_file_types.rs` bounds the FIFO check in an independent child
and verifies valid, corrupt, directory and symlink inputs through the public
sealed-stage gate.

`create_dir_with` shares directory preimages, checked lower presence, opacity
and whiteout publication with native adapters. A directory recreated over hidden
lower state becomes opaque before its whiteout is cleared. Initialization and
opacity failures remove the new empty upper directory, retaining the old
whiteout; cleanup failures are explicit. The caller excludes same-name writers,
and readers during lower-directory recreation. Native initialization retains
protocol ownership/security metadata; Core temporarily adds owner access to set
opacity and restores the original native permissions. Fault tests cover EIO /
ENOSPC after native creation, reopen, retry and unchanged lower contents. This
does not promise crash-atomic directory creation or cleanup after a second error.

Same-host fork restore can reuse immutable image-object bindings when the
caller retains the corresponding image projection. Writable overlay state
remains private to each restored guest.
