# Session checkpoints and forks

A workspace checkpoint saves files for a new command. An execution checkpoint
saves a running VM so its processes can continue. `resume` keeps the Session
identity; `fork` creates an independent Session. For commands and examples,
see [Checkpoint and fork](../guides/fork-checkpoint.md).

## Implementation and acceptance boundary {#10-当前实现与验收边界}

| Operation | Effect on the source | What the checkpoint retains |
| --- | --- | --- |
| Workspace checkpoint | Requires a stopped Session | Upper layers, conflict preimages, generation and references to external lowers, not process memory |
| Execution checkpoint | Captures through the live owner's private control socket and continues execution | CPU, RAM, devices and files from one [consistent cut](environment-snapshot.md#consistent-cut) |
| Suspend | Seals an execution checkpoint and waits for confirmed termination | The Session publishes its suspended head only after validating the termination receipt against the Session, Execution and request |
| Resume | Continues only the current suspended head | Same Session, new Execution with its own lease, records and Bundle |
| Execution fork | Captures a running source or uses a published checkpoint or suspended head | Private RAM and upper layers, lineage and durable branch references |

Native execution capture requires Linux x86_64 or Apple Silicon macOS, an owned
complete rootfs, private RAM and no network devices. Host root `/`, writable RAM
backing, memory pools and cold-page compression are unsupported. The runtime
rejects incompatible configurations instead of changing them. Restoration binds
to the same host boot, binary and firmware and preserves the captured guest
environment. `--eager-ram` reads all RAM before startup. Local Linux restore
defaults to demand loading. Local macOS restore always materializes RAM once.
See [CLI limits](../reference/cli.md#full-vm-execution-checkpoints).

## Ownership and retries

`session.json` (version 4) stores lifecycle and request state.
`execution-session-root.json` associates an Execution with its root Session.
Request admission, checkpoint publication and native termination are separate
commits. Repeating an accepted request ID cannot start a second VM or capture;
changing bound options is rejected. A timeout does not withdraw the request.
If resume preparation fails before an `ExecutionHandle` is accepted, the suspended
head remains retryable. A missing PID is not a receipt. Check
[failure semantics](failure-semantics.md) before retrying an interrupted handoff.

Workspace manifests (schema 3) bind the kind, Execution, generation, layers and
access policy. Workspace branches use hard links on the same filesystem and
check the host against the original preimages before apply. Execution metadata
uses a separate lock so a published checkpoint can be selected while the parent
runs. A stage inside the workspace uses a separate capture store. Only hidden
management directories authenticated by the launch binding are excluded.

The store verifies content, compatibility and ownership. Imported base seals
require a version 2 digest-bound content index. Deletion checks heads, branch
references and reader leases. `drop` and `kill --session` do not release branch references.
`gc` handles unused RAM objects, pending objects, tombstones and workspace
transactions within the Session's stores, not published checkpoints across Sessions.

## Hardware validation

The Linux x86_64 KVM/FUSE suite exercises capture, resume, fork, open descriptors,
memory continuity, retry identity and deletion protection. It is ignored by default.

```bash
PVISOR_TEST_LIBRARY_DIR=/path/to/firmware mise run test -- pvisor-cli -- --test session_execution_vm --run-ignored only --test-threads 1
```
