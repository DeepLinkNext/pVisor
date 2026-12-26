# Architecture decision records (ADR)

ADRs record design choices and their consequences. Check the subsystem documentation for implementation and platform support.

| Number | Decision | Boundary or cost retained | Record status |
| --- | --- | --- | --- |
| 0001 | Separate plans from installed-control evidence | Plans reach Planned; consumers still inspect observations | Implementation backfill |
| 0002 | Separate capture and replay | Execution works independently; model capture and native trajectories are collected separately | Implementation backfill |
| 0003 | Keep executor selection explicit under safe | Reject missing controls; platform prerequisites remain | Implementation backfill |
| 0004 | Human approval of semantic commitments | Test results and product commitments receive separate review | Existing contribution rule backfill |
| 0005 | One Rust VM crate and trait API | Private backends; uniform declarations do not promise cross-architecture restore | Implementation backfill |
| 0006 | [Snapshot stages and reuse immutable bases](0006-stage-snapshot.md) | Validate and pin each base independently | Accepted 2026-10-04 |
| 0007 | Share file services between host FUSE and virtio-fs | Shared semantics; adapters retain protocol state and concurrency | Implementation backfill |
| 0008 | Separate Host and Guest control authority | Separate credentials/endpoints; internal Host protocols require exact compatibility | Implementation backfill |

Implementation backfill describes a choice verified against code or contribution rules, not new maintainer approval.

## Record the next decision {#new-decision}

Each decision uses a unique four-digit number and a separate `NNNN-short-title.md` file containing context, alternatives, choice, consequences, status and source/evidence scope. The index retains choices and impacts without duplicating bodies. Later changes record supersession relationships and link the original decision.

Distinguish proposed, accepted, superseded, rejected and implementation backfill. Check merged code and human approval separately. Update [API boundaries](../architecture.md#api-boundaries) when crate interfaces change. For changes to formats or commit order, update the [Version matrix](../records-and-versions.md) and [Failure semantics](../failure-semantics.md) together.
