# Snapshot subsystem: consistency and state storage

Native VM and storage SDKs provide complete-state sealing, RAM encodings, base references and restoration. The CLI captures and restores execution state through Sessions. Existing stores are not automatically converted into Session checkpoints.

## The consistent cut: work remaining after CPUs park {#consistent-cut}

![Freezing, capturing and restoring CPU, device queues, RAM and files](assets/checkpoint-cut.svg)

| State | Capture owner | Relationship required for restore |
| --- | --- | --- |
| CPU and devices | VM runtime | CPU state, queue progress, interrupts and device topology share a freeze window |
| RAM | VM mapping layer and host storage | Address layout, byte identity, backing and leases agree |
| Exported filesystems | File service and host coordinator | Profile-specific file copies, lower references and inode/handle bindings remain recoverable |
| Durable objects and Session head | Snapshot store and Session service | Validate complete objects and compatibility before publishing references for future restore |

A normal pause acknowledges parked vCPUs. Virtio devices may still hold guest RAM buffers and write I/O results into them. Copying RAM before saving queues can restore a used ring indicating completion alongside a buffer missing the result.

A full freeze parks CPUs, waits for device workers to stop and return queue ownership, drains device RAM leases, and closes the access gate. Waiting releases the VMM lock so completion paths can progress. CPU, RAM and devices captured within that full window form compatible machine state; filesystems must also be retained according to the capture profile.

The VM runtime supplies the window. Storage ownership covers required capture, references, compatibility and durable publication. Restore remains paused while validated RAM, CPU, devices and file copies are installed, then releases execution. A freeze timeout cannot let unfinished workers race with resumed execution; the caller must terminate the failed runner.

Network peers do not rewind with a local snapshot, so the current native Session execution profile excludes network devices. Workspace checkpoints and Agent trajectories also do not contain this full machine cut.

## Storage and internal lifecycle {#storage-contract}

[ADR 0006](https://github.com/DeepLinkNext/pVisor/blob/6cdc64957d0fb085a18443e74d96da085d3ee37f/docs/src/en/design/decisions/0006-stage-snapshot.md)
was accepted on 2026-10-04: capture the writable stage and pin each immutable
base by identity. A path or image tag alone cannot identify an immutable base.

Sealed objects retain compatibility bindings, CPU/device state and RAM, plus filesystems actually captured by their profile. Immutable bases and compressed content support reuse while restored writes remain private. Ordinary boot does not automatically share guest anonymous RAM.

The `SnapshotStore` SDK retains validation, references and GC. `open_for_restore`/`ram_reader` provide leased demand reads. `open_owned_stage_for_restore` and `materialize_owned_stage` copy stages authenticated by local publication, retaining compatibility, base pins, topology checks and publication leases; externally modified payloads are unsupported. Full audits continue through `open`/`open_for_restore`.

The Linux RAM server and watchdog use private native-runner modes with EOF drain and cleanup.

### Host-only snapshot RAM backing {#ram-runtime}

Snapshot data and transient RAM backing have separate lifetimes. Local Linux restore uses a read-only FUSE mount. Local macOS restore authenticates the complete RAM image and opens a private file read-only; `--eager-ram` reuses it without a second copy. The VM maps the baseline privately. A node-provided file has no local full-read guarantee, so eager restore still reads it in full.

Local backing stays outside snapshot and node state. Linux tries `/run/user/<effective-UID>` with verified ownership and `0700` permissions, then literal `/tmp` with verified root ownership and `1777` permissions; macOS uses `/private/tmp`. Each private directory is `0700`. Selection rejects symlink ancestors and overlap with known workspace, HOME/XDG and state roots; it ignores `TMPDIR` and `XDG_RUNTIME_DIR`. If no safe location is available, preparation fails rather than falling back into durable state.

`SnapshotRamMount::new` and `PublishedEnvironment::ram_mount` treat their `directory` argument as an excluded state root, not as the parent for mountpoints. Callers must not discover mounts by enumerating that directory. Keep the mount owner alive until all RAM files and VM mappings have been released. External pager specifications use separate private runtime directories with `0600` files, removed after readiness or startup failure. Owner EOF triggers cleanup; helper waits are bounded and abnormal helper exits invoke cleanup for that owner's private mount only. Persistent snapshot data is not removed by mount cleanup, and existing legacy mounts are not automatically adopted or unmounted.

Linux rootless host staging still does not support nested mounts within a projected state root. It fails before Agent execution rather than exposing writable submounts or silently hiding their contents. Diagnostics identify the state root, covering mount and nested mounts, and preserve the underlying mount error. The private runtime directory keeps pVisor's transient RAM mounts outside projected state roots; this separation does not establish support for arbitrary user mount layouts.

## Current user entries {#current-entry}

Ordinary Session checkpoints, suspension, continuation and branches use `checkpoint`, `suspend`, `resume` and `fork`. Stopped-Session workspace checkpoints and VM execution checkpoints on eligible native profiles are supported.

```bash
pvisor checkpoint create last --request-id before-refactor --json
pvisor checkpoint list last --json
pvisor fork last --state workspace --stage ./stage/branch -- codex
```

Use `suspend` to save the execution and `resume` to continue the suspended head. Use `fork --state execution --checkpoint ID` to branch from a saved execution. Native VM capture and restoration require private RAM, an owned complete rootfs and no network devices. See the [CLI reference](../reference/cli.md#full-vm-execution-checkpoints) for limits and [Session checkpoint design](session-checkpoint-cli.md#10-当前实现与验收边界) for handoff.

The [single-node daemon](daemon/index.md) controls live vCPUs on the same Execution. Its pause/resume is neither a cgroup freeze nor a snapshot. It does not expose capture/restore, checkpoint/fork, stage/apply or offload APIs.

## System connections and source map {#integration}

Complete snapshots connect VM, memory and file services: the VM supplies quiescence, storage pins recoverable bytes, and the Session service manages selectable checkpoints and execution identity. Restore needs both a verified machine payload and the correct Session head. A stored object alone cannot prove that the head advanced. Recovery reconciles each contract separately.

Source entries: `crates/pvisor-vm/src/handle.rs` and `devices/snapshot.rs` own machine capture and device contracts. `crates/pvisor/src/environment_snapshot/store.rs` and `filesystems.rs` own storage and file copies. `crates/pvisor/src/executor/vm/restore_ram.rs` attaches restored RAM in the runner. See [Session checkpoint design](session-checkpoint-cli.md) for identity and retries, and [Execution completion](execution-model.md#execution-completion) for result validation.
