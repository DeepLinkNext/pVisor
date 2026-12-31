# Capture and replay files

## Which file to inspect {#ownership}

Ordinary runs keep no event history. Use the [Run Bundle](../reference/run-bundle.md) for the result. `RUST_LOG=pvisor::execution=info` enables startup and terminal diagnostics; log filters never decide whether a workload completed.

| File | Owner and purpose |
| --- | --- |
| `.capture/events.trace.jsonl` | [Gateway](gateway.md) records observed model traffic and rebuilds conversations and call links |
| `replay-events.jsonl` | [Replay](replay.md) records tool and continuation boundaries under a run lock |

## JSONL format {#format}

`pvisor_core::trace::TraceFile` uses a `pvisor.trace/6` header with a file identity. Each subsequent line contains `position` (file identity and consecutive zero-based `offset`) and `event`. The entry carries `id`, `trace_id`, `observed_at_unix_ms`, `caused_by` and `data`. The observation has `domain`, `name`, `version` and `payload`. A response can reference its request. Timestamps do not order external effects.

The header's `journal` value must match every `position.journal`. The offset counts records, not bytes. An entry can reference at most one other ID in `caused_by`. Core validates the reference's shape but does not look up the referenced record. Each serialized entry is limited to 1 MiB.

## Writing {#append}

![TraceFile append, data synchronization and recovery after a failed write](assets/journal-commit.svg)

One writer holds an exclusive file lock. Each call appends one validated line and synchronizes data. Repeating a call can append another line. The writer keeps no ID index or dependency graph. Reading a closed trace takes a shared lock.

Gateway checks committed IDs in its story worker. Replay holds `run.lock` while checking the run's tool and continuation boundaries. These checks belong to the applications, so a second call to `TraceFile::append` with the same ID can still advance the offset.

## Recovery {#recovery}

Opening a writer can truncate an incomplete last line after a valid prefix. An incomplete header, invalid complete record or line above 1 MiB plus 4096 bytes fails. Close all handles after a write failure. Older formats, including v5, are refused without conversion.

Replay blocks reuse if a tool start has no matching finish and terminal run record, or a continuation remains open. Reconcile possible external effects before choosing fresh state. A missing log message never authorizes retry.
