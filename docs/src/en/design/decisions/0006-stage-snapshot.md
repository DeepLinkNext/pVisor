# 0006: Snapshot stages and reuse immutable bases

**Status: accepted, 2026-10-04.** See [Session checkpoints](../session-checkpoint-cli.md#10-当前实现与验收边界) for implementation limits and the [CLI reference](../../reference/cli.md#full-vm-execution-checkpoints) for commands.

## Context

Full-tree snapshots traverse and verify the entire rootfs during save and restore. Per-file clone/reflink reduces data copying, but directory traversal and full content verification still scale with the base. Agent branches should primarily pay for the stage produced by execution, while reusing image or input revisions.

## Choice

A file checkpoint preserves the writable stage and its restore/review semantics: upper content, whiteouts, opaque directories, hardlink/copy-up state, required transaction records, preimages, and absence observations. Read-only lowers are ordered immutable generation references; each snapshot does not copy the entire base. An execution checkpoint additionally combines CPU, RAM, and devices from the same epoch. File checkpoint cost must be distinguished from full execution restore.

Measure initial base import, identity verification, and cache preparation separately. A mutable host directory must first become a fixed revision or be rejected by this fast profile. Paths, image tags, and chmod do not prove immutability. Saved objects, restored instances, and branches pin their dependencies independently. Resolve a missing base by identity or fail explicitly.

## Consequences

A stage is logical state, not merely an upper-directory copy. Writable workspaces also require stage capture. External apply targets are rebound and remain subject to conflict checks. A preimage journal is not a complete dirty journal.

Keep existing full-environment formats readable. New manifests/profiles distinguish base references from independent full copies; old readers reject unknown formats. Only after both stage and RAM have versions unaffected by further source writes may hashing, compression, and durable publication move outside the freeze window.

## Validation

Hold stage/RAM fixed while increasing the base: warm save/fork must not traverse or copy an unchanged base. Then vary stage bytes, entry count, large-file copy-up, and 1/8/64 branches. Preserve branch isolation, deletion/metadata/hardlinks, open handles, dependency GC, corruption rejection, and failed-publication contracts. Budgets such as 100 ms must state size, preparation, durability, and first-useful-work boundaries; this record makes no latency commitment.

The runtime retains one public `api`, uniform cross-platform traits/structs, and private backend implementations. Image resolution, base pins, and store publication stay outside the VMM. See the [current full-environment implementation](../environment-snapshot.md) and [OverlayCore](../overlayfs.md).
