# Records and version matrix

Identify the file before choosing a reader. A version-4 Session can point to a schema-3 Execution record with a schema-6 Bundle and a version-2 completion receipt. Replay uses a separate trace format. These versions are independent of the package version.

## What each record establishes {#ownership}

| Record or protocol | Question answered | What it does not establish |
| --- | --- | --- |
| SessionSpec / Operation | What is requested, with which effective policy and placement? | Installed controls or a started workload |
| `session.json` / `run.json` | Which Execution, lifecycle, head and request ownership are current? | Successful external effects or atomic commit across all records |
| Bundle / `completion.json` | Which result is bound to these observations? | Successful file acceptance or exactly-once external requests |
| Replay trace | Which replay steps did the writer observe? | Workload completion or a complete history of external effects |
| Stage / preimage | What files are proposed and which original state must still match? | Approval to write or successful tests |
| Apply ledger | Which batch is pending or committed? | Current target contents or atomic multi-file visibility to external readers |
| Checkpoint / snapshot manifest | Which file or machine state can be restored under a profile? | Restoration across arbitrary hosts, binaries or architectures |
| Session control | Who may control an Execution? | Authority derived from an ID alone |

Correlate the [Session, Execution](execution-model.md), generation and target before using a record. A trace entry ID or file offset cannot select a lifecycle request. Host `request_id`, durable request IDs and checkpoint IDs have separate scopes.

## Execution records and traces {#execution-records}

The matrix follows current source declarations and reader branches. Format changes require checking writers, readers, callers and existing records together. Detailed fields remain in their owning topics.

| Object | Current writer version | Reader checks | Source owner, under `crates/` |
| --- | --- | --- | --- |
| SessionSpec | `schema_version = 1` | Runtime rejects mismatched versions; input validation does not establish execution success | `pvisor-core/src/execution.rs`, `pvisor/src/runtime/admission.rs` |
| Operation | `version = 2` | Exact `OPERATION_VERSION` check plus identity, kind, context, placement and rule validation | `pvisor-core/src/operation.rs` |
| Replay trace | `pvisor.trace/6` | Header, positions and bounded observations | `pvisor-core/src/trace.rs` |
| Run Bundle | `schema_version = 6` | Requires matching Session/Execution completion receipt and Bundle digest | `pvisor/src/runtime/bundle.rs` |
| ExecutionRecord (`run.json`) | `schema_version = 3` | Completion protocol 2 binds the terminal result and Bundle; a dead owner without a receipt yields Unknown; live control is cleared at termination | `pvisor/src/runtime/registry.rs` |
| Execution completion receipt (`completion.json`) | `version = 2` | Binds `ExecutionResult` and Bundle BLAKE3; missing or inconsistent data cannot establish success | `pvisor/src/runtime/completion.rs` |
| Task / Unix container Session (`session.json`) | `version = 4` | Validates version, profile and ownership bindings | `pvisor/src/runtime/execution/session.rs`, `pvisor/src/docker/session.rs` |

Trace headers and domain observations have separate versions. A valid header alone does not establish that the payload is usable.

Public persisted fields are in [Run Bundle](../reference/run-bundle.md); see [replay files](journal.md#format) for trace framing.

## File state and restore payloads {#state-records}

| Object | Current format | Reader and publication boundary | Source owner, under `crates/` |
| --- | --- | --- | --- |
| Image Pack | `pvisor-image-pack:v1:` handles | Only Image Pack V1 is supported. A conditional HEAD update publishes a revision. | `pvisor/src/image/cache/portable.rs`, `portable/publish.rs` |
| Workspace checkpoint | `schema_version = 3`, explicit `kind = workspace` | Reader requires schema 3; it is not interpreted as execution machine state | `pvisor/src/runtime/checkpoint.rs` |
| EnvironmentManifest | Writer selects 2, 3, 4 or 5 by profile | Checks RAM fields, file layout, digests and restore prerequisites | `pvisor/src/environment_snapshot/store.rs` |
| Immutable base seal | `version = 2` | Requires the digest-bound content index | `pvisor/src/environment_snapshot/base.rs` |
| Compact preimage log | `pvisor.preimages/2`, frame `PVR2` | First observations and completion records have independent contracts | `pvisor-overlay-core/src/preimage_log.rs`, `core.rs` |
| Stage durability / seal | `durability-v1`, `sealed-v1` | Missing policy retains the original strict contract; unknown policy is rejected; managed stages require complete seals for reuse or apply | `pvisor-overlay-core/src/stage.rs` |
| Apply ledger / ApplyRecord | Schema 2 for ordinary apply, schema 3 for project-scoped apply | Recovery follows recorded phases under the target lock | `pvisor-overlay-core/src/apply.rs` |
| `vm.ram` descriptor | `PVZRAM`, descriptor version 2 | Validates descriptor, absolute generation directory and head records; versioning is separate from environment manifests | `pvisor/src/ram_backing.rs` |

Environment manifest versions describe different RAM/filesystem combinations. A maximum version of 5 does not mean every new snapshot writes 5. Stage profiles use v4 for raw RAM and v5 for compressed RAM; other profiles follow their field combinations.

[Session checkpoint design](session-checkpoint-cli.md#10-当前实现与验收边界) owns entries and compatible profiles. [Environment snapshots](environment-snapshot.md#storage-contract) owns machine and file references, [Offload format](offload/disk-layout-and-schema.md) owns RAM subformats, and [Image Pack](experimental/image-pack/index.md#versions) owns image metadata/content versions.

## Control protocols and build identity {#control-protocols}

| Protocol | Version and additional bindings | Authority and scope |
| --- | --- | --- |
| Session control | `SESSION_CONTROL_VERSION = 3` | Endpoints validate Session, Execution and generation bindings |
| Session owner instance control | `pvisor-instance-control-4`, version-3 Host envelope, exact Session/Execution and recorded socket device/inode | Same-UID callers address the recorded owner socket |
| CLI owner bootstrap | Inherited private socketpair, internal DTO and same-binary BLAKE3 check | Only the frontend launches its own owner; subsequent commands do not use this DTO |
| Durable Session operation lock | `session.lock` diagnostic protocol `pvisor-session-lock-1`, PID and operation | Exclusive flock, 0600 and one hard link |
| Daemon native supervisor | Version-3 Host envelope, owner/token and exact target | Credentials and admission remain independent of the Session owner protocol |

Use matching clients and owners for live control. The instance protocol and Session envelope are checked independently. [Session control](architecture.md#host-wire) defines framing and socket
authority. [Rust API boundaries](architecture.md#api-boundaries) list public
crate entry points.

## Validate record bindings {#evolution}

1. Check the record's schema and required fields at its owning reader.
2. For persisted state, check digests, dependency references and Session,
   Execution and stage ownership. For live control, check the endpoint and
   recorded socket identity.
3. After timeout, disconnect or publication failure, locate the original
   request's commit point and reconcile it using [failure semantics](failure-semantics.md).
