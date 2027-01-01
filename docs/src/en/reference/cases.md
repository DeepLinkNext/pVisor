<span id="pvisor-session-scenarios-and-regression-examples"></span>

# Task scenarios and regression examples

Start with a simple task, add limits, staging, VM, container and networking, then complete review, branching and trajectory replay. Each case explains purpose, preparation and expected results before executable commands. IDs allow individual regressions.

Use `run --config` or `run --spec` for [native tasks](cli.md#run-task). The OCI executor and Gateway recording cases now check that unsupported settings fail before launch. VM-backed image containers and [Gateway routing](../guides/capture.md) remain available.

## Choose by need

| Need | Start here |
| --- | --- |
| Run a command or verify default writes | A01–A03, A07 |
| Timeout, memory or file limits | A04, B01–B04 |
| Keep, discard or inspect file changes | C01–C06 |
| Compose OverlayFS layers or grant path permissions | D01, D04–D05 |
| Understand default host isolation | D02–D03 |
| VM, host rootfs or OCI images | E01–E06 |
| Detect retired native OCI options | F01–F04 |
| Proxy configuration or network denial | G01–G07 |
| Model routing | [Gateway configuration](../guides/capture.md) |
| Configuration files or SessionSpec | I01–I03 |
| Combine capabilities | J01–J03 |
| Review, selective apply, fork or terminate | K01–K04 |
| Prepare trajectory replay | M01 |

This appendix retains each purpose, semantic claim, violation example and original A01–M01 label. Every scenario links to its single native Scrut check in `tests/spec/<feature>/S-ID.md`. `mise run cases` selects specifications by filename and calls Scrut; it does not extract checks from documentation pages.

## How to use

For manual product commands, prepare a test working directory and ensure `pvisor` is on `PATH`. Full check blocks use runner fixtures/assertion functions; execute them with `mise run cases`.

```bash
mkdir -p /tmp/pvisor-cases/workspace
cd /tmp/pvisor-cases/workspace
```

Run automated checks from the repository root:

```bash
mise run cases -- --suite doc --list
mise run cases -- --subject-bin target/release/pvisor
mise run cases -- --case S-DOC-001,S-DOC-012 --keep
mise run cases
SUBJECT_BIN="$PWD/target/release/pvisor" mise run scrut -- test tests/spec/session/S-DOC-001.md
```

`mise run cases` builds release pVisor, discovers the 52 active DOC specifications described here and [six VM control and RAM backing cases](cases-vm.md) and writes native Scrut JSON to `target/pvisor-case-report.json`. Select by S-DOC ID: A01 is S-DOC-001, C01 is S-DOC-012. Headings retain each original label. Use an existing binary with `mise run cases -- --subject-bin PATH`. L01/L02 and S-DOC-053/S-DOC-054 were removed with `env`; their IDs are retired and never reused.

Expected nonzero exits must satisfy the case's assertions; they are not XFAIL. Shared functions in `tests/spec/fixtures/` read the case's Run Bundle, run record and command logs. Each case uses a separate temporary `CASE_ROOT`. Failures retain their resources; `--keep` also retains successes. Missing prerequisites are labelled SKIP but fail the gate.

These specifications and fixtures still await human review; passing checks are not approval. Historical ledgers remain unchanged. Maintainers have not yet decided the digest-review policy for Scrut. `--require-reviewed` explicitly refuses execution rather than bypassing the review requirement.

| Test resource | Environment variable |
| --- | --- |
| Linux rootfs | `PVISOR_CASE_ROOTFS`; Linux defaults to host `/` if unset, testing the path rather than an independent guest rootfs |
| VM image | `PVISOR_CASE_IMAGE`; default `ubuntu:latest` |
| VM agent | `PVISOR_CASE_AGENT`; must execute inside the guest |

Host staging requires Linux, user/mount namespaces and FUSE. These VM cases require Linux and `/dev/kvm`. The OCI refusal checks require neither a runtime nor an image.

## Executable cases

## A. Basic invocation and identity

`pvisor -- COMMAND` uses the [offline `@root` VM](cli.md#run-host-tools) with staged writes. Native tasks with `pvisor run --config FILE -- COMMAND` default to direct Host writes. Scripts must pass `drop --reviewed ID`.

### S-DOC-001: A01 Start a task from a configuration file


Suggested use: First use: verify commands and task ID.

**Semantics**: Print the absolute current workspace path and exit successfully on the host, without staging; networking is ambient when no policy is configured.

**Rationale**: `run --config ./pvisor.toml -- /bin/pwd` replaces the configured command without changing the working directory.

**Violation example**: Exit 0 while printing the parent directory, or start staging by default.

Execution and assertions: [Scrut S-DOC-001](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-DOC-001.md).

### S-DOC-002: A02 Require an explicit task entry point


Suggested use: First use: verify commands and task ID.

**Semantics**: Top-level task flags cannot start a Host workload. `run --config` and explicit `spawn` both print the current working directory and produce separate records.

**Rationale**: A misplaced option must not authorize a direct Host write.

**Violation example**: An implicit invocation runs the command, or the two explicit invocations report different directories.

Execution and assertions: [Scrut S-DOC-002](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-DOC-002.md).

<span id="s-doc-003-a03-session-name-and-stdio-capture"></span>

### S-DOC-003: A03 Task name and stdio capture


Suggested use: First use: verify commands and task ID.

**Semantics**: task name is `smoke`, result stdout is `hello` and is not truncated.

**Rationale**: Name the Run with `--name smoke` and retain output with `--stdio capture`.

**Violation example**: Lose the agent name or mark hello truncated.

Execution and assertions: [Scrut S-DOC-003](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-DOC-003.md).

### S-DOC-004: A04 Timeout


Suggested use: First use: verify commands and task ID.

**Semantics**: pVisor exits nonzero and records failure type `deadline_exceeded`.

**Rationale**: Set a wall-clock timeout. `100ms` is elapsed duration from start, not CPU time; the command deliberately sleeps 10 seconds.

**Violation example**: The timed-out command succeeds or records an ordinary retryable process_exit failure.

Execution and assertions: [Scrut S-DOC-004](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-DOC-004.md).

### S-DOC-005: A05 Strict mode rejects best-effort boundaries


Suggested use: First use: verify commands and task ID.

Preparation: Linux user/mount namespaces or macOS Seatbelt available.

**Semantics**: Host and VM tasks reject the request before launching the agent because Subprocess enforcement evidence is missing (`UnsupportedPolicy`). This verifies fail-closed behavior; it does not mean a stronger sandbox is currently ready under `--strict` on any executor.

**Rationale**: Require strict capability checks and deny networking. `--strict` rejects requested capabilities without enforcement evidence.

**Violation example**: Launch despite missing evidence, or reject without naming the missing capability.

Execution and assertions: [Scrut S-DOC-005](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-DOC-005.md).

### S-DOC-006: A06 Explicit environment projection


Suggested use: First use: verify commands and task ID.

**Semantics**: The child sees `TEST_PVISOR_VALUE=visible`; records list the variable without claiming full host environment inheritance.

**Rationale**: Set a variable only for this command and explicitly project it through `--pass-env`.

**Violation example**: Omit the permitted variable or incorrectly claim complete host inheritance.

Execution and assertions: [Scrut S-DOC-006](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-DOC-006.md).

### S-DOC-007: A07 Default writes reach the workspace


**Semantics**: After exit, `direct.txt` exists in the original workspace and records contain no OverlayFS stage.

**Rationale**: Verify the ordinary host task default writable lower without selecting another executor/stage.

**Violation example**: A host write without a staging request does not reach the workspace.

Execution and assertions: [Scrut S-DOC-007](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-DOC-007.md).

## B. Resource limits

These cases distinguish requested limits from actual enforcement. B01 inspects complete configuration; B02 actually tries to exceed a file limit.

### S-DOC-008: B01 Combine all resource limits


Suggested use: Control or verify resource limits.

**Semantics**: The command succeeds and all five requested values appear in records alongside effective limits/mechanisms. `/bin/true` does not consume the allowances; this does not test exceeding them.

**Rationale**: Combine memory, process count, CPU time, open file count and single-file size. MiB is binary; `--max-cpu-time` differs from wall-clock timeout.

**Violation example**: Accept options but record incorrect requests, or omit the effective file-size limit/rlimit mechanism.

Execution and assertions: [Scrut S-DOC-008](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/resources/S-DOC-008.md).

### S-DOC-009: B02 File-size limit is enforced


Suggested use: Control or verify resource limits.

**Semantics**: Writing fails; any file left on disk is at most 1024 bytes. The result records a process-exit failure.

**Rationale**: Set 1KiB and use `dd` to execution a 4KiB write.

**Violation example**: dd writes 4KiB successfully or leaves more than 1024 bytes after failure.

Execution and assertions: [Scrut S-DOC-009](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/resources/S-DOC-009.md).

### S-DOC-010: B03 Short memory alias


Suggested use: Control or verify resource limits.

**Semantics**: The command succeeds and requests 268435456 bytes, equal to `--memory 256MiB`.

**Rationale**: Use `--mem`, an alias for `--memory`, with a simple command.

**Violation example**: Parse --mem 256MiB differently from --memory.

Execution and assertions: [Scrut S-DOC-010](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/resources/S-DOC-010.md).

### S-DOC-011: B04 Total stage size limit


Suggested use: Control or verify resource limits.

Preparation: Linux user/mount namespaces or macOS Seatbelt available.

**Semantics**: The stage is created and retained at the selected path. This verifies option acceptance/directory creation only; artifacts do not currently record the limit, and the case does not fill the stage.

**Rationale**: Request a 1GiB total stage limit, distinct from B02 single-file size.

**Violation example**: The command succeeds without staged filesystem state or with the wrong storage path.

Execution and assertions: [Scrut S-DOC-011](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/resources/S-DOC-011.md).

## C. Staging and whole-rootfs

Use these when an agent should modify files without changing the current workspace. C01 is explicit persistent staging; C02 lets `--safe` select/retain the stage; C03 drops a persistent stage explicitly.

### S-DOC-012: C01 Persistent stage


Suggested use: Isolate file changes, retain a stage or verify whole-rootfs behavior.

Preparation: Linux user/mount namespaces or macOS Seatbelt available.

**Semantics**: Original workspace has no `result.txt`; the change list includes it and the selected stage retains `run-bundle.json` for later inspection.

**Rationale**: Create result.txt in the workspace view and retain its changes in a stage.

**Violation example**: result.txt reaches the original workspace or is omitted from changes.

Execution and assertions: [Scrut S-DOC-012](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-012.md).

### S-DOC-013: C02 Retain the stage by default


Suggested use: Isolate file changes, retain a stage or verify whole-rootfs behavior.

Preparation: Linux user/mount namespaces or macOS Seatbelt available.

**Semantics**: The command succeeds; the logged storage directory/Bundle remain and the new file is absent from the original workspace.

**Rationale**: Without `--stage`, `--safe` uses persistent task storage and retains changes after exit.

**Violation example**: The logged Bundle disappears after exit or result.txt reaches the original workspace.

Execution and assertions: [Scrut S-DOC-013](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-013.md).

### S-DOC-014: C03 Explicitly discard a persistent stage


Suggested use: Isolate file changes, retain a stage or verify whole-rootfs behavior.

Preparation: Linux user/mount namespaces or macOS Seatbelt available.

**Semantics**: The stage directory remains; filesystem state becomes `discarded`; no new file appears in the original workspace.

**Rationale**: Select a persistent stage then discard changes using `pvisor drop` after completion.

**Violation example**: Records stay staged after drop or result.txt reaches the original workspace.

Execution and assertions: [Scrut S-DOC-014](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-014.md).

### S-DOC-015: C04 Preserve existing stage directory contents


Suggested use: Isolate file changes, retain a stage or verify whole-rootfs behavior.

**Semantics**: The command succeeds, retaining existing `user-file` and the new Bundle in the selected directory.

**Rationale**: `--stage PATH` always denotes persistent storage; cleanup must not delete existing user files.

**Violation example**: Cleanup deletes the original user-file.

Execution and assertions: [Scrut S-DOC-015](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-015.md).

### S-DOC-016: C05 Whole-rootfs capture and tmpfs isolation


Suggested use: Isolate file changes, retain a stage or verify whole-rootfs behavior.

Preparation: Linux user/mount namespaces; macOS Seatbelt does not provide this whole-rootfs/tmpfs isolation.

**Semantics**: Workspace changes appear in stage; neither host workspace nor host `/tmp` gets new files. This does not verify persistence of ordinary rootfs paths outside the workspace.

**Rationale**: Compare retained workspace writes with temporary sandbox-directory writes used only for this Run.

**Violation example**: Workspace changes are not staged or sandbox /tmp writes reach host /tmp.

Execution and assertions: [Scrut S-DOC-016](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-016.md).

### S-DOC-017: C06 Safe isolates HOME writes


Preparation: Linux user/mount namespaces available.

**Semantics**: The agent reads its new HOME state; host HOME has no such file; persistent workspace stage remains reviewable.

**Rationale**: Check `--safe` provides a separate HOME copy-on-write view as well as workspace staging. A dedicated test HOME avoids the real user directory.

**Violation example**: Write HOME/state to host HOME or prevent the agent from reading its own write.

Execution and assertions: [Scrut S-DOC-017](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-017.md).

## D. OverlayFS and host security boundaries

D01 covers layer composition; D02/D03 host execution; D04–D05 denial and direct
writes. File rules `deny` and `warn` mean reject and allow with warning; they
append by default. `--mount` mode `read` grants a read-only host share (host
plus `--safe` required), `stage` composes copy-on-write lowers, and `write`
writes directly to host lower. Review staged changes with `review`, accept
selected paths with `apply`, and discard remaining changes with `drop`.

### S-DOC-018: D01 Advanced OverlayFS composition


Suggested use: Inspect OverlayFS views and host security boundaries.

Preparation: Linux user/mount namespaces or macOS Seatbelt available.

**Semantics**: The recorded target is `view`; lowers are `layer`, `base`, then the Run-owned workspace snapshot, top to bottom. Empty directories test configuration order, not same-name override contents.

**Rationale**: Layer two host directories into the workspace view and choose the agent-visible path. `directory` selects that backend; only explicit apply commits changes.

**Violation example**: Reverse layer/base order or omit the workspace snapshot directory.

Execution and assertions: [Scrut S-DOC-018](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-018.md).

### S-DOC-019: D02 Explicit host executor


Suggested use: Inspect OverlayFS views and host security boundaries.

Preparation: Linux user/mount namespaces or macOS Seatbelt available.

**Semantics**: Linux records `rootless_process`; macOS records `sandboxed_process`; neither may degrade to host process.

**Rationale**: Explicitly choose host and inspect current-platform isolation type.

**Violation example**: Downgrade to host_process while recording isolation success.

Execution and assertions: [Scrut S-DOC-019](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-019.md).

### S-DOC-020: D03 Host stage hides the original workspace path


Suggested use: Inspect OverlayFS views and host security boundaries.

Preparation: Linux user/mount namespaces; macOS lacks this procfs/mount-namespace path-hiding behavior.

**Semantics**: cwd points to stage merged, and output omits the original workspace path. This checks displayed paths only, not denial of all original-path/inherited-FD access.

**Rationale**: Inspect child cwd/procfs under staging, saving three command outputs to views.txt.

**Violation example**: procfs cwd exposes the original workspace path.

Execution and assertions: [Scrut S-DOC-020](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-020.md).

### S-DOC-021: D04 Deny sensitive file reads explicitly


Preparation: Linux user/mount namespaces available.

**Semantics**: Read fails, the deny rule is recorded, and host content remains unchanged.

**Rationale**: Use `--access PATH-GLOB:deny` for matching workspace files.

**Violation example**: Allow private/token or omit the denied target from review.

Execution and assertions: [Scrut S-DOC-021](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-021.md).

### S-DOC-022: D05 Direct writes to an explicit share


Preparation: Linux user/mount namespaces available.

**Semantics**: Shared directory file `out` is written directly to host lower without apply.

**Rationale**: Grant a writable external host directory with `--mount SOURCE:write`.

**Violation example**: An explicit write share fails to receive mounted content.

Execution and assertions: [Scrut S-DOC-022](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-022.md).

## E. VM and rootfs

Use VM for a stronger boundary, separate guest kernel or OCI rootfs. E01 resembles direct execution, E02/E03 select directory/image sources and E04/E05 add resources/staging.

### S-DOC-024: E01 VM shorthand with host rootfs


Suggested use: Use a guest kernel, separate rootfs or stronger isolation.

Preparation: Linux with access to /dev/kvm.

**Semantics**: Guest prints the host workspace absolute path. Result records virtual_machine and networking uses pVisor smoltcp.

**Rationale**: `--vm` selects VM; Linux defaults to host root as guest rootfs, exposing a larger set of readable host files. Use only in a trusted test environment.

**Violation example**: A successful VM returns different cwd or omits vm-smoltcp evidence.

Execution and assertions: [Scrut S-DOC-024](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/vm/S-DOC-024.md).

### S-DOC-025: E02 Explicit VM and directory rootfs


Suggested use: Use a guest kernel, separate rootfs or stronger isolation.

Preparation: Linux with access to /dev/kvm. Prepare a Linux rootfs and set PVISOR_CASE_ROOTFS for the script.

**Semantics**: VM succeeds with guest cwd equal to host workspace path.

**Rationale**: Supply an existing Linux rootfs with executable /bin/pwd and dependencies.

**Violation example**: Directory-rootfs VM returns cwd outside the host workspace.

Execution and assertions: [Scrut S-DOC-025](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/vm/S-DOC-025.md).

### S-DOC-026: E03 Image rootfs


Suggested use: Use a guest kernel, separate rootfs or stronger isolation.

Preparation: Linux with access to /dev/kvm. Set PVISOR_CASE_IMAGE for the script.

**Semantics**: Image preparation starts VM; guest cwd equals host workspace path.

**Rationale**: Prepare rootfs from OCI without Docker/Podman daemon. Replace the image= placeholder with an accessible reference.

**Violation example**: Image VM returns wrong cwd or lacks virtual_machine result.

Execution and assertions: [Scrut S-DOC-026](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/vm/S-DOC-026.md).

### S-DOC-027: E04 VM resources


Suggested use: Use a guest kernel, separate rootfs or stronger isolation.

Preparation: Linux with access to /dev/kvm. Prepare a Linux rootfs and set PVISOR_CASE_ROOTFS for the script.

**Semantics**: VM succeeds and memory request is 2147483648 bytes. This case does not assert CPU count.

**Rationale**: Use existing rootfs with 2GiB memory and two vCPUs. Linux static builds embed the kernel.

**Violation example**: Record a different memory value.

Execution and assertions: [Scrut S-DOC-027](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/vm/S-DOC-027.md).

### S-DOC-028: E05 VM workspace and whole-rootfs stage


Suggested use: Use a guest kernel, separate rootfs or stronger isolation.

Preparation: Linux with access to /dev/kvm. Set PVISOR_CASE_IMAGE for the script.

**Semantics**: Guest cwd is preserved and stage remains at vm-stage. Only pwd runs; this checks paths/stage creation, not write capture.

**Rationale**: Add persistent stage to an image VM. Workspace path defaults to host cwd.

**Violation example**: Stage path or guest cwd differs from the request.

Execution and assertions: [Scrut S-DOC-028](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/vm/S-DOC-028.md).

### S-DOC-029: E06 Reject conflicting executors


Suggested use: Use a guest kernel, separate rootfs or stronger isolation.

**Semantics**: Reject `--vm` combined with the retired `--executor host` option. Without `--vm`, a Host task must reject `--rootfs` and explain that it requires a VM.

**Rationale**: Check both the old flag and the current `run.executor` setting.

**Violation example**: Ignore the conflict and launch the workload.

Execution and assertions: [Scrut S-DOC-029](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/vm/S-DOC-029.md).

## F. Retired native OCI executor

Use [VM-backed image containers](../guides/executors/container.md) instead. F01–F04 check diagnostics and verify that rejection leaves the workspace intact, with no new stage, result file, task or image store.

### S-DOC-030: F01 Reject native OCI execution

Neither `run.executor = "container"` nor `--executor container` may fall back to Host execution.

Execution and assertions: [Scrut S-DOC-030](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/container/S-DOC-030.md).

### S-DOC-031: F02 Reject legacy container network settings

Even without an explicit executor, pVisor must not ignore `[container]` or `--container-network none` and launch with host networking.

Execution and assertions: [Scrut S-DOC-031](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/container/S-DOC-031.md).

### S-DOC-032: F03 Reject legacy runtime, rootfs and image flags

Reject each flag without invoking the test runtime, sharing a host root or fetching an image.

Execution and assertions: [Scrut S-DOC-032](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/container/S-DOC-032.md).

### S-DOC-033: F04 Reject legacy identity and mount settings

Test the old platform, workdir, user, read-only root and mount flags independently. A `[[container.mounts]]` table must also fail.

Execution and assertions: [Scrut S-DOC-033](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/container/S-DOC-033.md).

## G. OverlayNet

These cases concern networking only. Proxy suits cooperative access needing host
Gateway; VM auto and host deny-all suit stronger boundaries. Configure static
network rules before launch; direct sockets can bypass a cooperative proxy.

### S-DOC-034: G01 Enable default proxy


Suggested use: Configure egress, proxy access or network denial.

**Semantics**: Records show explicit-proxy with cooperative strength. Only proxy traffic is constrained; this does not prove direct sockets are blocked.

**Rationale**: --overlaynet without a value enables default proxy mode.

**Violation example**: Omit explicit-proxy/cooperative records or the `network-capture` counters.

Execution and assertions: [Scrut S-DOC-034](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/network/S-DOC-034.md).

### S-DOC-035: G02 Custom proxy listener


Suggested use: Configure egress, proxy access or network denial.

**Semantics**: Recorded listen address matches the request and driver is explicit-proxy.

**Rationale**: The listen option enables host proxy. For manual execution keep port 18080 free; scripts substitute a free port.

**Violation example**: Listen on a different loopback address.

Execution and assertions: [Scrut S-DOC-035](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/network/S-DOC-035.md).

### S-DOC-036: G03 Combine allow, deny and bandwidth


Suggested use: Configure egress, proxy access or network denial.

**Semantics**: Records show allowlist, allow api.example.com:443, deny 10.0.0.0/8, and convert 1mbps to 125000 bytes/second. No requests are made.

**Rationale**: Combine allowed destinations, denied subnet and target rate limits; only proxy traffic follows them.

**Violation example**: Lose or rewrite host/port/rate values.

Execution and assertions: [Scrut S-DOC-036](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/network/S-DOC-036.md).

### S-DOC-037: G04 Deny-all cannot be bypassed through environment


Suggested use: Configure egress, proxy access or network denial.

Preparation: curl installed.

**Semantics**: The command fails and records no-network/non-bypassable. An unavailable external network also makes curl fail, so this case alone cannot prove isolation effectiveness.

**Rationale**: Clear common proxy variables and try external access under deny-all. Linux uses network namespace; macOS Seatbelt; curl deliberately makes a request.

**Violation example**: curl reaches external networking after clearing variables, or artifacts omit mandatory boundary.

Execution and assertions: [Scrut S-DOC-037](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/network/S-DOC-037.md).

### S-DOC-038: G05 VM OverlayNet auto


Suggested use: Configure egress, proxy access or network denial.

Preparation: Linux with access to /dev/kvm. Prepare a Linux rootfs and set PVISOR_CASE_ROOTFS for the script.

**Semantics**: Records show vm-smoltcp/non-bypassable rather than cooperative host proxy.

**Rationale**: Verify VM default auto routes traffic through smoltcp.

**Violation example**: Record VM networking as cooperative proxy.

Execution and assertions: [Scrut S-DOC-038](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/network/S-DOC-038.md).

### S-DOC-039: G06 Reject policy when OverlayNet is off


Suggested use: Configure egress, proxy access or network denial.

**Semantics**: Fail before launch with an error that policy requires auto or proxy. To disable OverlayNet, omit allow/deny/limit.

**Rationale**: Check disabled OverlayNet cannot accept policy settings.

**Violation example**: Silently accept allow policy while off.

Execution and assertions: [Scrut S-DOC-039](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/network/S-DOC-039.md).

### S-DOC-040: G07 Review a specific denied proxy target


Preparation: curl installed.

**Semantics**: curl fails and the Run Bundle identifies `blocked.example:80` as denied. Host proxy is cooperative; this proves interception only for the proxied request.

**Rationale**: Request an explicitly denied domain through the injected proxy and verify target/count rather than generic network failures. Policy rejects before requiring a real reachable domain.

**Violation example**: Fail without recording the specific denied target/count.

Execution and assertions: [Scrut S-DOC-040](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/network/S-DOC-040.md).

## H. Gateway

For model routing, configure [Gateway routes](../guides/capture.md). Check the proxy listener and aggregate counters in the Run Bundle. Gateway does not write model conversations or task lifecycle events to a trace.

- S-DOC-041: [H01](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/gateway/S-DOC-041.md) checks routing startup, proxy counters and a retained stage without a transcript.
- S-DOC-042: [H02](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/gateway/S-DOC-042.md) rejects recording options in TOML and on the command line before execution.

## I. Specs and control plane

Use these for automation/control planes or file-based SessionSpec handoff. I01 uses TOML, I02 JSON delegation and I03 an extensionless file.

### S-DOC-043: I01 TOML config


Suggested use: Execute TOML/JSON configuration or SessionSpec through a control plane.

**Semantics**: Command comes from the file without repeating it on CLI; Run completes normally.

**Rationale**: Create `pvisor.toml` with `command = ["/bin/true"]` under `[run]`, then use `pvisor run --config ./pvisor.toml`.

**Violation example**: Ignore file command or return wrong name/terminal state.

Execution and assertions: [Scrut S-DOC-043](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/config/S-DOC-043.md).

### S-DOC-044: I02 JSON SessionSpec


Suggested use: Execute TOML/JSON configuration or SessionSpec through a control plane.

Preparation: Linux user/mount namespaces or macOS Seatbelt available.

**Semantics**: Name is case-i02 and run-result.json is nonempty. Delegation currently supports host only and does not apply ordinary task rootless safe profiles; this is not an isolation-mode example.

**Rationale**: Execute prepared JSON SessionSpec and atomically write its result. Manually supply run_id, agent and process invocation; fixtures use /bin/true named case-i02.

**Violation example**: Omit the result or misrepresent delegation as an isolated ordinary task.

Execution and assertions: [Scrut S-DOC-044](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/config/S-DOC-044.md).

### S-DOC-045: I03 Extensionless spec


Suggested use: Execute TOML/JSON configuration or SessionSpec through a control plane.

**Semantics**: --config reads TOML and completes without a .toml suffix.

**Rationale**: Save I01 TOML as config-without-extension; the script supplies it.

**Violation example**: Reject the same TOML due to its filename.

Execution and assertions: [Scrut S-DOC-045](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/config/S-DOC-045.md).

## J. Combined configurations

J01 checks Host staging, J02 checks VM routing and J03 checks refusal of a legacy configuration. Short test commands cannot replace real agent workload acceptance.

### S-DOC-046: J01 Host staging, network denial, stdout and resource limits


Suggested use: Validate combined capabilities before deployment.

Preparation: Linux user/mount namespaces and FUSE available.

**Scope**: `result.txt` stays in the stage. The Run Bundle reports stdout, resource requests and network denial without creating a Gateway transcript.

Execution and assertions: [Scrut S-DOC-046](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-046.md).

### S-DOC-047: J02 VM + image rootfs + stage + OverlayNet + Gateway


Suggested use: Validate combined capabilities before deployment.

Preparation: Linux with access to /dev/kvm. Set PVISOR_CASE_IMAGE for the script. PVISOR_CASE_AGENT must execute inside the guest.

**Scope**: Verify the stage, 4 GiB memory request, network controls, Gateway listener and absence of `.capture`. `/usr/bin/true` does not send a model request.

Execution and assertions: [Scrut S-DOC-047](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/vm/S-DOC-047.md).

### S-DOC-048: J03 Reject a VM override of a native OCI task

`--vm` must not turn an old OCI configuration with a read-only root and isolated network into a VM task. No workload, stage or result file may be created.

Execution and assertions: [Scrut S-DOC-048](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/container/S-DOC-048.md).

<span id="k-session-review-and-lifecycle"></span>

## K. Task review and lifecycle

These native task commands take a stage directory directly.

### S-DOC-049: K01 Review and inspect staged files read-only


Preparation: Linux user/mount namespaces available.

**Semantics**: Review lists one file; the read-only view reads staged, rejects writes and leaves the original workspace unchanged.

**Rationale**: Use `review --json` then `inspect --files` to read staged content and verify the view refuses writes.

**Violation example**: Allow inspect writes or put note.txt in the original workspace.

Execution and assertions: [Scrut S-DOC-049](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-049.md).

### S-DOC-050: K02 Selective apply then discard remaining changes


Preparation: Linux user/mount namespaces available.

**Semantics**: Only one.txt reaches original workspace; two.txt never reaches lower.

**Rationale**: Apply one.txt, retain two.txt pending a decision, then explicitly drop remaining changes.

**Violation example**: Apply two.txt alongside one.txt or fail to discard the remaining stage.

Execution and assertions: [Scrut S-DOC-050](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-050.md).

<span id="s-doc-051-k03-fork-a-stopped-session"></span>

### S-DOC-051: K03 Fork a stopped task


Preparation: Linux user/mount namespaces available.

**Semantics**: Child reads inherited; neither task writes changes directly to original workspace.

**Rationale**: Start a child from the source staged view, reading its changes and creating independent ones.

**Violation example**: Lose source changes or leak child writes into original workspace.

Execution and assertions: [Scrut S-DOC-051](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/checkpoint/S-DOC-051.md).

<span id="s-doc-052-k04-terminate-a-running-session"></span>

### S-DOC-052: K04 Terminate a running task


Preparation: Linux user/mount namespaces available.

**Semantics**: task exits before sleep completes; status --json reports cancelled and no live state.

**Rationale**: Background a long task and request normal termination by stage path.

**Violation example**: Remain live after kill or report a different terminal state.

Execution and assertions: [Scrut S-DOC-052](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/stage/S-DOC-052.md).

## L. Removed environment commands

The env feature was removed. S-DOC-053/S-DOC-054 are registered retired and never reused.

## M. Replay and interactive terminal

### S-DOC-055: M01 Prepare a replay prefix offline


**Semantics**: Output phase is prepared; historical commands did not create marker.

**Rationale**: Use a minimal native mini-swe-agent trajectory with replay --prepare-only. It parses the prefix without launching an agent or executing historical tools.

**Violation example**: Execute history/create marker or report replayed calls in prepare-only.

Execution and assertions: [Scrut S-DOC-055](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/replay/S-DOC-055.md).
