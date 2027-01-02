# pVisor application frontends

The CLI uses `run` and the `[run]` configuration table. Rust callers use `SessionConfig.task`. Launch and restore use Session admission. Live commands use Session control v3.

Start with [`pvisor run IMAGE`](../../docs/src/en/start/container-quickstart.md)
for an OCI container in its own VM. The [Docker-style CLI](#docker-command-profile-experimental)
manages that VM by container name. Linux `:stage` binds add reviewable edits;
`run @host` is a separate, host-kernel path for offline tools. For CI and
evaluation workers, see the [integration matrix](../../docs/src/en/guides/infrastructure/integration.md).

## Frontend implementation

On Unix, `run` parses its options once. Supply an image, `@host`, `@root`,
`--config FILE` or `--spec FILE --result-file FILE`. File inputs can follow
other options but cannot mix with container settings. Use `-- COMMAND` to
replace the TOML command. Plain Host tasks write directly unless staged.
After a target all arguments belong to the workload.
`exec` and `kill` accept a task ID, `last` or an explicit stage path.
On Unix, `pvisor --capabilities` returns one JSON object with `schema_version: 1`
and `operation: "capabilities"`. The `task`, `run`, `review`, `inspect`, `drop`, `apply`, `status` and `exec`
arrays list long options and visible aliases. `run_config_only` identifies
the subset of `run` that requires `--config`, not an image or `--spec`. This
query reports CLI syntax support only; use `doctor --json` for host prerequisites.

Use `pvisor run --config FILE` for [advanced settings](../../docs/src/en/reference/config.md#settings).
Select `run.executor = "host"` or `"vm"`. Native OCI execution and the
`[container]` table are retired. Non-default settings for a different executor
are rejected. `--rootfs PATH` and `--rootfs image=IMAGE` replace the configured
source, not the executor. Keep structured rules in `[[overlaynet.rules]]`
with `overlaynet.policy = "allowlist"`; a new `--overlaynet-allow` list
replaces those rules. `--safe` replaces positive grants with its preset first.

On Unix, the [agent companion](../agent/README.md) requires an explicit provider. `pvisor agent codex`
starts the native CLI in a Linux image. `pvisor agent codex --help` shows local help;
`pvisor agent codex -- --help` runs the image's help. The first launch builds a versioned
local image from an isolated Dockerfile context. The runtime passes arguments
to the image entrypoint, attaches a TTY for terminal sessions, mounts the current
project read-write and persists guest login and history in `pvisor-codex-home`.
Use `pvisor agent codex -- login --device-auth` to sign in. Only run in trusted
projects. The VM has bridge networking and edits the host bind directly.

`pvisor agent delegate codex "Fix the failing tests"` launches the companion's embedded Node.js
adapter with the same executable and the current project. It requires Node.js
22.19+ and an authenticated Codex CLI. Only delegated operations run in the VM.
Interactive turns persist in a private per-task Codex app-server directory.
`pvisor agent delegate codex --resume` restores the thread for this project. Use
`pvisor agent delegate codex --history` to list retained revisions. If verification fails,
press c then Enter to repair from the written project in an independent VM.
Review combines file navigation, diff, selection and confirmation. Use
`pvisor agent delegate codex --review` to revisit files from that directory in a new session.
`run --workspace-stage DIR IMAGE COMMAND` selects a foreground VM workspace
with captured output, private HOME, no Agent defaults and denied guest network.
It stages the current project for native review by path. With
`--workspace-from STAGE`, start from a stopped, unapplied VM checkpoint of
the same project in a new empty stage. This copies project edits and first-touch
evidence. It does not restore guest processes or the private HOME. Ordinary image
containers and their bind mounts retain their separate lifecycle.

Implementation guards scan every Rust source recursively and exempt only the
crate-root `api.rs` and `lib.rs`. Negative fixtures verify that nested files
with those names and newly added adapters cannot add public inherent methods.

Private Docker and sandbox dispatchers borrow the same unmodified OS argument vector before CLI parsing.
The daemon consumes the checked Core supervisor response directly. Its registry
owns sandbox intent, TTL and reservations, not another VM lifecycle; only
reconciliation can establish that an instance is missing.
Guest launch/control/exit contracts come from `pvisor_init::api`. Host code
uses `GuestValidation` for admission; executable command construction stays in
the guest supervisor.

Network data-plane callers use `pvisor_overlaynet::api` and its declared traits;
policy records remain owned by `pvisor_core::network`.

`pvisor-cli` builds only `pvisor`. On Unix it discovers the separately built
`pvisor-agent` and [`pvisor-replay`](../replay/README.md) beside the installed executable and
forwards arguments without linking either application or parsing its options.

## Check local prerequisites

Run `pvisor doctor` in the same environment as the intended command. It
does not launch a workload, pull an image, contact an external service or
create a Session, container or daemon. It can start short-lived sandbox probes
and create an empty VM. It does not change installation or device permissions.

For a first image run on Linux x86_64 or Apple Silicon, gate the download on
the local VM probe:

```bash
pvisor doctor --check-vm && pvisor run --rm --network none alpine:3.20 echo hello
```

`--check-vm` returns `1` after writing the report if empty VM creation did not
pass (including unsupported probes) or firmware was not found. It works with
`--json` or `--verbose`. It does not require Linux Host staging or verify boot.
The host may download Alpine; the guest has no network. Expect `hello`.

After `hello`, try [keeping one file on Apple Silicon](../../docs/src/en/start/first-run.md#macos-stage)
or [staging a Linux bind](../../docs/src/en/start/first-run.md#docker-stage).
On Apple Silicon, `pvisor run --help` shows the VM example offline. Keep
`--workspace-stage`, review the stage by path and choose files with `apply -i`. An explicit
`--path` without `-i` or `--dry-run` executes immediately.

`pvisor doctor --json` writes one schema-1 object (`operation: "doctor"`,
`cli_version`, `platform`, `architecture`, `scope`, `checks`, `host_checks_passed`,
`vm`, `next_steps`). `host_checks_passed` requires all five local checks to be
available; it is independent of VM firmware and does not certify a launch. Without `--check-vm`, exit `0`
means the report was written, not that a launch will succeed. Output errors
return `1`, invalid operands `2` and unknown options `125`.

- `checks` maps `owner_executable`, `sandbox_scratch`, `fuse`, `filesystem_namespaces` and
  `network_namespaces` to `status` and `reason`. `available` applies only to
  the stated check; `unavailable` records a failed prerequisite, `unknown`
  an inconclusive or skipped probe, and `unsupported` a platform mismatch.
- Unix uses the Session owner's executable trust and identity checks. Linux
  opens `/dev/fuse` read/write without mounting it. After owner verification,
  separate temporary launcher probes test user/mount/PID namespaces with a
  synthetic root and user/mount/network namespaces with private loopback.
  Failure does not identify which step failed. Neither probe tests the
  combined `@host` workflow, FUSE helpers or writeback.
- `vm` contains the preflight report below. On Windows the empty VM probe is
  unsupported; this leaves WHP access unknown. Firmware discovery does not
  verify guest boot.
- Optional `cache_warning` describes an overlong Unix image cache socket path.
  This local check never contacts a server or changes `--check-vm` status.
  Only implicit discovery can fall back to the local pool for an overlong path.
- `next_steps` gives guidance for `host` (`@host`), `root` (`@root`),
  `image` (`run IMAGE`), `staged_bind` (`:stage`) and `onboard` (VM workspace).
  The demo checks Session owner trust, VM creation and firmware discovery before
  project detection or image preparation. It does not require Host staging. No check authorizes
  bypassing launch-time controls.

## Inspect VM availability

Read `vm` in `pvisor doctor --json` for the current-process VM preflight. It opens
KVM, validates API version 12 and creates an empty VM on Linux; Apple Silicon
tries an empty HVF VM and destroys it. It reports device/entitlement failures
without changing permissions. Firmware discovery is separate; bundled firmware
has not been loaded by this probe. `boot_verified` is always false. Rootfs,
guest tools, staging, output, apply and terminal capability require their own
workflow validation. The JSON command succeeds when it can report unavailable
capability; callers must inspect `can_create_vm` and `firmware`.

## Open a shell in a running Host Session

```sh
pvisor exec -it /absolute/path/to/stage /bin/sh
pvisor exec /absolute/path/to/stage sh -c 'pwd'
pvisor status /absolute/path/to/stage --lifecycle --json
```

Use `./stage` for a relative path. This requires a newly started Linux filesystem-isolated Host
Session with a live owner. Paused/stopped Sessions are rejected, not resumed.
The process inherits the existing sandbox and cannot override cwd, environment
or user. Interactive use needs `-it` and a terminal; terminal sizes and exit
codes propagate. Closing the frontend cleans only that exec's descendants.
Ending the main workload closes all attached shells. VM, non-Linux and
Landlock-only Session exec are unsupported.

Lifecycle JSON omits expensive filesystem/ledger inventories. Missing counts
are unknown; offline completion still validates the Bundle. These flags require
the updated native binary, not just an updated JavaScript plugin.

## Boundary

Embed [`pvisor`](../../crates/pvisor/README.md) for `PVisor`, Session/Execution execution and
`session_service::SessionService`. This application library exposes only `api`:
the stateless `Application` and its `CommandLine` process-entry trait. Call
`Application::run` once before creating threads or an async runtime. This entry
consumes process arguments/environment, owns terminal and signal setup, and may
replace or exit the process. It is not a reentrant embedding API. Public
declarations are platform- and feature-independent; parsers, parameter records,
companion discovery and terminal adapters remain private. Frontends call explicit
runtime APIs and retain request-local cancellation, admission fences and terminal
ownership. Managed startup consumes the runtime's admitted Session plan.
The CLI observes terminal outcomes with `PVisorBuilder::on_executor_output`
before teardown, without wrapping the selected executor. Session
state is read through immutable accessors, and native checkpoint deletion delegates
to the runtime service with the same request-local admission hooks. VM launch options are assembled through
`SessionSpec.vm_inputs` (`VmExecutionInputs`), and
runtime admission validates the typed inputs before starting any drivers. Each running Session owns its recorded private control socket; stopped Session operations
run directly in the caller. Stopped `status` and `review` retain exclusive Session
locking and owner validation without rewriting the diagnostic lock owner or syncing
it on acquisition/release. Required completion reconciliation remains durable.
Embedded execution publishes the same discovery record.
Execution-state fork may branch a running source from an immutable checkpoint.
The runtime's execution-operation lease fences source identity, checkpoint
references and request replay; the source retains its live Execution lease.
The CLI's policy preflight reads under that execution-operation lease without
claiming mutation ownership of the source Execution. Workspace fork and stopped
resume retain the source-directory exclusion required for their mutations.
Repeated suspend of an already suspended Session resolves its confirmed durable head
through the runtime, without requiring a live owner. Missing control endpoints
on running Sessions remain errors, not permission to treat them as suspended.
On a live Session, ordinary `resume` unpauses the VM. Supplying `--request-id` or
`--eager-ram` selects durable restore semantics instead: only a matching admitted
restore request can replay successfully; a fresh request cannot replace a live
Execution or silently become an unpause.
Deleting an unreferenced execution checkpoint uses the runtime Session lease and
snapshot-store reader fences even while the Session runs; suspended heads and child
references remain protected. Workspace checkpoint deletion still requires a
stopped source and its Execution lease.

[`pvisor daemon`](DAEMON.md#choose-a-service) is optional. Ordinary `run`
does not require a central manager. Use `-M` for same-user memory sharing,
or `daemon start --cache-server` for an image cache. Combine `--memory-pool`,
`--cache-server`, `--sandbox-server` and `--pressure-server` at startup.
`daemon status` and `daemon stop` address the selected same-user instance.
Use `pvisor pull` or `pvisor build`, then authorize local images with repeatable
`daemon start --sandbox-server --sandbox-image NAME=IMAGE --cgroup-root DIR`.
Both SDKs share the native guest engine. No separate image preparation is needed.
Use `pvisor image publish IMAGE --to URI` for lazy images and the Rust cache client to query files.
`pvisor daemon start --cache-server` serves image data, not VM memory.
`pvisor -- COMMAND` selects `run @root COMMAND` on Linux x86_64/KVM:
guest networking is off, writes stay staged and readable host files remain visible.
There is no fallback to a host process. Use an explicit image on other platforms.

Companion lookup resolves the running executable's real installation directory,
so Homebrew-style entry symlinks work on macOS as well as Linux. Companions in
that directory must remain executable regular files owned by the current user or
root, with no group/world write permission; the installation directory has the
same ownership and write-permission requirements. Lookup does not search `PATH`.

The CLI selects command presets and optional Gateway argument injection.
`--no-agent-defaults` skips personal files and command-specific defaults.
The former ZCode Gateway profile has been removed. Set routes explicitly
in `[[gateway.routes]]` and configure the client endpoint separately.
Fresh CLI commands, including Codex and ZCode, receive a baseline environment
and named `--pass-env` values. The executable name no longer adds persistent
write grants or disables a client's own sandbox.
`CODEX_HOME` is not part of the baseline. Keep disposable application state
under HOME or an XDG state root on Linux `--safe`. `--pass-env` alone does not
mount an external directory. If a tool needs libraries outside the projected
roots, grant the required path explicitly with `--safe --mount PATH:read`.

The Unix CLI uses `env_logger` when `RUST_LOG` is set. Use
`RUST_LOG=pvisor::execution=info` for brief startup and terminal diagnostics.

## Agent presets, Gateway and replay

Staging and reviewing files do not require a model client, Gateway, replay
or a running daemon. These features serve different purposes:

- **Policy** controls the current execution. The safe profile replaces positive
  network grants with the Agent preset or denies by default. Legacy
  `run --config host.toml --safe` grants port 443 on `api.openai.com`, `chatgpt.com` and `ab.chatgpt.com`
  for `codex`, `bash`, `sh`, `zsh` and `fish`; `claude` gets `api.anthropic.com`
  and `gemini` gets `generativelanguage.googleapis.com`. Selection uses the
  executable basename, not `--name`. Other commands get no preset hosts.
  `--no-agent-defaults` skips these grants, not isolation or workspace policy.
  `--overlaynet-allow HOST:PORT` replaces the preset list. The Host selective
  proxy is cooperative: direct sockets can bypass it. `run @host` stays offline.
  `--strict` on `spawn` requires enforcement evidence for requested capabilities;
  recording traffic does not satisfy that requirement.
- **Gateway** routes model traffic in builds with `gateway`. With configured
  routes, `gateway.mode = "route"` suppresses direct Agent grants. A route
  selects an upstream, not a general workload allowlist. Gateway never stores
  model conversations. Captured stdio is independent.
- **Evidence** describes what happened. `status` and `review` summarize execution
  and staged changes. The Run Bundle and completion receipt support completion
  checks; a trace is not a substitute for them or approval to apply files.
- **Replay** consumes a supported agent-native trajectory, not a Run Bundle.
  Managed replay launches a new outer Run via
  `run --config` with its own policy and safe settings. It does not restore
  a checkpoint or undo earlier network calls.

## Command help and live VM controls

On Unix, `pvisor`, `pvisor --help`, `pvisor -h` and `pvisor help` show the same
command list. Common commands follow Docker's order; other groups are alphabetical.

| Group | Commands |
| --- | --- |
| Common Commands | `run`, `exec`, `ps`, `build`, `pull`, `images`, `version`, `info` |
| Management Commands | `builder`, `compose`, `container`, `image`, `network`, `system`, `volume` |
| Commands | Other container and image operations, including `inspect`, `kill`, `export` and `help` |
| Coding agents | `onboard`, plus `agent` when the trusted companion is installed |
| Core changes | `apply`, `drop`, `review` |
| State management | `checkpoint`, `fork`, `resume`, `status`, `suspend` |
| Optional integrations | `replay` when the trusted companion is installed; otherwise this group is omitted |
| Infrastructure | Built-in `daemon`, `doctor` |

Use `pvisor container --help` to list commands and aliases. A bare management
group prints help to stderr and exits successfully. `pvisor help container run`,
`pvisor --help container run` and `pvisor container run --help` show the
same options and examples. The same applies to nested built-in commands
such as `pvisor help image pull`. Each option section is sorted by
long name. Unknown CLI options exit with 125. Missing arguments and invalid
values retain their command-specific exit codes. Options following the
workload boundary are passed to the workload.

`pvisor -v` and `pvisor --version` print `pvisor VERSION`. `pvisor version`
reports the local client version and platform. `pvisor info` and `pvisor system info`
report the local inventory without initializing stores. A missing catalog is
empty; an invalid catalog is an error. Images are counted by ID, not tag.
Unknown states are reported separately from stopped containers. None of these
commands requires Docker or contacts a Docker daemon. `version` and `info` accept
`-f`/`--format` with `json` or the same field templates as `inspect`.

```bash
pvisor version --format '{{.Client.Version}}'
pvisor system info --format json
pvisor info -f '{{.ContainersRunning}}'
```

```bash
pvisor run --name coding --network none @host sh -c 'echo hello > hello.txt'
pvisor review coding --diff
```

Interactive review suggests the named picker. Check its current target and
selection before confirming. For a separate approval, check `pvisor review coding --details --diff`
and use its `apply` suggestion with your chosen relative path.
It pins the stage and includes `--reviewed ID`. Scripts can take the same ID
from `review --json` at `review_context.review_id`. If unavailable, do not
fall back to an unguarded apply. Checkpoints and stages with a pending or
unreadable apply ledger do not provide this handoff.

`apply SOURCE --reviewed ID --path src` rechecks the inventory, not the path
selection. It binds the execution, workspace generation, most
recent committed batch, writeback scope and the entire staged inventory.
Regular files are streamed in full, including binary files and files omitted
from the bounded diff. A changed symlink, unselected edit or partial apply
also requires a fresh review. A mismatch blocks preview and execution (exit 3).
The ID is not an approval, a snapshot or a reservation: keep external writers
out of the stage throughout review and apply. Target conflict checks still
apply. For an approval handoff, pass the nonempty preview's `approval_id`
back with `--approved` and exactly the same source, scope and selection.
This binds the selected entries and required dependencies, not just the
inventory. The picker uses the same binding. These IDs detect drift; they
do not authenticate the approver. See the [offline exercise](../../examples/pvisor/02-changeset-management/README.md).

For non-interactive preview or execution, `--require-changes` turns an
empty explicit selection into `blocked` (exit 3) without writing. It requires
at least one match overall, not one per path. Check `selected` and `required`
for stricter policies. Without the option, empty selections remain successful.

Text dry runs print a copyable `--approved` command for a ready selection
with shell-safe arguments. A skipped or truncated `--diff` suppresses the
command. Running without `--approved` starts a new decision.

After partial acceptance, review the remaining inventory again. With terminal
input, plain `drop SOURCE` prompts by default and requires terminal output.
Use `drop -i SOURCE` to require both terminals explicitly. Redirected input or
output and `--json` require `--reviewed ID`; output format never authorizes discard.
The prompt shows every remaining path. Enter cancels (130); `y` then
Enter discards only if the inventory still matches the prompt. No stage locks
are held while waiting for input. In scripts, use the new
`drop SOURCE --reviewed ID` suggestion only to discard **all** of it, including
changes outside project scope. `drop --json` reports `dropped` or
`already_dropped` on success. A pending apply blocks discard. Retrying an
already committed discard can finish cleanup; it never undoes accepted writes.

`rm -i NAME` confirms discard and name release for one stopped `@host` or
`@root` task with pending changes. The two operations are not atomic. If name
release fails after discard, check `ps -a --no-trunc` before retrying plain `rm`.
Image containers, multiple names, force and volume removal are not supported by `-i`.

Use `--store DIR` for task lookup and `export -o` for the output.
Use `review --details` for evidence, `review --details --diff` to include
the project diff and `review --json` for scripts.

Native tasks use `--vm`, then `run.executor` from
the selected configuration, otherwise Host. Other options never select a
backend. Use `--rootfs` only with a VM. Session proxy and Gateway
admin listeners default to `127.0.0.1:0`; fixed ports are used as supplied.

`--overlayfs-max-size` checks the sum of regular-file sizes in the final
changeset, not peak disk usage. An over-limit successful command produces a
failed Session and a nonzero CLI status; its staged changes remain reviewable.

Choose a new `--result-file` path for each run, preferably outside the project.
This host output is not staged; `drop` cannot remove it. Existing files,
directories and symlinks are refused before launch. A destination created
during execution is never replaced; inspect the task before retrying.

`run --config task.toml --result-file FILE` publishes the finalized Core `ExecutionResult`
as plain JSON, including failed workloads and nonzero exit codes. Relative paths
use the launch directory; missing parent directories are created, and the result
file is owner-only (`0600`). Publication follows Execution completion and preserves
the workload's exit code on success. A write failure returns a CLI error while
retaining the completed Run Bundle and completion receipt; it does not rerun the
workload or undo its side effects. Failures before a ExecutionResult exists do not
produce a result file.

The result destination must resolve outside this Session's storage directory,
including an explicit `--stage` directory. Session storage is opaque: exports
cannot target its Bundle, completion receipt, upper, preimages or an arbitrary
subdirectory. This is rejected before starting the workload or publishing Session
artifacts; preflight may leave an empty storage directory that can be reused.
Choose an external directory instead. External files named `run-bundle.json` or
`completion.json`, and siblings such as `stage2` beside `stage`, remain valid.
Existing path ancestors are resolved for admission, not reserved against later
concurrent path rebinding.

Prepared Host JSON `--spec` requires `--result-file` and accepts only `--stage`
alongside it. Set timeouts, resource limits, environment and
policy in the SessionSpec. Other overrides are rejected before opening the spec or
launching an owner. The result uses the same outside-Session-storage rule and
uses the `DelegatedSessionOutput` envelope with one `result` field.
Without `--stage`, the CLI creates a private temporary directory (0700) and
checks its Run ID marker before removal. An explicit stage is never temporary.

`apply SOURCE` defaults to the recorded project. SOURCE is required: a Session ID,
stage directory, workspace selector (including `last`), or staged-bind instance
name/ID (with `--mount` when needed; see the container profile below).
Upper directories and internal stage paths are refused as apply sources; shared status/inspect
selectors are unchanged. With no selection, it opens a picker only when both
stdin and stdout are terminals; explicit `--path`, `--include` or `--all`
executes without prompting unless
`--interactive` is requested. `--all --exclude GLOB` is allowed; `--all` cannot
combine with `--path` or `--include`. Exclusions alone require `--interactive`.
Paths start at the project root, not the shell directory. If both spellings
match, preview and use `--approved` or choose interactively. A zero-match
`--path` preview returns `no_changes` without an approval ID. With `--dry-run --diff --json`,
check `diff_summary.complete` before relying on the selected text diff;
skipped entries and truncation make it false. Inspect dependencies separately.
`apply_diff_json: true` in `pvisor --capabilities` advertises this combination.
See the [apply reference](../../docs/src/en/reference/cli.md#apply) for the complete
argument, JSON and exit-code contracts.

`inspect --files` owns its read-only view until command cleanup finishes, including when
the command cannot be launched. Early errors attempt to release the view while
preserving the original command error and the Session's proposal and completion
records. Local cleanup removes only the empty invocation directory; failed
unmount or removal can retain it. Remote cleanup requests unmount from the live
owner but does not guarantee removal of the owner's enclosing directory.

Apply rejects `--target`, `-o` and `--output-dir`. Use `--store DIR` for Session lookup;
the writeback target cannot be redirected. The runtime entry point is
`SessionService::apply_command` with `ApplyCommandRequest` and a schema-1
result.

TOML `[run] profile = "safe"` selects the same preset as `--safe`. Explicit
`--filesystem host` conflicts with the safe profile and fails before workload
execution. Ordinary runs report `safe_profile_requested = false`. Managed replay
uses `run --config`, preserves the safe request and returns the outer exit status.
After an interrupted new Execution, `status` reconciles a committed completion or
reports `unknown` while preserving its stage; missing completion is never success.
`review` displays `UNKNOWN` for an uncommitted completion,
with the retained stage and an existing `status` reconciliation entry point.
Its `--json` form returns `state: "unknown"`, `COMPLETION_UNCOMMITTED`, reason,
identities and recovery selector instead of a fabricated Bundle or safety summary.
This read-only diagnostic exits successfully; it does not authorize apply/drop.
`status <selector> --json` reconciles available receipts under the existing locks;
a missing receipt keeps the outcome unknown. Corrupt evidence remains an error.

Status JSON and text share the runtime's projected `state`; liveness does not
imply running. Live pause is `paused`, cancellation teardown is `cancelling`, and
confirmed native suspension is `hibernated`. The selected Execution and applied
history position come from one atomic `Execution::snapshot()` observation.

Status JSON uses `schema_version: 3`: `run` is a display summary, with an explicit
`stage` and a possibly shortened `command` (`command_truncated`). Historical
`checkpoints` and `apply_history` arrays are replaced by
`workspace_checkpoint_count` and `apply_batch_count`; `execution` contains counts
rather than capture/resume/fork receipt maps. Observations contain aggregate
counters, their live/durable source and at most five bounded denied samples.
Full execution records and per-path tables are not returned. Live owners also provide
`execution_progress` (queued/in-flight counts and uncertainty).
`apply_batch_count` includes pending attempts; `apply_summary` distinguishes
committed and pending records. `review SOURCE --history [--json]` lists
batch IDs, phases and paths without recovering or retrying writes. A missing
`review_id` blocks approval; check `review_context.unavailable_reason`.
`review_context.file_view: target_unavailable` withholds the current inventory
when the comparison root is unavailable. History remains independent of it.
Lifecycle-only status reports `writeback_checked: false`, even after completion.
Use checkpoint list/review and the retained owning records for details. Live
protocol 2 reports an incompatible old owner instead of guessing its schema;
drain old Sessions through their owning executable before replacing an installation.

`review` counts project, environment and unclassified paths and prioritizes
deletions, type changes and opaque directories in its eight-path project summary.
`review --files` lists the complete path inventory without contents or logs.
Use `review --details` for the execution evidence and
guarded discard command. `review --json`
retains the full manifest. `--details` can accompany `--diff`, not `--history` or `--json`.

`review --diff` and apply preview read regular files through component-wise
no-follow descriptors, including ancestors of the recorded roots. Symlinks,
special/unreadable files and files exceeding the per-file budget are skipped
explicitly. Binary detection checks the entire bounded input, including UTF-8
validity. The external diff renderer receives private copies of those checked
bytes, never the original paths. Review reads the currently available lower
files; it does not reconstruct a historical baseline or certify that apply will
succeed. Concurrent content writes can still change those lower files; use apply
preview for conflict checks. JSON retains the existing changeset contract.

Rendered diff bodies share one byte budget across files. Review and apply preview
report clipping even inside the final file; an exact fit is unmarked unless
another candidate is omitted. Notices and selection summaries are outside that
body budget. Clipping retains a valid UTF-8 prefix without adding replacement
characters; a partial character is omitted, so up to three budget bytes may
remain unused.

Live VM flags are command-local. Help lists actions, not debug endpoints:

| Command | Accepted live VM flags |
| --- | --- |
| `status` | `--vm-socket`, `--vm-session-id`, `--vm-execution-id` |
| `suspend` | The three identity flags plus `--vm-pause`, `--vm-offload`, `--vm-ram-file` |
| `resume` | The three identity flags plus `--vm-load` |

Place these flags after the supported command. Normal status/suspend/resume
resolve the owner from the Session record. `--vm-socket` is a debug override under
`/tmp/pvisor-host-<UID>` and requires the two explicit identity flags; positional
selectors must then match `--vm-session-id`. Pause and offload are mutually exclusive;
`--vm-ram-file` requires offload. Resume with a live owner continues the same
Execution; stopped resume restores a sealed checkpoint.

The frontend self-executes one owner over an inherited private socketpair. The
owner remains in the original session, owns descendant cleanup, and installs
signal handlers before unblocking signals. Interactive Sessions use the original
controlling terminal and may receive Ctrl-C directly; foreground ownership is
restored at exit. Cancellation retains the two-second running-executor grace.
Once the executor returns a terminal outcome, the owner allows the existing bounded
45-second finalization grace for filesystem capture and completion receipts, even
before public terminal status is published. Missing receipts remain unknown.
Other commands never start a worker. Live commands execute
inside the starting owner binary through `pvisor-instance-control-4`; compatible
caller binaries need not have matching digests. Stopped operations take the Session
root's `session.lock`. Apply/drop refuse an owner still holding stage. See the runtime
README for socket validation, lost-response ambiguity and platform limitations.
Live VM requests are foreground-only and carry an exact Session/Execution target plus
either recorded discovery or an explicit debug socket. They are not serialized
into the Session owner bootstrap protocol and cannot launch, restore or lock a Session.
Ordinary resume of a live owner uses the same live-control execution path;
stopped resume retains its checkpoint restoration path.
The explicit `--vm-socket` debug override still uses the older SDK exchange;
its response wait currently ignores CLI cancellation. Runtime Overlay and native
capture sockets also remain in use. See [internal channels and cleanup order](../../docs/src/en/design/architecture.md#owner-internal-control).

Help, version and doctor queries emit no startup logs. Execution startup markers
are disabled by default; set `PVISOR_STARTUP_TIMING=1` to enable checkpoints,
persistence timings and frontend/owner correlation records. This changes diagnostics
only; workload output, boundary/staging notices, warnings, errors and Run Bundle/review
guidance remain visible. Enabled markers are emitted after command parsing and do
not measure complete process entry.
Stage arguments in printed next-step commands use POSIX shell quoting, so paths
containing spaces, apostrophes or expansion characters remain one literal argument.
The generated `help` command never defaults to `spawn`.
`PVISOR_STARTUP_PROFILE=1` additionally records `cli.entry_to_parsed`, measured
from this frontend's `main` entry and emitted only after informational commands
have returned. This includes internal dispatch checks and parsing, but excludes
the OS loader before `main`. Checkpoints `cli.owner_image_begin/ready`,
`cli.owner_spawn_begin/returned`, and `cli.owner_request_sent` distinguish image
verification, process creation and request dispatch. Owner bootstrap remains a
bound aggregate, including its own verification before environment restoration.
The [startup diagnostic collector](../../benchmark/startup/startup_profile.py)
keeps process-relative spans separate from host checkpoint gaps and workload Ready.

The frontend verifies and pins its own executable before launching its owner;
there is no user-wide digest admission or generation socket. Before replacing an
installation, drain Sessions and stop `--pvisor-internal-host` using its owning executable.
Records without live control expose disk state only.

## Run a staged Host command (Linux)

```sh
pvisor run --network none @host sh -c 'echo hello > hello.txt'
pvisor review last --diff
pvisor apply last --path hello.txt
```

`run @host COMMAND ...` and `container run @host COMMAND ...` select a foreground
Host process, not a VM. Both pin the Host backend and use the safe preset
for Linux FUSE staging and required sandbox controls.
The default and only network is `none`: a private network namespace, no
command-derived grants and no Gateway routing. Scoped network policies and
configured Gateway routes conflict with this mode. Existing experiments needing
the cooperative proxy can use `run --config host.toml --safe` with `run.executor = "host"`.
`--name` names the container; `-i` and
`-t` request inherited stdio (`-t` requires an existing terminal). Otherwise
`@host` detaches terminal stdin without changing redirected files or pipes. Other container
options, including bind mounts, detached operation and guest limits, are rejected.
Both `@host` and `@root` accept `--timeout`, `--result-file` and
`--no-agent-defaults` through the native task launch path. Plain `run IMAGE`
rejects these flags before image lookup. An offline `--workspace-stage` task
can use `--timeout`; `--stop-timeout` is a shutdown grace period, not a runtime
limit. No VM failure selects `@host`.

On macOS, Host writes are direct; `--filesystem sandbox` can restrict writes
with Seatbelt but does not stage them. Use a VM image or prepared Linux rootfs
for a staged workspace. `@host` and Host staging requests fail before execution.

## Staged system experiments (Linux preview)

On Linux x86_64 with KVM, put `@root` in the image position to run host-installed
tools without pulling an image. This creates a foreground container in a VM with
host `/` as a live, read-only lower. Unlike `run --config vm.toml --rootfs host`, it retains
**whole-rootfs changes** after exit, not just workspace edits. Concurrent host
changes remain visible.

```bash
pvisor run -it --name experiment @root /bin/sh
# In the shell: echo changed > example.txt; exit
pvisor review experiment --diff
pvisor apply experiment --path example.txt --dry-run --diff
pvisor apply experiment --path example.txt
# If other changes remain, review them before discarding them with pvisor drop -i experiment.
pvisor rm experiment
```

With `@root`, `-v PATH:/:stage` selects an unused host directory for the retained
changes, not a directory to mount. Omit it to use
`PVISOR_RUN_HOME/SESSION_ID` or `$HOME/.pvisor/runs/SESSION_ID`; the command
prints the path to review. At most one storage path is accepted. Other mounts
are unsupported. This differs from an image run's `-v HOST:GUEST:stage`, where
`HOST` is the bind source and writeback target.

Supported launch options include `-i/--interactive`, `-t/--tty`, repeated
`-e/--env` and `--env-file`, `-w/--workdir`, `--name`, `--cpus` (1–8),
`-m/--memory`, and `--network bridge|none`. Tokens after `@root` belong to the
workload. Use the container name or ID for review. The printed stage path
and `last` in the launching workspace remain valid Session selectors.

Defaults are 2 vCPUs, 512 MiB RAM, the current working directory and no guest
network. Explicit `--network bridge` enables controlled IPv4 TCP/DNS egress using
the Session data plane, not membership in the Docker container bridge. A command's stdin
is closed unless `-i` is supplied; no COMMAND selects a shell with stdin attached
and uses a PTY when launched from a terminal. `-t` requires a host terminal and
allocates a guest PTY, combining stdout/stderr; without `-i`, stdin remains
`/dev/null` even with `-t`. Without `-t`, explicit commands use separate non-TTY
streams. This foreground container appears in `ps` but does not accept
container lifecycle options such as `-d`, `--rm` or `--restart=always`.
Personal Agent defaults are not loaded. Existing workspace/network policy defaults
still apply. `PVISOR_STAGE=1` identifies the environment to scripts.

Exit, including a nonzero workload exit, retains reviewable
changes. `drop` discards only pending changes, not already applied paths or external
side effects. HOME and other readable host files, including credentials, remain
visible: this is write staging, not a confidentiality boundary. Cache management
credentials and implicit loader paths retain the VM's existing environment scrub;
explicit `-e` values have Docker precedence. Unset entries remain absent, including
HOME, PATH and TMPDIR.

Accepted native, `run @host` and `run @root` launches register discovery in the
selected default Run home even when storage points elsewhere. `last` selects
the enclosing stage when invoked inside it. Elsewhere it selects the latest
Session in the nearest registered workspace. Both apply while running and
after failure or timeout. The same workspace scope applies when the current
directory is also the Run home. A symlink at a former project path does not
transfer Session discovery to its new target. If the current directory cannot
be resolved, implicit selection fails instead of falling back to another Session.
Outside the stage, older records without a canonical workspace path need an
explicit ID or stage path.
Registration does not replace a conflicting index. If it fails after launch,
the CLI cancels/drains the accepted workload and reports the explicit stage
for inspection; partial effects may remain. Use the printed stage path if its
default-home index is stale or unavailable.

### Applying project changes

For `run @root`, ordinary `apply` selects only changes
beneath the recorded launch-time project, even though the stage retains the whole rootfs. Paths and
globs are project-relative; outside-project changes remain staged. Non-root
project apply is supported within this restricted contract:

```bash
pvisor apply ./experiment
pvisor apply ./experiment --path src --dry-run --diff
pvisor apply ./experiment --all --exclude 'build/**'
pvisor apply ./experiment --path src --dry-run --json
```

The picker starts with nothing checked when no positive selection was supplied.
Use ↑/↓ to move, Space to toggle the eligible subtree (`[~]` indicates a
partial selection), `a` for all eligible paths, `n` for none,
`d` for a diff, Enter for preview, and `q` to cancel. Preview offers `y` to apply,
`b` to go back, `d` for a diff, and `q` to quit. Explicit selection with
`--interactive` preselects matching paths. Execution checks the preview's
expected-plan token; a changed plan requires a fresh preview and confirmation.
The picker verifies the selection ID internally. Noninteractive previews and
JSON retain approval IDs for handoff. A recovery warning still shows the batch ID.
`--dry-run --diff` collects the text under the preview's observation locks.
Requesting a diff from an existing picker preview rechecks that plan first.
No lock is held while waiting for confirmation. Stop external writers to the
stage and target before review; these locks coordinate pVisor operations only.

The runtime supplies candidate exclusions in one inventory response; the picker
does not probe each path with a separate plan or interpret blocker text.
Conflicting selections can still be adjusted, while pending apply, discarded
stage and failed admission refuse entry to the picker.

`--dry-run` does not write the target, journals, ledger or recovery state and
does not consume staged changes. Preview locks open only existing lock files
and leases: missing `session.lock` or required lease files fail closed, without
creating them. `run @root` precreates these observation locks at startup. Old
stages missing them remain blocked; preview does not install a compatibility
adapter or repair storage. Apply still requires a stopped Session and valid
completion evidence.

New rootstage Sessions capture `ProjectApplyScope` version 1: a canonical project
root other than `/`, with its device/inode identity. The scope is bound into the
ExecutionRecord and Run Bundle by the completion receipt and revalidated before
writeback. A changed directory identity or missing/mismatched binding blocks
apply. Older rootstages without that launch contract cannot gain project
authority from the current directory; recreate the stage for project apply.
Ordinary workspace stages apply only to their owning overlay's recorded target.
Fresh writable stages also bind that target to its original directory identity:
preview and apply refuse a replacement directory or a symlink to a different
target. Restore the original directory to retry. Older ordinary stages without
the identity retain path-based apply; recreate them if the target has moved.
Neither that target nor a rootstage's bound project root can be overridden;
there is no fallback that infers or expands writeback authority.

The restricted rootstage project path supports regular file additions, edits
and deletions, plus required new directories. It rejects symlinks, special
files, opaque changes, directory deletion/replacement, existing-directory
metadata changes and project-root changes. Non-root callers also need
owner-readable logical file modes: a logical `0200` write-only file is rejected
before writes because crash recovery could not safely reread it. New directories
must be caller-owned and owner-readable/searchable. Private backing permissions
do not relax these logical-mode checks.

No matching changes is a successful no-op: execution prints
`No matching staged changes`. A pending apply instead returns `blocked` without
implicit recovery. Keep the stage, apply ledger and recovery evidence for
inspection and explicit reconciliation; retrying is not an automatic recovery
procedure, and no new recovery CLI is provided. An execution error can leave
partial target writes. Apply does not run tests automatically or provide a
multi-file transaction; validate the result separately and stop concurrent
writers. Exit codes are `0` success/no changes, `2` argument errors, `3` blocked,
`1` execution/service errors, `125` unknown options and `130` cancellation.

### Applying system changes

Advanced `apply --rootfs` explicitly selects the recorded system `/` target instead of
the project. It requires a positive selection (`--path`, `--include` or `--all`)
or terminal interaction. Paths are relative to `/`:

```bash
# Initial privileged workflow: create and review as root, in root-controlled storage.
sudo -H pvisor run -it -v /root/pvisor-stages/config-edit:/:stage @root /bin/sh
sudo -H pvisor review /root/pvisor-stages/config-edit --diff
sudo -H pvisor apply /root/pvisor-stages/config-edit --rootfs --path etc/example.conf
sudo -H pvisor drop -i /root/pvisor-stages/config-edit
```

This preview **does not elevate or import an ordinary user's stage**. Same-UID
Session locks are preserved; rootfs apply requires effective UID 0 and a root-created
stage whose canonical directory and ancestors are root-owned and not group/world
writable. `/tmp` storage is therefore not eligible. `--rootfs` applies only to
the recorded `/` target; ordinary apply cannot redirect a workspace stage to `/`.

Rootfs apply supports ordinary file changes and required new ancestor directories.
Directory deletion/replacement, opaque replacements and root metadata changes
are rejected before preparing a new apply. Select supported file paths or drop
unsupported changes. Private backing preserves logical guest ownership/modes;
its physical owner-access permissions and private control xattrs are not published
to the host. Importing source objects with POSIX ACLs is currently unsupported and
fails closed rather than changing ACL semantics. Other special-file and
unprivileged ownership limitations remain those of the VM/OverlayCore adapter.

**This is not an atomic system upgrade or rollback mechanism.** Package files,
configuration and package databases can be interdependent; arbitrary path selection
may leave them inconsistent. Native VM success does not validate host services,
devices, the bootloader, initramfs or the next boot. Review and back up the system
before any privileged apply; stop concurrent target writers. Network API calls,
database writes and sent messages cannot be undone by drop. Linux x86_64/KVM is
the initial supported target; macOS host-root staging is rejected explicitly.

Validation: `mise run test -- pvisor-cli -- -E 'binary(stage_cli)'` checks ordinary
CLI contracts. With KVM and matching GNU firmware available, set
`PVISOR_TEST_LIBRARY_DIR=/absolute/firmware/directory` and run
`mise run test -- pvisor-cli -- -E 'binary(stage_cli)' --run-ignored only` for the
native host-root workflow. It writes only isolated temporary fixtures and never
applies to the real host root.

## Docker command profile (experimental)

The full profile in this section applies to Linux and Apple Silicon macOS.
Windows currently provides the separate native WHP subset
documented under [Windows container commands](#windows-container-commands).
On Linux x86-64, `pvisor run --managed-memory IMAGE ...` opts the ordinary
container VM into host-only native offload/resume controls with private raw RAM
backing. This does not start a pressure scheduler, import templates, change OCI
cache lookup, or trigger offload merely because a VM is idle. A cooperative
replay owner reserves/binds it through the `daemon start --pressure-server` socket, reports
safe waits and obtains a request permit before using the existing guest exec
channel. Do not mix direct interactive/exec/background access with those waits.
The flag conflicts with `--memory-pool`, `-M` and `--shared-kernel-base`; omission
preserves ordinary main startup. This backing is uncompressed, not the historical
compressed replay runtime. See the runtime's independent-container contract.


`pvisor run IMAGE`, `run @host` and `run @root` share `ps`, `inspect` and
`wait`. Each container ID is its Session ID. Use `ps -a` after exit.
In a terminal, `ps -a` adds `CHANGES` when the listed containers include a
staged profile or bind. It uses the aggregate inspect state, not a tree scan:
`staged` does not guarantee a nonempty inventory. Redirected tables, `-q`
and `--format` retain their existing shapes. Use `review NAME --files` for
actual paths. For staged output use `export NAME --path FILE -o NEW_DIR`
instead of `cp`; export does not clear pending changes.
Foreground targets register their names in `PVISOR_RUN_HOME`; image containers
live in `PVISOR_DOCKER_HOME`. Keep both settings stable. A name must be unique
across the selected homes. Without `--name`, a foreground target uses its ID.
Staged safe Host `spawn` tasks register by ID. Their
`--name` values remain repeatable labels. Direct Host tasks are not promoted.

`exec NAME COMMAND` requires a running image VM or a Host owner with an exec
broker. In contrast, `exec --name retry NAME@2 COMMAND` creates an independent
offline VM from a stopped, unapplied OCI stage. See [versioned execution](../../docs/src/en/reference/cli.md#version-exec).
`kill` and `stop` target the main Host workload through the Linux
PID-namespace broker, or the main guest process group through PID 1 on
`@root`. The guest signal channel does not provide `exec` or take over stdin.
Check `Pvisor.SignalSupported` separately from `Pvisor.ExecSupported`.
`kill ./stage` explicitly requests cooperative cancellation.
Non-interactive `run @host` and `run @root` commands mirror both output streams
and retain their bounded prefixes (default 1 MiB each) for `logs [-f]`.
Captured output may contain secrets. Interactive terminals are not recorded.
`status`, `inspect --files`, `review`, `apply`, `drop` and project export share
stage selection. `rm` releases the name after confirmed exit and resolution of
pending changes, preserving the stage and evidence by Session ID. `rm -f`
cannot bypass review. Neither foreground profile supports `start` or `restart`.

An unknown top-level command exits with code 2 without launching a host program.
A bare `--` requires a command. Task options at the root, including `--config`
and `--spec`, are rejected. Choose `run --config` or `run --spec`.
This makes a literal `alias docker=pvisor` safe from accidental host-command fallback.
Each image container is a `Session<ContainerProfile>` with its own Linux VM and supervisor,
started as the current host user. No
central Docker daemon, privileged helper or shared Linux VM is required.
Guest root is independent of host root; the image's `User` is respected.
Docker defaults are translated on the host into generic guest launch options.
Sessions, container workloads and exec share one guest launcher and PID-1 reaper;
the optional control transport does not implement a separate supervisor.

```bash
pvisor pull alpine:3.20
pvisor run --rm alpine:3.20 echo hello
pvisor run -d --name redis -p 127.0.0.1:6379:6379 redis:7
pvisor exec -it redis redis-cli
pvisor logs -f redis
pvisor stop redis
pvisor start redis
pvisor rm -f redis
pvisor images
pvisor rmi redis:7
```

Opt in to the shared daemon memory pool on Apple Silicon macOS or Linux:

```bash
# Optional: start explicitly; auto also starts it when absent.
pvisor daemon start --memory-pool
pvisor run -d -M --name redis redis:7
pvisor run --config vm.toml -M --rootfs image=alpine:3.20 -- /bin/echo hello
pvisor daemon status
pvisor daemon stop # Retains the pool and live VMs.

# Explicit instances/sockets remain supported:
pvisor daemon start --memory-pool --state /tmp/pvisor-pool
# Using the socket printed by the daemon:
pvisor run -d --memory-pool /tmp/pvisor-pool/memory-pool/pool.sock --name redis redis:7
```

`-M` selects `run --memory-pool auto` or, for a native VM, `vm.memory_pool = "auto"`.
It takes no argument, so `pvisor run -M alpine` keeps `alpine` as the image.
It conflicts with an explicit pool option. The long forms remain supported.
`auto` discovers a same-user daemon independent of the current directory, or
starts a detached manager with a memory pool. It re-executes the current
`pvisor` binary; PATH cannot supply a replacement. Omission of the
pool option starts no daemon. An explicit socket is never auto-started/replaced.
The default private instance directory is canonical `/tmp/pvisor-daemon-UID`;
export `PVISOR_DAEMON_HOME=/absolute/private/directory` in all client shells to
select a custom instance (`pvisor daemon ... --state DIR` overrides it for that
command). Start/status JSON advertises the protocol, manager identity and pool
configuration. Capabilities are fixed at manager startup; absent capabilities,
incompatible protocols/modes, failed readiness and lost pool owners are errors,
with no silent fallback. Logs are in the instance's `manager.log`.
For native tasks, set `memory_pool = "auto"` under `[vm]`;
the runtime receives a resolved socket. Embedding callers still pass explicit paths.
Session owners ask the launching frontend to resolve `auto` over their private
bootstrap channel. Shared services therefore survive Session completion and
request descendant cleanup; ordinary workload descendants remain owned and cleaned.

The private same-user socket is canonicalized and saved with the container;
`start` reuses it and fails if unavailable. Guest mounts/rootfs must not expose
the pool directory or an ancestor. Apple Silicon uses a private, unlinked RAM
backing file. The default daemon mode compresses cold blocks and restores private
RAM on access. Opt-in `--memory-pool-mode physical-pages` on the daemon instead
merges equal resident 16 KiB pages: reads stay shared and writes use COW. **On macOS,
pool loss terminates dependent VMs.** Stopping the service manager leaves its
detached pool alive; drain containers before stopping that pool. Linux negotiates
the existing physical or sealed-compressed protocol. Omitting `--memory-pool`
preserves ordinary container RAM behavior. The feature is experimental; encoded
pool size does not establish net host-memory savings. See the [daemon contract](DAEMON.md#optional-daemon-owned-memory-pool).

On Apple Silicon, `--shared-kernel-base DIR` additionally enables a common,
read-only boot-kernel baseline with private COW writes. The daemon creates a
private `<state>/memory-pool/shared-kernel` directory and includes its canonical
path in standalone readiness JSON. For example:

```bash
pvisor run -d --shared-kernel-base /tmp/pvisor-pool/memory-pool/shared-kernel alpine sleep 3600
```

Containers using the same directory and firmware reuse one backing inode.
This flag shares initial kernel RAM. Add a `physical-pages` daemon pool to
merge equal runtime heap/cache pages as well; host 16 KiB page alignment limits
which guest pages can merge.
The flag works independently of `--memory-pool`, or alongside it: both pager modes
exclude the shared kernel. A baseline-only container retains its mappings after
daemon exit or cache-path removal. Snapshot profiles and whole-VM offload are
unsupported for this mode. Keep the directory private and outside guest mounts;
never modify/truncate its files. Cache files have no automatic GC and are outside
the compressed-pool byte budget. The feature is opt-in and does not establish a
net memory-saving percentage. `stop`/`start` retains the directory selector.

Pulls report metadata resolution, per-layer downloaded bytes and transfer rate,
checksum verification, extraction and cache hits. Progress goes to stderr: a
terminal redraws the active layer's bar; redirected output uses plain, throttled
status lines. Extraction has a phase indicator rather than an estimated percent.
The same display is used when `run` automatically pulls a missing image.

`pull --platform linux/amd64` or `linux/arm64` selects the image architecture;
`linux/arm64/v8` is accepted as an alias. Omission selects the native platform.
Pulling a foreign image is supported, but `run` and `start` reject foreign images
before launching a VM: CPU emulation is not implemented. `run --platform` asserts
the native platform, including for cached images. Each local reference holds one
platform; pulling the same tag for another platform replaces that reference,
while existing containers keep their pinned images.

Docker's grouped spellings include
`container run/exec/ls/start/stop/restart/wait/cp/rm/logs/inspect/kill/export`,
`image build/pull/ls/rm/inspect` and `system info`.
`ls` accepts `list` (`container ls` also accepts `ps`)
and `rm` accepts `remove`. These dispatch to the same implementations and retain
the corresponding container or image semantics. Unsupported grouped commands fail during parsing,
without falling back to Session execution.

`run --help` (or `help run`) displays help. `run -h` is not a help alias:
Docker reserves it for hostname, which is currently unsupported. Root `inspect`
queries containers and images only; `--type container|image` restricts lookup.
`--` ends options, even when an operand matches an existing stage. Use `status`
for Session metadata and `inspect --files [SESSION] [--checkpoint ID] [-- COMMAND]`
for a native task's read-only view. Only `--files` enables a shell or command.
`container kill` always signals containers. Top-level `kill` accepts both
container and native task selectors. Native cancellation supports KILL/TERM only.
Use `./stage` or an absolute path for a local task; a bare name never selects
a local directory. A registered container ID retains its signal behavior.
Grouped `container inspect/kill/exec` reject task options. Multiple selectors
are processed in order. Each Session gets its own identity check and lock lifetime.
An ordinary lookup or admission failure does not skip later selectors; the batch
exits with status 1 if any selector failed. `--json` emits one object per success.
`export [-o FILE] CONTAINER` and `container export [-o FILE] CONTAINER` produce a stopped merged-rootfs tar, excluding
attached volume contents. Live/staged exports and unsupported special files fail
explicitly; existing output files are not replaced. Only top-level `export --path/--all --output`
selects the separate native project-results manifest capability.

Compatibility is limited to the options
listed in `pvisor COMMAND --help`; unsupported commands/options fail
rather than being silently ignored. This is not complete Docker CLI or
Docker Engine API compatibility. Compose has the bounded profile below; there is no Docker socket,
Docker credential-helper integration or cross-architecture emulation.

`stop -t/--timeout` (also `--time`) and `restart -t/--timeout` accept nonnegative seconds; omission
uses the container's recorded grace (default 10). `-1` waits
indefinitely after delivering the requested stop signal, without force-stop
escalation. Values below `-1` are rejected before contacting a container.

| Command | Implemented options |
| --- | --- |
| `run` | `--platform`, `--name`, `--rm`, `-d`, `-i`, `-t`, `-e`, `--env-file`, `-w`, `-u`, `--entrypoint`, `-v`, `-p`, `--cpus`, `-m/--memory`, `-M`, `--memory-pool`, `--managed-memory`, `--shared-kernel-base`, `--branchable`, `--network`/`--net bridge/none/NAME`, `--ip`, `-l/--label`, `--restart`, `--stop-signal`, `--stop-timeout`, `--no-healthcheck` |
| `build` | Local context, `--check`, `-f FILE` or `-f -`, `--ignorefile`, `--format oci/docker`, repeated `-t`/`--build-arg`/`--label`, `--target`, `--platform`, `--pull`, `--no-cache`, `-q`, `--iidfile`, `-o type=oci,dest=PATH`, `--network default/none`, `--cpus`, `-m`, `--timeout`, `--progress auto/plain` |
| `pull` | `--platform` and `--username` with `--password-stdin` for OCI, falling back to static Docker config `auths`; `--from` for a fixed file, S3, GCS or HTTP(S) publication, `--refresh` |
| `push`, `image push`, `image publish` | Publish an ordinary image with `--to` and `s3://BUCKET/PREFIX`, `gs://BUCKET/PREFIX` or `file:///ABSOLUTE/PATH`. Ordinary OCI push is unsupported. |
| `images` | Optional repository, `-q`, `--no-trunc`, `-f/--filter`, `--format`, `--sort repository` |
| `tag`, `untag` | `IMAGE NAME...` to add tags, `IMAGE [NAME...]` to drop some or all; also under `image` |
| `container exists`, `image exists` | One local selector; exit 0 if present, 1 if absent, 125 on lookup error |
| `port`, `container port` | `CONTAINER [PRIVATE_PORT]` lists active TCP and UDP mappings. A selector such as `80`, `80/tcp` or `53/udp` shows only matching host addresses. Bare ports select TCP. |
| `rmi` | Multiple references/IDs, `-f` |
| `image prune` | `--all`, `--until DURATION`, `--keep-storage SIZE`, `--dry-run`, `--json`, `-f/--force`; protects catalog/container revisions, staging and projection cleanup |
| `image df` | `--json`; format, revisions, objects, pool/projection bytes and roots |
| `image verify` | `--json`; verifies local OCI configs and every reachable local Image Pack content object |
| `image owners` | List Docker homes or preview a legacy registration or retirement; `--approve TOKEN` applies the reviewed plan |
| `image stats` | `--endpoint ENDPOINT`, `--json`; server counters or local usage |
| `exec` | `-i`, `-t`, `-e`, `--env-file`, `-w`, `-u`, command and arguments |
| `ps` | `-a`, `-q`, `--no-trunc`, `--noheading`, `-f/--filter`, `--format` |
| `start` | Multiple container names/IDs, or `-a/--attach` with exactly one inactive container |
| `stop` | Multiple names/IDs, `-t/--timeout/--time`, `-s/--signal` |
| `rm` | Multiple names/IDs, `-f`, `-v`; `-t/--time/--timeout` with `-f` sets graceful seconds (0–86400, default 0) |
| `logs` | One container, `-f`, `-n/--tail N` or `--tail all`, `-t/--timestamps`, `--since`, `--until`, `--details`, `--latest-run` |
| `network` | `create --driver bridge --subnet --gateway`, `ls -q --no-trunc`, `inspect`, `rm -f` |
| `volume` | `create [-d local] [NAME]`, `ls [-q] [--format]`, `inspect [-f/--format] NAME...`, `rm NAME...` |
| `container inspect`, `image inspect` | Multiple selectors, `-f/--format`; default JSON array |
| `restart`, `wait` | Multiple container selectors; restart has `-t/--timeout` |
| `cp` | `HOST_PATH CONTAINER:PATH` or the reverse; `CONTAINER:PATH -` for tar output; files/directories in live or stopped containers, bounded below |

`images REPOSITORY` lists all tags, including Docker Hub aliases and the local
short-name fallback. A tag or a `RepoDigests` entry from `image inspect` selects
one image. `images -f 'reference=trial:*'` also matches `localhost/trial:TAG`
unless a Docker Hub tag shadows that short name. Dotted names such as `model.v1`
are repositories, not registry hosts without a repository path.
A digest lookup stays within its repository; it does not create a tag.
Use `image exists` to check catalog presence, not integrity. `image verify` checks
the current home and registered peers, including images retained only by stopped
containers. It verifies saved OCI configs but counts only local pool content.
It fails if a recorded image belongs to a different pool: changing
`PVISOR_IMAGE_STORE` does not migrate a catalog. On older pools without a registry
only the current home and pool pins are known. `image df` reports `roots_warning`
when the shared root count is incomplete.
Explicit OCI cache hits, verification and export check the full `index.bin`
and `objects.bin` descriptors and compare the inventory to the reachable blobs.
An explicit OCI pull also hashes each compressed blob before reusing a
matching published image. Missing blobs trigger re-import; a digest mismatch
fails the pull without replacing the catalog entry. Use `image verify` for full
content verification. `image prune --keep-storage SIZE` targets total pool
bytes, not a minimum amount to reclaim. `--dry-run` projects pool changes
including shared objects and HEAD records, not staging or projection cleanup.

Publish a local build or pulled image directly. This example uses `jq` to read the receipt.

```sh
pvisor build -t app:local .
SOURCE=$(pvisor image publish app:local --to s3://bucket/releases | jq -r .source)
pvisor image pull app:lazy --from "$SOURCE"
pvisor image inspect --format '{{.Pvisor.Source}}' app:lazy
```

Push requires an explicit destination; ordinary OCI registry push is not
implemented. It snapshots an existing local revision, retains its platform and
never pulls a missing source. Ambient cache settings cannot select the target.
The JSON receipt contains `source`, `image_handle`, `digest` and `platform`.
The URL scheme selects the backend: push accepts `file:///`, `s3://` and
`gs://`; import also accepts HTTP(S). A `file:///` receipt can be imported
directly, without a server. Import reads the descriptor, original OCI config
and pinned root metadata, leaving file contents at the source. It preserves
labels, health checks and build defaults;
existing names require `--refresh`, and a failed refresh leaves the prior
catalog record intact. Inspect retains its Docker array and adds
`Pvisor.Source/ImageHandle/Digest/Platform` for remote bindings.

Use `--from` for explicit immutable publications; ordinary pulls use OCI.
Queries never resolve missing names. For file-level diagnostics
use the Rust cache client. See the [lazy-image specification](../../tests/spec/lazy-image/spec.md)
and [daemon image repositories](DAEMON.md#s3-and-httphttps-lazy-image-repositories).

The first profile supports Apple Silicon macOS/HVF and Linux x86_64/KVM;
Linux runtime acceptance must be validated separately. macOS binaries require
the existing Hypervisor entitlement and firmware. Each `--cpus` unit is a
whole vCPU, not a fractional Docker CPU quota. `--memory` sizes total guest
RAM. `run --memory=0 IMAGE` selects the default VM size, not unlimited memory.
Public IPv4 TCP/DNS egress uses existing OverlayNet policy; general UDP
and IPv6 egress and host networking are not implemented. Linux firmware
supports guest-local dual-stack listeners. Cross-container networking is
available on the default shared `bridge` and user-defined networks below.
Default bridge has no container-name DNS; user-defined networks do. `-p`
publishes TCP to the VM's network address through OverlayNet. Bind the service
to that address or `0.0.0.0`, not guest `127.0.0.1`. The application sees
the virtual gateway as the source, not the original client. Omitted host
addresses bind `0.0.0.0`; use `-p 127.0.0.1::8000` for a host-local port
allocated afresh at each start, then query `pvisor port NAME 8000`.
An exposed image port does not publish itself.

Directory bind mounts require an existing source. On Unix, `run`, `exec` and
`compose exec` expand an explicit `--user @host` to the CLI's effective numeric
UID:GID, without importing host groups, credentials or environment. `run`
stores the resolved pair for restarts. This replaces the image's default user;
it does not reinterpret image or Compose metadata. On rootless Linux a guest
identity the server cannot assume can modify an existing writable file yet
fail to create its replacement. `PVFS_UNMAPPED_OWNER` reports this once per
share. Match the host IDs if the image permits, or prepare a writable directory
in a managed volume for a fixed guest account.

Named and anonymous volumes
are managed separately from instance uppers; empty managed volumes are
initialized from the image destination. Special-file initialization is
unsupported. An empty managed volume must first be initialized through a
writable mount before it can be mounted read-only. Read-only shares reject
mutation requests in the host adapter as well as in the guest mount. `stop`/`start` retains the instance upper and volumes; `rm` drops
the upper, `rm -v` also drops anonymous volumes, and named volumes survive.
A retry of `rm -v` skips anonymous volumes already removed.
Target-only mounts (`-v /data`) allocate anonymous storage during container
admission, not argument parsing. Invalid ports or a later missing bind source
do not leave anonymous volumes behind.
If container cleanup reports a retry command, use `rm --retired FULL_ID`
to finish deletion. This also resumes pending cleanup of retained image
projections and cold imports. The command addresses retired data by exact
ID and refuses active instance directories. An already-absent full ID succeeds.
`volume rm` refuses references from running **or stopped** containers, validates
Compose-owned directory identity and reconciles its ownership record after deletion.
It never removes host binds; there is no force bypass, volume prune or nonlocal driver.
`volume inspect` reports name/driver, not a host Mountpoint for bypassing guest metadata.

**Sharing databases:** use one VM for a SQLite WAL database and access it over
a service API from other VMs. Linux guests on Linux hosts negotiate host-backed
POSIX record locks and `flock` on ordinary live directory binds and named volumes.
This does not make `MAP_SHARED` coherent between guest kernels. A regular file
whose name ends in `-shm` (SQLite's WAL index) is therefore exclusive to one
attachment while open, including read-only opens; guest `flock` on that file
is unsupported. A second attachment may see
`SQLITE_IOERR_LOCK` or `SQLITE_IOERR_SHMOPEN` (`disk I/O error`). Look for
`PVFS_WAL_CONFLICT` on stderr or in `pvisor logs NAME` (once per mount).
This also applies to non-database files ending in `-shm`; a deferred read-only
open can fail on first read. Close the original connections, even idle ones,
before handing off the database. Do not delete the index to bypass
the lock. For concurrent access use a database service, not shared mappings.
Do not rely on cross-VM locks with a guest that does not negotiate remote locks
(including Rust-native), a macOS host, or independent host access to the WAL.

There is not yet an image-blob garbage collector;
`rmi` removes local references while retaining shared pool objects and legacy OCI data.

### Container lifecycle, metadata and copies

On Unix, a shell can use `alias docker=pvisor` for this supported command subset.
Root metadata/signal/rootfs-export commands and grouped spellings select the same
Session resources. Unsupported commands fail closed. An alias does not redirect
SDK sockets or executable lookup in subprocesses, and no Docker Engine API is supplied.

Persistent container and task records use Session schema 4 `session.json`.
Task storage requires schema 3 `run.json` with completion protocol 2 and
schema 6 `run-bundle.json`. The CLI does not migrate older storage.

```bash
pvisor run -d --name worker --label purpose=test --restart on-failure:3 \
  --stop-signal SIGTERM --stop-timeout 5 alpine:3.20 sleep 600
pvisor container inspect -f '{{.State.Status}}' worker
pvisor ps -a --filter label=purpose=test --format '{{.Names}}\t{{.State}}'
pvisor image inspect alpine:3.20
pvisor restart worker
pvisor cp worker:/etc/os-release ./os-release
pvisor stop worker
pvisor wait worker
pvisor rm worker
pvisor volume create data
pvisor volume inspect data
pvisor volume rm data
```

Restart policies are `no` (default), `always`, `unless-stopped`, and
`on-failure[:MAX_RETRIES]` (zero/omitted limit means unlimited). The existing
detached owner retains its lease through all automatic generations. Backoff starts
at 100 ms and doubles up to 60 s; ten seconds of running resets its consecutive
retry budget/backoff. Manual stop suppresses automatic restart, including during
backoff; explicit start/restart begins a new generation and resets RestartCount.
Health failure alone never triggers restart. Admission/owner/transport failures
are not workload exits to retry. Owner death and host reboot require explicit
start: no system boot service or daemon recovery is installed. Thus `always` and
`unless-stopped` have the same behavior during one owner lifetime, not Docker
daemon-restart recovery semantics. Restart policies conflict with `--rm` and
staged binds. `--stop-timeout` is bounded to one day; explicit stop/restart
timeouts override it.

For image containers, graceful stop signals target the main process, leaving
children available to its signal handler. Forced termination targets the group.
`State.StoppedByUser` records stop intent for this generation only. A manual
TERM, KILL or configured stop signal suppresses automatic restart. During a
pending stop `inspect` reports `State.Status=stopping`, not an exit receipt.

`wait` prints the selected generation's exit code and exits zero when observation
succeeds, even when that workload failed. It does not wait for all automatic retries.
For several selectors, `wait` selects all generations before waiting and
prints their results in argument order. A full container ID takes precedence
over an identical container name.
Foreground `run` returns the initial generation's exit status and output.
`start -a CONTAINER` starts a stopped container, forwards signals and streams
only that generation's stdout and stderr. It returns the workload's exit status,
does not attach stdin, and rejects a running or already-starting container.
`logs` continues to show accumulated output across generations. On Unix,
`logs --tail 100 NAME` limits the initial replay to 100 lines in total;
`logs -n 0 -f NAME` follows only new bytes. The default is `--tail all`;
negative or non-integer counts also select all lines, as in Docker.
Image executions replay stdout and stderr in the order the owner read
them, preserving each channel. This is not a guarantee of guest syscall order.
Use the pVisor extension `logs --latest-run worker` to exclude previous attempts, including
automatic retries. This pins the execution selected at lookup, even with `-f`.

`pvisor logs -t --since 10m --tail 50 worker` takes the last 50 lines, then
shows those from the past ten minutes with UTC capture timestamps. Both
time bounds are inclusive. They accept RFC3339, local dates or date-times,
Unix seconds with optional fractions, and durations such as `1h20m` or
`1.5s`. `--until` also bounds following. `--details` includes the empty
attribute field; no log driver labels or environment values are attached.
Lines captured together may share a timestamp. A line spanning reads keeps
the timestamp of its first byte.

Image logs require the capture index. Unindexed image logs are not migrated
or replayed; a container with such output cannot append another run. Staged
captures already name one execution and have no timestamps or details.

Use `-d` for
services whose owner should continue retries independently of the frontend.
Created/unstarted containers return zero because they are not running; this
does not certify that a command ran. Per-generation private completion
receipts survive fast successors and auto-removal; missing completion after owner
death is an error. These receipts have no automatic garbage collector.

Inspect JSON includes effective labels/environment, argv defaults, state/health,
mount destinations, published TCP/UDP ports and network addresses. It can contain
secrets. It omits host PID/cgroup quota claims and private VM/control/pool backing.
Labels inherit image defaults; explicit repeated keys use their last value.
Compose-generated labels remain metadata, not ownership authority.

`HostConfig.PortBindings` preserves requested host ports (`""` for dynamic
allocation). `NetworkSettings.Ports`, `ps` and `port` report only active
publications. After stop, `NetworkSettings.Ports` is `{}` and the per-network
`IPAddress` and `Gateway` are empty. A static IP request remains under
`IPAMConfig.IPv4Address`.

Container filters: `id` prefix, literal `name` substring, `status`, `label=KEY`
or `label=KEY=VALUE`, `exited=CODE`, `health`, `ancestor` (local aliases resolve
to an immutable image ID; no parent-image graph), `publish` (active host
port or inclusive range, e.g. `8080`, `53/udp` or `8000-8090/tcp`) and `network` (exact
name or ID prefix, including stopped members with `-a`). Image filters: `label`,
glob `reference`, and `dangling=true|false` for ID-only entries. `untag` keeps
the image by ID even when the last tag is dropped. New short tag targets use
`localhost/`; existing catalog names take precedence on lookup.
Different filter keys are ANDed; values of one key are ORed,
except all label predicates must match. Unsupported filters fail before storage.

Formatting supports `json`, `{{.Field}}`/nested paths, `{{json .Field}}`,
`{{index .Config.Labels "key"}}`, `{{len .Args}}`, `{{join .Args " "}}`,
`{{.Label "key"}}` in `ps`, literal text/`\t`/`\n`, and the `table ` prefix.
List JSON is one object per row. Common container row fields are ID, Image, Command,
State, Status, Names, Ports, Labels, Mounts, Networks, Changes and CreatedAt; image rows
provide ID, Repository, Tag, Digest and CreatedAt. `-q` takes precedence over format.
Without `--format`, terminal output is aligned; `ps` also shows creation age and
running time, when known. Redirected default output retains the original TSV
columns, without relative times.
This is not the complete Go-template function language; unsupported expressions
fail, and unknown fields fail when rendered.

`index` accepts quoted map keys and zero-based array positions. Parenthesized
lookups can be followed by more fields. A single-level `range` iterates arrays
or map values in key order. For example:

```bash
pvisor ps -a --filter network=dev --filter publish=8080/tcp
pvisor inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' web
pvisor inspect -f '{{(index .NetworkSettings.Networks "test-dev").IPAddress}}' web
pvisor inspect -f '{{(index (index .NetworkSettings.Ports "8000/tcp") 0).HostPort}}' web
```

`cp` streams through native guest file operations when running and reopens the
merged OverlayCore under a lifecycle fence when stopped; it never starts a workload
or requires guest `tar`. Paths without a leading guest slash are root-relative.
Explicit host parents may include `../`; recursively received names still use
pinned descriptors and no-follow traversal. A file destination ending in `/`
must already be a directory; normalization cannot turn it into a new file.
Destination parents must exist. A directory copied into an existing directory
keeps its basename; source `/.` copies contents. Basic modes are retained, new
guest files are root-owned and host files use the invoking UID. Copies are neither
snapshots nor transactions; errors may follow partial output. Each file is spooled
privately on disk before destination writes. Trees are bounded to 100000 entries,
depth 128, and 1024 entries per live guest directory. Symlink/special-file endpoints,
host hard-linked destinations, archive stdin, `-a`/`-L`, ownership/xattr/time
preservation and staged containers are unsupported. Stopped copies cannot cross
mount targets or guest symlink ancestors; use live file operations for supported
mounts. Read-only live shares still enforce write rejection.

For batch jobs, omit `--rm` until you have collected the report. On Unix,
`pvisor cp job:/reports/result.json - | tar -xO` reads a single file.
`pvisor container cp job:/reports - > reports.tar` includes the directory;
`job:/reports/.` selects only its contents. Stdout contains uncompressed tar,
not the raw file. The store needs temporary disk space for the archive plus
the largest file. Source errors produce no archive bytes; check the pipeline
status before removing the container.

`run --memory`, `build --memory` and Compose `mem_limit` accept integer bytes
or binary units such as `512m`, `512MB` and `512MiB` (case-insensitive).
Sizes round up to whole MiB. The minimum is 16 MiB before backend-specific
limits. Prefer `MiB` or `GiB`: native tasks (`spawn` and `run --config`)
interpret MB and GB as decimal units, unlike Docker-style memory options.

### Compose command profile (experimental)

`pvisor compose` reads an image-based Compose file and creates one container-profile
Session per service, with one VM per execution.
It is a native frontend, not a wrapper around Docker Compose, and requires no
Docker binary, socket or daemon. Use `pvisor compose`, not `docker compose`.
The opt-in [Compose chaos checks](../../tests/COMPOSE_CHAOS.md) exercise seeded
restart/recreate/failure sequences, frontend SIGKILL recovery, project isolation
and cleanup against real VMs; they are not a full Compose-spec conformance suite.

#### Development watch

For a project with a Dockerfile and a `src/` directory, use `develop.watch`
to refresh files in the guest without granting it write access to your source:

```yaml
services:
  app:
    build: .
    develop:
      watch:
        - action: sync
          path: ./src
          target: /app/src
          initial_sync: true
          ignore: ["*.tmp", "node_modules/"]
        - action: rebuild
          path: ./Dockerfile
```

`pvisor compose watch app` builds and starts the selection, then watches it.
Use `watch --no-up app` to attach to a matching running container, or
`up --build --watch app` instead of following logs. Ctrl+C stops watching,
not the services. Run `pvisor compose down` separately.

`sync` copies changed regular files; the app must reload its own code.
`sync+restart` also restarts that service, `restart` only restarts, and
`rebuild` builds and reconciles just that service. Rebuild requires `build`.
Changes are grouped by service every 350 ms. A rebuild reapplies sync inputs.
Only previously synced files are removed when their source disappears.
No empty-directory replication, symlinks, hard-linked sync inputs, custom
exec actions, or host commands. Use existing paths under the project directory.
Watch excludes `.git`, `.env`, `.env.*`, declared secret paths, rule `ignore`
patterns and the build context's `.dockerignore` inside the project.
Select narrow source paths; do not keep credentials in watched trees.
Sync targets must be absolute private guest paths, disjoint from mounts.
Writable host binds are incompatible with sync. Restart the watcher after
changing the Compose file, ignore rules, or manually replacing a container.
Failures stop the watcher and do not undo previous successful actions.

#### Basic service lifecycle

Save this as `compose.yaml`:

```yaml
name: demo
services:
  web:
    image: python:3.12-alpine
    command: ["python", "-m", "http.server", "8000"]
    ports: ["127.0.0.1:8000:8000"]
    depends_on: [cache]
  cache:
    image: redis:7
```

```bash
pvisor compose config -q
pvisor compose pull
pvisor compose up -d
pvisor compose ps
pvisor compose logs --tail 20 --timestamps web
pvisor compose run --rm web python --version
pvisor compose exec -T web python -c 'print("hello")'
pvisor compose stop
pvisor compose start
pvisor compose restart web
pvisor compose down
```

The service name (`cache` above) and container name are DNS aliases on the
project's private `<project>_default` network. Services must listen on their
guest network interface rather than only loopback to accept peer traffic.
`depends_on` short lists select dependencies for `up` and order process startup.
Like `service_started`, they do not require the dependency to remain running
after it starts; a fast-exiting task does not block downstream startup.
Long mappings additionally support `condition: service_started`,
`service_healthy`, and `service_completed_successfully`. Health dependencies
require an effective check; successful completion jobs are not rerun by unchanged
`up` (explicit `start` can rerun them). Failed health/completion conditions and
startup errors block downstream startup; already-started services are not rolled back.
Without a health check, `up --wait` reports `running (no healthcheck)`.
This confirms process startup; the HTTP listener may not be ready yet.
For `running (healthy)`, probe the endpoint in `healthcheck.test` and
use `condition: service_healthy` for clients that need it during startup.

Place `-f FILE`, `--profile NAME`, `--env-file PATH` and `-p/--project-name NAME`
**before the subcommand**. Explicit files merge in command-line order:

```bash
pvisor compose -f compose.yaml -f compose.dev.yaml config --profiles
pvisor compose -f compose.yaml -f compose.dev.yaml --profile dev config --check-local -q
pvisor compose -f compose.yaml -f compose.dev.yaml --profile dev up --build --wait
pvisor compose -f compose.yaml -f compose.dev.yaml --profile '*' down
```

Paths in all files are relative to the **first** file, except `build.dockerfile`
which is relative to the build context. YAML anchors and interpolation apply
within each file before merging. Later scalars replace earlier ones. Mappings
merge by key, including environment, labels and build arguments written as
lists. Command, entrypoint and health check test arrays replace rather than
append. Volume and secret grants use the guest target; port identity includes
host IP, published port, target and protocol. Different port bindings accumulate.
Review `config` before publishing ports. `!reset` and `!override` are unsupported.

`-f` overrides `COMPOSE_FILE`. A missing or empty
selection, a list of files (`:` or `COMPOSE_PATH_SEPARATOR`), or an automatically
discovered override file fails rather than silently operating on a different project.
Use `-f FILE` to choose just one file. Without a selection, search the current directory and parents, preferring
`compose.yaml`, `compose.yml`, `docker-compose.yaml`, then `docker-compose.yml`
in each directory. Project naming uses `-p`, `COMPOSE_PROJECT_NAME`, top-level
`name`, then the normalized file-directory basename. Names in the same Docker
store identify the same project, even from different directories. Project names
are at most 48 lowercase ASCII letters/digits/`-_`, starting with a letter/digit.
Use distinct `-p NAME` values for separate checkouts and CI jobs, including
cleanup. The CLI warns on stderr when existing members record a different
working directory. This does not block the command or isolate checkouts.
Older containers may lack this label. Without `-p`, `down -v` prints the resolved project name before
proceeding. This is a warning, not a confirmation prompt.
Service and container names must be single DNS-style labels of at most 63 bytes
(underscores accepted); service names must be lowercase.

Services without `profiles` are always active. Repeat `--profile NAME`, set
`COMPOSE_PROFILES=dev,test`, or use `--profile '*'` to enable every profile.
CLI profiles replace the environment selection. Naming a service activates
its profiles; `up SERVICE` still starts only that service and its dependencies.
Dependencies disabled by profiles must be enabled explicitly. `config --profiles`
lists declared profiles. `down` leaves disabled services alone (also with
`--remove-orphans`); when such containers remain, shared networks and named
volumes are retained. Use `--profile '*' down -v` to include all profiles.

For memory-intensive development servers, use `pvisor compose --default-memory
1536MiB up --wait` to set guest RAM without editing the Compose file. Only
services with neither `mem_limit` nor `deploy.resources.limits.memory` inherit
this budget. The option also works with `run` and `config`; use the latter to
review the effective limits. Pass it again on subsequent `up` commands: a
changed limit can recreate a service. Omitting it keeps the usual 512 MiB
default. This does not change build VM sizes or grant additional host memory.

Supported service fields:

- Declare bridge networks at the top level. Each service joins its list or
  mapping of networks, or `default` when omitted. One bridge supports a
  private `/24` IPAM subnet, optional gateway and `ipv4_address`. Multiple
  networks use logical segments on one project-owned `<project>_segments`
  bridge with one IP per VM. Peer DNS, ARP and direct IP delivery require a
  shared segment; per-segment IPAM and network aliases are unsupported.
  `expose` declares internal TCP ports; use `ports` to publish to the host.
  On Linux firmware and RNGK a non-root user can listen on low ports inside a
  networked Compose VM. Publishing host ports still requires host permission.
- `hostname` selects a single guest DNS label. `deploy.resources.limits.memory`
  sets guest RAM like `mem_limit`, including fractional sizes such as `1.5G`.
  The two fields must agree when both are present. Dotted service environment
  names such as `discovery.type` are data, not interpolation identifiers.
- `secrets: [key]` grants only this service a read-only file at
  `/run/secrets/key` from a top-level `secrets: {key: {file: ./input}}`.
  Only ordinary nonsymlink files with hard-link permission on the container
  store's filesystem are supported. No UID, GID, mode or target overrides.
  Config output contains paths, not file contents. A new launch picks up
  a replaced file; `up` does not watch or hash its contents. Keep the file
  outside build contexts and unrelated host binds.
- At least one of `image` or local `build`; optional native `platform`, `container_name`, `working_dir`,
  `user`, whole-number `cpus` and `mem_limit` (same VM budgets as `run`).
- `stop_signal` selects the Linux guest signal used by `stop`, `down` and
  replacement, overriding the image default. Names such as `SIGINT`/`INT` and
  quoted numbers are validated before storage. Empty/null values inherit the
  image default, as when omitted. The admitted override survives
  restart and `--no-recreate`; an explicit `pvisor stop --signal` wins.
- `command` as an argument list or shell-word string. Strings are split but not
  executed by a shell; request `["sh", "-c", "..."]` explicitly for shell syntax.
  Omitted/null commands inherit image CMD unless a non-null entrypoint is set.
  Empty strings/lists explicitly clear CMD. `entrypoint` accepts an argument list
  or shell-word string, including executable flags; omitted/null inherits image
  ENTRYPOINT, while an empty string/list clears it. Any non-null entrypoint also
  discards image CMD. Explicit command arguments are appended to the selected
  entrypoint, preserving empty arguments. An empty effective executable fails
  admission before project network/volume creation; `config` cannot validate
  image-dependent executables without preparing the image.
- `environment` as a map or `NAME=VALUE` list; bare names/null forward project
  environment values or explicitly unset the image variable when absent.
  Empty strings remain empty. `environment` overrides service `env_file`
  entries; `env_file` accepts one path or a list of paths or mappings with
  `path`, `required` (default true) and optional `format: raw`. A missing
  optional file is skipped; read and syntax errors still fail. Raw values
  retain quotes, dollar signs and inline comments. Each service reads files
  in order. Later entries can interpolate previous files' values, with shell
  and project variables taking precedence during interpolation.
  Operations on existing containers use their saved environment and can
  run after a service `env_file` is removed. `up` resolves the service
  environment from the deployment definition.

- Use `pvisor compose -p PROJECT down --project-only` to remove a recorded
  project after its deployment file is gone. This mode uses the explicit
  project name and preserves volumes. It removes only the project's owned
  networks subject to the normal attachment check.
- TCP `ports` as integers, short mappings or long mappings with `target`,
  `published`, `host_ip`, `protocol: tcp` and `mode: ingress`. Host IPs must
  be IPv4. `pvisor compose --publish-udp up -d` also accepts explicit
  `/udp` and `protocol: udp` declarations. Pass the option before `config
  --check-runtime`, `pull` and `build` for these projects too. Mappings are
  saved with the container and re-bound on restart. Use `127.0.0.1` for
  host-local exposure; omission binds all IPv4 interfaces. Only replies to
  the original client are forwarded for 30 seconds after its last datagram.
  The maximum UDP payload is 1472 bytes. This does not enable UDP egress.
- Linux Guest `cap_add` requires two explicit choices: the service requests
  the capability, and the caller passes `--allow-guest-cap NAME` before the
  Compose subcommand. Repeat for each allowed name: `NET_ADMIN`, `SYS_NICE`,
  `SYS_TIME`. For example `pvisor compose --allow-guest-cap NET_ADMIN
  --publish-udp config --check-runtime -q`. Use the same flags for `up`,
  `run`, `pull` and `build`. No other services inherit the grant. The
  saved container keeps its bounds on `exec`, `start` and `restart`.
  `NET_ADMIN` allows changing guest interfaces and routes; it does not
  change host privileges, OverlayNet policy or access to host directories.
  It also permits the sole supported `sysctls` declaration,
  `net.ipv4.conf.all.src_valid_mark=0` or `=1`, within the guest.
- `pid: private` runs the service as PID 1 of a nested Linux namespace,
  for init systems such as s6. Execs join the same PID namespace. The
  application must reap its children and handle stop signals as PID 1.
  Omission keeps the normal supervisor as guest PID 1. Both `pid: private`
  and the extra capabilities select Linux firmware and reject an explicit
  `PVISOR_GUEST_KERNEL=rust-native`. They do not enable `SYS_MODULE`, sharing
  host namespaces or loading host modules. The generic Linux x86-64 firmware
  includes WireGuard; do not mount host kernel headers or `/lib/modules`.
- Long `volumes` support `type: bind` or `type: volume`, explicit
  `source` and `target`, and `read_only`. A target-only `/data` or a writable
  `type: volume` without `source` requests an anonymous volume. Recreation
  reuses it by target. `~/` bind sources use the invoking user's home.
  Binds require existing sources;
  `bind.create_host_path: true` is rejected.
- Existing directory/ordinary-file binds
  `./source:/guest/path[:ro|rw]` or `/absolute/source:/guest/path[:ro|rw]`.
  Bind paths and service env files are relative to the Compose file directory.
  A bind source can contain colons. The final field after stripping an
  optional mode is the guest target, which cannot contain colons.
  Writable binds change host files directly, not through stage/review/apply.
  File binds pin only the selected inode in a private single-entry share and
  mount that file at the guest target, never its host parent/siblings. They need
  hard-link permission and the same filesystem as the private container store;
  cross-filesystem sources and special files fail explicitly, without copying
  data as a fallback. In-place host writes remain visible on reopen; replacing
  the host pathname retains the old inode until a new launch. Read-only file
  shares enforce write denial in the host adapter as well as the guest mount.
  `stop`/`start` retains the container's writable upper and remounts its file
  shares; empty internal mountpoint directories are reused, but symlinks,
  ordinary files and nonempty directories at those mountpoints abort startup.
- Named mounts such as `data:/var/lib/app[:ro|rw]`, declared in top-level
  `volumes`. A definition may be empty/null, set `name`, declare `external: true`,
  or explicitly select `driver: local`. Other drivers/options are rejected.
  Default owned names are `<project>_<key>`; external names default to the key
  and must already exist in the pVisor store. Ordinary same-named directories
  are not adopted: explicitly mark an existing volume external to use it.
- Short/conditional `depends_on`, `stdin_open`, `tty`, and `healthcheck`.
- `restart`, `stop_signal`, `stop_grace_period`, and `labels` (map or KEY=VALUE
  list). Restart/stop semantics match the container profile above.
  `stop_grace_period` uses the existing bounded compound duration parser, rounds
  up to milliseconds and defaults to 10 s. Stop, down and replacement use the
  **recorded** old container's grace/signal unless `-t` explicitly overrides grace.
  `com.docker.compose.*` labels are reserved; project/service/container-number
  labels are generated without granting ownership by label.

Health checks support `test` as `["CMD", ...]`, `["CMD-SHELL", "..."]`, a shell
string, or `["NONE"]`; `disable: true` disables an image default. Omitted fields
inherit the image's OCI Healthcheck, including its CMD-SHELL shell selection.
Timing fields are `interval`, `timeout`, `start_period`, `start_interval` and
`retries`. Durations accept compound/fractional ns/us/ms/s/m/h values, round up
to milliseconds and are bounded to one day; intervals/timeouts/retries must be
positive. Defaults are 30 s interval/timeout, three retries, no grace and 5 s
start interval. Checks started during grace do not count as failures, even if
they complete later; a success ends grace.
Effective checks belong to the Session configuration, not Compose membership.
Ordinary `run` also inherits image Healthcheck; `--no-healthcheck` explicitly
disables it. Dockerfile `HEALTHCHECK CMD` (shell/JSON) and `NONE`, with
interval/timeout/start-period/start-interval/retries options, publish these defaults.
The Session owner keeps checking after the frontend exits. Health never
restarts/stops a workload by itself. Timed-out tracked guest process groups are
killed; transport cleanup can add a bounded wait.
If cancellation cannot be acknowledged, the owner terminates the VM rather than
leaving an unowned probe; ordinary unsuccessful checks do not stop the service.
Private, generation-bound health records retain at most 4096 bytes of check
output and can contain secrets.
`compose ps` shows current health; stopped/no-check services are not healthy.
Readiness can follow automatic retries while the same Session owner epoch and
configuration remain selected. A manually replaced owner/configuration still
fails the wait; old execution health cannot satisfy a successor's readiness.

Local builds accept `build: ./context` or a mapping with `context` (default `.`),
`dockerfile` (relative to the context) or `dockerfile_inline`, `args` (map/list),
`target`, `network: default|none`, `tags`, `labels`, `pull` and `no_cache`.
Contexts resolve relative to the Compose file. The two Dockerfile sources are
mutually exclusive. Compose interpolates inline text: write `$$` for a dollar
that the Dockerfile or guest shell should receive. For example:

```yaml
services:
  app:
    image: demo:local
    build:
      context: .
      dockerfile_inline: |
        FROM alpine:3.20
        ARG MSG
        RUN echo "$$MSG" > /message
        CMD ["cat", "/message"]
      args: {MSG: hello}
      tags: [demo:extra]
      labels: {org.example.source: local}
      network: none
```

`pvisor compose build app` publishes both tags; `pvisor compose run --rm app`
prints `hello`. `build.labels` sets image metadata, not container overrides.
`build.pull: true` refreshes base images and `build.no_cache: true` skips
RUN cache reads whenever a build occurs. CLI `--pull` and `--no-cache`
can enable these options for all selected builds. Neither setting alone
forces `up` to rebuild an existing service image; use `up --build`.
When neither Dockerfile source is specified, `build` and `up` use the same `Dockerfile` then
`Containerfile` lookup and ignore rules as [standalone builds](#vm-isolated-image-builds-experimental).
`config --images` lists one effective image reference per service in the same
order as `config --services`, without opening the store or reading Dockerfiles.
Image-only services are skipped by `compose build`. Build-only services receive
the tag `<project>-<service>:latest`; `image` overrides that tag when provided.

```bash
pvisor compose config --images
pvisor compose build --check --with-dependencies app
pvisor compose build -q app
pvisor compose --progress plain build app
pvisor compose build --build-arg VERSION=1 app
pvisor compose build
pvisor compose build --no-cache --pull app
pvisor compose up -d --build app
pvisor compose up -d --no-build
```

Naming services builds only those services by default. `--with-dependencies`
also selects transitive `depends_on` dependencies, once each, in dependency
order. `--check` checks the same selection without building or publishing.
Repeatable `--build-arg NAME[=VALUE]` overrides `build.args` for each selected
build. The last value wins, `NAME=` is empty, and bare `NAME` forwards that
host variable if set. Overrides do not change interpolation or later builds.

`compose build -q` suppresses successful output, including RUN logs. Use
`compose --progress auto|plain|quiet` for build progress or `up --quiet-build`
to keep lifecycle output. Auto uses the plain renderer. Errors still return
nonzero. `--check -q` is silent on success for supported runtime settings.

Without `pull_policy`, `up` prefers a local image, builds a missing image
when a build is declared, and otherwise pulls. `--build` forces declared
builds; `--no-build` forbids building. For explicit `image` references:

| `pull_policy` | Image selection |
| --- | --- |
| `always` | Resolve the remote image, even with a local tag. |
| `missing` or `if_not_present` | Pull absent images and refresh `latest`, including an omitted tag. |
| `never` | Do not pull the service image. A missing image needs an allowed local build. |
| `build` | Rebuild from the required `build` section. With `--no-build`, require a local image. |

`up --pull always|missing|never` overrides the service policy for that invocation.
An explicit pull failure is reported rather than silently switching to a build.
`compose pull` skips generated tags and `never`/`build` services. The service
policy does not restrict base image downloads or RUN networking.
Changing source files alone does not refresh a cached service image: use
`compose build` or `up --build`. RUNs retain the existing VM-isolated builder,
cache, context admission and Dockerfile limits. Each build RUN uses 2 vCPUs,
512 MiB and a 300-second timeout, independently of service VM budgets.
`compose build --timeout SECONDS` sets a positive per-RUN budget for that
invocation only. It conflicts with `--check` and does not change `up --build`.
Build arguments are persisted in local cache records and must not contain secrets.
If a RUN leaves a Unix socket or FIFO, the remaining steps in that stage
run without checkpoint caching. `COPY --from` may select unrelated artifacts,
but a copy containing those nodes, a `FROM` based on that tree, or publication
of the tree fails until the build removes the special files.

Without `-f`, the invoking directory's `.env` can select `COMPOSE_FILE` and
overrides the selected directory's `.env`. With `-f`, only the latter loads.
Set `COMPOSE_DISABLE_ENV_FILE=1` to skip automatic `.env` loading, or use
`COMPOSE_ENV_FILES=base.env,dev.env` instead. Explicit `--env-file` takes
priority over both. Shell variable values win over files.
`${COMPOSE_PROJECT_NAME}` exposes the effective project name, including
an explicit `-p` override, in service values.
`compose --env-file base.env --env-file dev.env config` replaces that optional
file with required files relative to the invoking directory. Later files win;
shell variables still take precedence. Service `env_file` remains relative to
the Compose file and does not set project-level interpolation variables.
In `build.args`, `environment` and `labels` mappings, finite numbers and
booleans become strings. Quote values such as `"2.00"` to preserve spelling.
List entries must be strings. Null and empty strings remain distinct.
`cpus` and `healthcheck.retries` accept decimal integer strings after expansion,
such as `cpus: ${CORES:-2}`. `tty`, `stdin_open`, `healthcheck.disable` and volume
`external` accept `true` or `false` strings. `config` emits native numbers and
booleans for these fields. Environment and command strings keep their spelling.
Supported expressions are `$NAME`, `${NAME}`, `${NAME:-default}`,
`${NAME-default}`, `${NAME:?required}`, `${NAME?required}`, and `$$` for a
literal dollar sign. Missing plain variables become empty. Nested/alternative
expressions are rejected. Env files use one `NAME=VALUE` per line, optional
`export`, single-quoted literals, JSON-style double-quoted escapes, or unquoted
values. Quoted and unquoted values accept trailing ` # comment`; multiline
values are unsupported. Bare names use an available value if present.
Dollars not beginning a variable, such as `$5`, `$!` or a
trailing `$`, remain literal. Resolved `config` output escapes literal dollars
as `$$` in all string values, including commands, environment, build arguments
and paths, so exporting and reloading does not expand them again. Generated
container and volume names are omitted so `-p` can rebind them. Explicit names
stay fixed. `x-pvisor-unset-environment: [OLD]` keeps the exported null entry
`OLD` unset. New null entries still inherit host values; explicit values win.
Old `x-pvisor-resolved-environment: true` exports retain their service-wide
behavior until re-exported. Other Compose implementations may ignore these
extensions. Output can
contain secrets; `config -q`
validates without printing values, and `config --services` lists service keys.
`config --format json api` exports `api`, its dependencies and their used
volumes. YAML is the default. `config --volumes` lists declared keys and
`config --networks` lists logical networks. Output uses the reloadable pVisor model,
including short-form ports and mounts, rather than the Docker Engine schema.
Configuration validation never opens the Docker store or launches a Session.
`config` and `build --check` are planning commands. `config` retains known
runtime declarations and warns on stderr unless quiet. `config --check-runtime -q`
also rejects unavailable VM capabilities before automation calls `up`. It
does not check image availability or guest readiness. Add `--check-local`
to check bind sources, file secret metadata and local build inputs for the
selected services and their dependencies. For example:

```bash
pvisor compose config --check-runtime --check-local -q app
```

This checks build inputs even when a local tag could be reused. It does not
read secret contents or run any Dockerfile commands. Use strings in command,
entrypoint and health check arrays: `[sleep, "60"]`, not `[sleep, 60]`.
Host networking,
UDP publication or extra capabilities without opt-in, unsupported sysctls
and alternate runtimes are not executed or silently discarded.

`up` follows service output in a terminal. Use `--foreground` to attach when
redirecting output, or `-d` to detach. Ctrl+C stops the attached service
owners in reverse dependency order, retaining containers and volumes. A
replacement or manual restart is not stopped by an older frontend.
`--wait` implies detached mode and waits for
selected services to be running/healthy, or required completion jobs to exit 0.
`--wait-timeout SECONDS` bounds readiness/dependency waits after preparation
(default 60 s); VM startup and transport operations retain their own bounds.
`--no-deps` skips dependency selection and conditions. It reuses unchanged containers and replaces only
selected services whose resolved runtime configuration or local image ID changed.
`--force-recreate` replaces every selected member; `--no-recreate` keeps existing
members even after changes. These flags conflict. `up -t/--timeout` controls
replacement stop grace (default 10 seconds). `--no-deps` omits dependencies.
`up SERVICE...` otherwise includes dependencies; `pull`, `start`, `stop`, `restart`,
`logs`, and `ps` select only the named services, or all services when omitted.
`start` reports an already-observed nonzero exit as failure, including failed
guest initialization. A successfully completed task may return `exited` with
code 0. It does not wait for subsequent workload exits; use `up --wait` for
readiness rather than treating `start` as a liveness monitor.
`restart` stops existing containers in reverse dependency order and starts
them in dependency order. It keeps the admitted image, configuration, ID and
writable files. Use `up` to apply changes.
`run --rm [--no-deps] SERVICE [COMMAND...]` runs a noninteractive one-off
command, preserving the entrypoint, service environment, mounts and network.
It starts dependencies unless disabled. It does not publish service ports,
claim the service's DNS name, or apply its restart policy. Exit removes the
job and returns its exit code, leaving dependencies and named volumes intact.
`ps -a` includes stopped containers and `-q` prints full IDs. `ps` and
`port SERVICE PRIVATE_PORT` report active publications (default TCP,
use `port SERVICE 5000/udp` for UDP), including
assigned ephemeral ports. Stopped services have no endpoint. `logs -f` follows
selected services concurrently, prefixing output by service; streams are not
timestamp-merged. `--tail N` selects the last N lines per container across both streams;
`--tail 0 -f` follows new bytes and `--tail all` selects the full history.
`logs` and foreground `up` accept `--no-log-prefix` and `--timestamps`.
`--timestamps` shows the UTC host observation
time for each line's first bytes, shared within an observed batch, or
`[unknown]` for unindexed history. `exec` defaults to interactive TTY; use `-T` for scripts and
`--interactive=false` to close stdin. Guest exec exit status is preserved.
`stop` and `down` accept `-t/--timeout SECONDS`; omission uses recorded service grace.

Project mutations use a private per-project lock and persisted ownership, not
container-name prefixes. `down` removes only project members and the owned
default network, never same-named ordinary resources or host bind sources.
Removed service definitions remain orphans until `down --remove-orphans`.
Images and managed volumes are retained by ordinary `down`. Explicit `down -v`
also deletes owned named volumes declared in the current file and container
anonymous volumes. Undeclared historical volumes, external volumes and host bind
sources are never deleted; `--remove-orphans` does not expand named-volume scope.
Current declarations must match recorded project/key ownership; existing
unowned or foreign-owned directories are refused rather than deleted. Any
remaining container reference, including a stopped
ordinary container, blocks named-volume deletion. Ownership publication failure
can leave an unowned directory; retry never automatically adopts or deletes it.
Owned-volume records bind the source device/inode; replacing a volume directory
or substituting a symlink refuses reuse/deletion instead of trusting its name.

Replacement builds/pulls and candidate admission finish before old services are
stopped. Replacements retain named volumes and inherited image anonymous mounts,
but discard old container writable uppers. Candidates persist as unstarted
pending records; direct `start` refuses them. Retry discards pending candidates
while the old record exists, or completes promotion if old removal already
committed. Failed multi-service operations are not rolled back: inspect
`ps -a`/`logs` (ordinary `pvisor ps -a` also shows pending records), retry
`up -d`, or clean up with `down`. Startup failure after replacement does not
restore the old writable upper. An attached foreign/orphan container blocks
network deletion.

Unknown fields/options fail instead of being ignored, except `x-*` extension
fields and obsolete top-level `version`. YAML anchors, aliases and `<<` mapping
merges are resolved before interpolation and field validation. Explicit keys win;
in merge sequences earlier mappings win over later ones. Merges are shallow
(use a separate anchor for a nested mapping such as `environment`). This is not
the same operation as explicit `-f` merging. `extends`, custom YAML tags,
remote/inline build contexts, SSH mounts, nonlocal volume
drivers/options, external networks, port ranges,
dependency `restart`/`required: false` options, scaling,
external or environment secrets, config objects and staged binds are not implemented.
VM/platform and networking limits are the same as `run`.

Validation: `mise run test -- pvisor-cli -- -E 'binary(compose_cli)'`
checks frontend contracts without a VM. Runtime project ownership/configuration
tests run with `mise run test -- pvisor -- -E 'test(docker::compose)'`.

The real Redis + migration + Python HTTP acceptance boots independent VMs and
checks conditional startup, service DNS, published HTTP, read-only/rw file binds,
live host-file updates, persistent health failure/recovery, timed-out probe
cleanup, generation fencing, data retention and failed-migration admission:

```bash
PVISOR_DOCKER_TEST_IMAGE=alpine:3.20 \
PVISOR_TEST_LIBRARY_DIR=/absolute/firmware/directory \
mise run test -- pvisor-cli -- \
  -E 'binary(docker_cli) & test(compose_native_health_dependencies_and_file_binds)' \
  --run-ignored only --success-output final
```

It pulls `python:3.12-alpine` and `redis:7-alpine` by default; use
`PVISOR_COMPOSE_TEST_PYTHON` / `PVISOR_COMPOSE_TEST_REDIS` to select pinned native
references. The success report includes actual manifest digests.
`PVISOR_COMPOSE_ACCEPTANCE_REPORT` optionally writes that JSON to an existing
parent directory. Platform/firmware failures fail this gate, never silently skip.

The additional `compose_native_command_overrides_and_yaml_fragments` test builds
an image with multi-argument ENTRYPOINT and CMD, boots seven services from YAML
fragments, and checks actual guest argv output for inheritance, empty overrides,
replacement, literal dollars and empty arguments. Run all native Compose gates
with the same environment and `-E 'binary(docker_cli) & test(compose_native_)'`.
`compose_native_file_bind_restart_and_started_dependencies` also checks short
and long `service_started` dependencies with fast-completing jobs, repeated
same-container file-bind restarts, retained writable uppers, read-only/rw
enforcement after restart, and nonzero `start` status for a conflicting internal
mountpoint.

Additional native edge cases live in
`../../tests/spec/docker-compose/regression/compose_edge_cases.rs`:

| Case | Assertions |
| --- | --- |
| [`compose_native_foreground_restart_and_disposable_jobs`](../../tests/spec/docker-compose/regression/compose_edge_cases.rs#L105) | Job exit and removal, restart identity, current foreground output and timestamped log history |
| [`compose_native_gnu_atomic_replacement_preserves_virtual_permissions`](../../tests/spec/docker-compose/regression/compose_edge_cases.rs#L164) | Linux real GNU sed/cp preserve guest UID/GID/mode across atomic replacement on rootfs and managed volume; `PVISOR_COMPOSE_TEST_GNU` selects a GNU-tool image (default Debian bookworm-slim) |
| [`compose_native_rootfs_symlink_ownership_survives_restart_without_changing_target`](../../tests/spec/docker-compose/regression/compose_edge_cases.rs#L196) | Linux rootfs lower/upper symlink `lchown`, unchanged managed-volume target ownership, and retained link identity/data across same-container restart |
| `compose_native_nonroot_unix_socket_and_boot_hostname_survive_restart` | Rootfs AF_UNIX bind/health as UID 65534, socket identity/umask and cross-user denial, unique non-loopback boot hostname, generated-hosts refresh across restart |
| `compose_native_nonroot_atomic_file_replacement_and_missing_source_recovery` | UID 65534 health/exec identity, cwd/env, ro/rw authority, old inode after atomic host replacement, new inode on restart, deleted-source failure and retry without replacing the container |
| `compose_native_failed_completion_job_recovers_without_rerunning_success` | Exit 17 blocks the dependent, fixing input retries the same job container, successful jobs are reused across repeated up and dependent restart |
| `compose_native_unhealthy_dependency_recovers_and_no_recreate_keeps_effective_health` | Health failure blocks startup without killing the dependency, owner observes recovery, no-recreate keeps actual health/env rather than applying desired-only changes |
| `compose_native_concurrent_up_and_failed_replacement_preserve_old_members` | Concurrent frontend convergence, candidate admission before old-member teardown, failed admission retains old generations/uppers, retry cleans pending candidates and selectively replaces members |

They use isolated temporary container stores and the same native fixture/firmware
environment as the gates above. Run just these cases with
`mise run test -- pvisor-cli -- -E 'binary(docker_cli) & test(compose_edge_cases::)' --run-ignored only --success-output final --no-fail-fast`.
They are assertions of the intended contracts, not expected-failure exceptions;
a failure should retain its diagnostic and be investigated rather than skipped.

Real WordPress/MariaDB, Gitea/PostgreSQL and Nginx/Grafana HTTP/API and
down/up persistence checks are available separately in
[`examples/pvisor/08-compose-apps`](../../examples/pvisor/08-compose-apps/README.md).
These checks use default database socket paths. Upstream Compose configuration
validation and adapted deployment tests report separate results.

### Staged container binds (Linux only)

`run -v HOST:GUEST:stage` is a pVisor extension to the limited Docker-style
profile. It requires an existing explicit host directory (`./project` or an
absolute path), with a copy-on-write view mounted at the absolute guest target.
It does not stage the image rootfs. Existing `:ro`, `:rw`, named-volume and
anonymous-volume behavior remains unchanged; `stage` cannot be used on managed
volumes or combined with `ro`/`rw`. `spawn` is unchanged.

On Linux x86-64 with a compatible embedded RNGK, ordinary image runs
default to the Rust guest. A single staged directory at an empty top-level
guest path such as `/work` uses a pinned LSM view and a private guest WAL
when eligible. Keep the source quiescent during import. Unlike a live bind,
the pinned view does not follow later host edits. Apply still checks the
original project for conflicts. The private version data lives in this
generation's stage, not in a permanent history archive.

For a stopped, confirmed execution, `pvisor history NAME` lists the pinned
initial view (`v1`) and subsequent distinct publications, or reports why the
workspace used native staging. Use the same commands with a VM stage path.
Use `pvisor history NAME --applied` for writeback batches (`review --history`
remains compatible). Check the source tree and largest top-level paths with `pvisor doctor --workspace .`;
exit 1 means it failed. Use `pvisor run --versioned --name edit -v "$PWD:/work:stage"
-w /work IMAGE COMMAND` to require versioning. This flag applies to a single
OCI staged bind. Final admission also checks the image and VM before guest execution.

Each guest exec on a versioned mount synchronizes before returning its exit
code. Wait for the tool to finish writing (`run -d` does not wait for readiness).
For an agent operating inside a single process, pause writers at each
tool boundary and call `pvisor history pin edit tested` from the host, or
run `/dev/pvisor-save tested` in the guest to request `edit@guest-tested`.
Guest labels are untrusted; the `guest-` prefix is reserved. A save does not stop
writers or prove tests passed. Identical consecutive views share one version.
Names start with an ASCII letter, allow letters, digits, `-` and `_` up to
64 bytes and cannot shadow `vN`, `initial` or `latest`. Names cannot move.
While a versioned OCI container is running, `status edit`, `history edit` and
`review edit@tested --diff` see acknowledged publications, not pending writes.
`pvisor exec edit@tested COMMAND` starts a fresh offline VM from an unapplied
standalone OCI workspace. It does not restore processes or rootfs edits.
`pvisor history pin edit@2 stable` pins an existing view without syncing, even
while running. `edit@latest` uses the last publication. A bare stopped source
selects its latest view. List host pins with `pvisor history edit --pinned`.
Full apply and drop retain pinned views and their comparison baseline.
`pvisor history unpin edit@stable` releases one name. Release all pins before
removing or restarting the container. Use the full ID if its name is `pin` or `unpin`.
Use `pvisor apply edit@tested --path app.txt --dry-run --diff` to
preview before accepting a saved result. Historical writeback has a separate
ledger and leaves the current proposal intact. Resolve any conflict before
accepting another proposal. Historical apply is project-only and requires
that the current proposal has not been applied, even partially.
An interruption without confirmed completion blocks history, even for named
publications. Keep the stage for diagnosis. Guest labels do not extend retention.

`pvisor review NAME@2 --diff` compares with the original project, including
inherited branch changes. To compare only two versions, use `pvisor review NAME@1..2 --diff`.
If the list includes `v2`,
read `pvisor inspect --files NAME@2 -- cat app.txt` or save a copy with
`pvisor export NAME@2 --path app.txt -o NEWDIR`. Export before terminal
cleanup. See [workspace versions](../../docs/src/en/reference/cli.md#workspace-versions).

Multiple mounts, inherited hard links, special files, nested mountpoints and
trees exceeding 65,536 entries or 64 MiB of regular files use native staging.
Use `PVISOR_STAGE_BACKEND=native` for live lower access or if a program
requires atomic rename of inherited directories. The WAL overlay can return
`EXDEV` for those moves. Stage selection happens before execution; failed
publication never triggers a second run. `PVISOR_GUEST_KERNEL=linux`
selects Linux firmware and native staging.

Selecting `PVISOR_GUEST_KERNEL=rust-native` for `run --config` also defaults
eligible fresh VM workspaces to WAL + LSM. The guest keeps its configured
workspace path, including nested project paths. Sessions with file access
rules (including `--workspace-stage` safe defaults), exclusions, or an
execution checkpoint binding keep native staging. See
[RNGK workspace storage](../../crates/pvisor/README.md#rngk-workspace-storage).

For an existing `./project`, run to completion, preview, keep one subtree and
then discard the rest:

```bash
pvisor run --name edit -v ./project:/workspace:stage alpine:3.20 \
  sh -c 'mkdir -p /workspace/src; echo kept > /workspace/src/staged.txt; echo discarded > /workspace/scratch.txt'
pvisor review edit --diff
pvisor apply edit --path src --dry-run --diff
pvisor apply edit --path src
pvisor drop -i edit
pvisor rm edit
```

`review`, `apply` and `drop` accept the instance name or ID. `--mount` is an
exact absolute guest-target selector, not a host path or prefix. Omit it only
when the instance has exactly one staged bind. `inspect` lists the guest
`Destination` and `State` of each staged bind in `Pvisor.Changes.Mounts`;
`ps --format '{{.Changes}}'` shows only the aggregate state. With existing, disjoint
`./project` and `./notes` directories:

```bash
pvisor run --name edits \
  -v ./project:/workspace:stage -v ./notes:/notes:stage alpine:3.20 \
  sh -c 'echo kept > /workspace/result.txt; echo discarded > /notes/result.txt'
pvisor review edits --mount /workspace --diff
pvisor apply edits --mount /workspace --all --dry-run --diff
pvisor apply edits --mount /workspace --all
pvisor review edits --mount /notes --diff
pvisor drop -i edits --mount /notes
pvisor rm edits
```

Without `--mount`, use `./edit` for a local path and the full ID for a container.
A bare selector matching both fails, as does an exact native task ID matching
a different container by name, full ID or prefix. Use the task's stage path
or an unambiguous container selector. `last` is reserved for workspace lookup;
if a legacy container has that name, pass the stage path or container ID.
An explicit stage keeps its own Session even if it indexes newer Sessions.
For duplicate IDs, select the intended stage by its path.
Corrupt records/indexes, duplicate Session IDs and discovery errors refuse fallback;
explicit `--mount` bypasses path and Session lookup and selects an image
container's staged bind by its exact guest target.

Apply paths/globs are relative to the selected host source: `--path src` means
`HOST/src`, not `/workspace/src`. Authority is bound to that source and launch
generation; container rootfs writes are never applied to host `/`, and
`apply --rootfs` is refused for staged binds. Ordinary binds and volumes cannot
be selected with `--mount` for review/apply/drop.

Admission is conservative: any staged bind forbids direct-writable mounts,
even with apparently disjoint paths; disjoint read-only mounts are allowed.
Overlapping guest targets or canonical host sources involving a staged bind are
rejected. A staged host source of `/`, including an alias with the same filesystem
identity, is rejected. `--rm` conflicts with staged binds.

Live instances refuse review/apply/drop. `stop` retains stages without accepting
or discarding them. Before `start` can create a new generation, resolve all
remaining changes on every staged bind by apply/drop. Removal is explicit;
unaccepted changes, pending apply ledgers or unknown completion/recovery evidence block cleanup,
including force removal. Preserve evidence and reconcile failures first.
If `inspect` reports `State.Error` as `Container admission failed before VM launch`,
there is no guest workload to review. `start` and `rm` check the failed generation
before allowing retry or cleanup. `State.Error` reports runtime failure categories,
not raw diagnostic logs; a nonzero workload exit alone does not set it.
Partial apply leaves the unselected changes staged; drop never undoes accepted
host writes. There is no automatic test run, atomic multi-file writeback or
external-side-effect rollback. The full command contract is in the
[CLI reference](../../docs/src/en/reference/cli.md#container-staged-binds).

### Container terminals and storage

TTY allocation defaults `TERM` to `xterm` when no image/container or explicit
value is present; explicit values, empty values and unsets retain precedence.
Exec terminal defaults do not change the container environment.
On Unix, foreground `run -it` and `exec -it` forward the initial terminal
size and subsequent nonzero changes, even while input is idle. Each attachment
resizes its own guest PTY. Ctrl+C is sent as input to the guest terminal;
the frontend restores the host terminal when it returns. `-t` without input
only sets the initial size. For image containers, press Ctrl+P then Ctrl+Q
to leave `run -it`, `attach` or `exec -it` without stopping the process.
Override the sequence with `--detach-keys=ctrl-b,ctrl-d`. Pipes pass bytes unchanged.
`pvisor attach NAME` (also `container attach`) follows new output and connects
to the original main process, not a detached exec. Multiple writers share
the main PTY and its size. Use `--no-stdin --sig-proxy=false` to observe
without writing input or forwarding host signals. Use `logs` for history.
EOF on `attach` releases its input writer; a background `run -di` can
accept another writer. Foreground `run -i` still closes its pipe on EOF.
Signal proxying covers INT, TERM, HUP, QUIT, USR1 and USR2.
As with Docker CLI 29.10.2, keyboard detach returns 0 from `run` and
1 (`read escape sequence`) from `attach` and `exec`, not a workload status.
Without a PTY, stdout/stderr retain separate log streams. Current
human-readable list output is a pVisor rendering; scripts should use the
implemented quiet or explicit format options. Read the supported profile rather than assuming
that every flag of a registered Docker command is available.

Run `python3 apps/cli/tests/container_pty.py CLI IMAGE` with a local
image containing `/usr/bin/python3`, `/bin/bash`, `cat` and no entrypoint.
Use `docker` and then
the built `pvisor` executable with each guest kernel. This opens host PTYs
for concurrent run and exec, checks resize and input routing, and compares
host terminal attributes after Ctrl+C and ordinary nonzero exits.

P0 compatibility contracts run with
`mise run test -- pvisor pvisor-cli -- -E 'test(docker::) | binary(compose_cli) | binary(docker_cli) | binary(docker_p0_cli)'`.
The four `docker_native_p0_*` cases in `docker_cli` additionally require the native
fixture/firmware above and `--run-ignored only --test-threads 1`. They check bounded
automatic retries, manual-stop suppression/restart persistence, live/stopped
binary copies/read-only enforcement, and Compose graceful signal delivery.

Storage defaults to the current user's local data directory under
`pvisor/docker`. `PVISOR_DOCKER_HOME` selects an isolated store, including for
tests. It must be private to the current user and cannot be a bind-mount source
or ancestor. Images share the [local image store](../../docs/src/en/reference/shared-image-cache.md#local-image-store)
with spawn and the cache server; `PVISOR_IMAGE_STORE` selects it. Without that
override, an explicit Docker home keeps images in its own `images` directory.
Writers register Docker homes in `docker-catalogs-v1.json` before publishing
images or containers in new pools. Queries and prune previews do not register
the caller. Keep registered homes available and upgrade all clients together.
Writers initialize `images.json` before registration. An explicit `[]` means
no tags. A missing registered catalog blocks verification, pruning and ordinary
retirement. Restore the original file; do not replace a lost catalog with `[]`.
Use the original image store for tag changes and pulls, including last-tag removal.
After a same-filesystem home rename, a successful catalog write by the same
directory identity updates the registered path. Do not mark a moved home lost.
Prune checks each registered home's
catalog and containers, including stopped ones. Retry if a catalog is busy.
A missing or replaced home, or an existing pool without a registry, blocks
prune including previews. Stop writers and scheduled maintenance before changing
ownership. List owners with `pvisor image owners`. To register an old pool,
repeat `--migrate` for **every** existing Docker home including the selected
one. Each must have a valid `images.json`. This verifies their references and
pins; it does not copy image data or
discover offline owners. If the inventory is uncertain, do not approve it.

```sh
pvisor image owners --migrate /srv/home-a --migrate /srv/home-b
# Inspect the pool, before/after lists and roots before supplying the printed token.
pvisor image owners --migrate /srv/home-a --migrate /srv/home-b --approve TOKEN
pvisor image owners
pvisor image owners --retire DEVICE:INODE
pvisor image owners --retire DEVICE:INODE --approve TOKEN
```

Use the identity from the listing and the token from that specific preview.
An available home must have no images, containers or unfinished retirements.
Restore temporarily unavailable homes. Only if the original identity has been
permanently decommissioned, add `--confirm-lost` to **both** retirement calls.
This removes protection for the missing home; future GC can delete its data.
No ownership command deletes image content. Recheck `image owners` after any
interrupted update, then preview `image prune --dry-run --json`.

New pulls and builds use that image store's `image-pack-v1`: compressed directory
indexes and shared seekable-Zstd blobs. Small-file frames aggregate bottom-up;
large files group independent 1 MiB frames in blobs. VM reads go through the direct lazy
backend; ordinary reads do not accumulate a second raw disk cache. Full OCI
archives and extracted rootfs trees are temporary import/build inputs, except
explicit `--output` exports and live cold imports. On Linux x86-64 a cold
`run` can start from the verified extracted image while a separate process
publishes it. The container and its live forks keep that lower in the Docker
home until their removal. An explicit `pull` waits for durable publication. Original configurations remain under the image store's `configs`.
Directory-based records are supported and are not automatically removed.
Pool revisions remain pinned in container records across tag replacement/removal.
Short and fully qualified Docker Hub references address the same catalog tag.
Replacing or removing it through any alias affects that one identity; existing
containers and distinct tags retain their pinned revisions.
Writable filesystem/S3 cache preparation uses `PVISOR_IMAGE_STORE` as the parent of scoped
`staging/.import-*` directories, removed after success or error. No raw OCI
directory is retained. `SSL_CERT_FILE` can supply a host registry CA bundle.
Socket clients and the VM bridge require protocol V2; unsupported peers fail
without automatic downgrade, even when connection reuse is disabled.

Storage accepts Image Pack V1 only. To replace unsupported raw/paged or
prerelease Lazy Image V2 handles, re-pull the image and recreate pinned
containers. Source data is never automatically deleted.
Arbitrary xattrs are rejected because the current pool format cannot preserve
them. Cold random reads may decode up to a 1 MiB chunk; mmap uses ordinary guest
page caching, with no new DAX path or measured performance claim. See the
[runtime storage contract](../../crates/pvisor/README.md#independent-container-vm-lifecycle).
Per-generation control sockets live below an owned `0700`
`/tmp/pvisor-docker-UID` directory, keeping macOS Unix socket paths short.

## Prepared VM rootfs

Use the Rust SDK's `SnapshotStore::prepare_rootfs` to copy and verify a
quiescent source and commit its persistent pin. Keep the store independent of
the source, outside guest-visible or writable paths and private Host authority.
Use the returned base's `reference().id` for `ID`.

`pvisor run --config vm.toml --rootfs-base-store STORE --rootfs-base ID -- COMMAND` opens that
catalog entry in the ordinary Session owner, before default host rootfs or
OCI preparation. Both options are required together and conflict with `--rootfs`,
configured image sources, host execution and JSON `--spec`. TOML can
use `[vm.prepared_rootfs]` with `store` and `base = { id = "..." }`; omission
keeps prepared-rootfs selection disabled. Sessions persist the canonical selector and exact root path;
future owners must authenticate both rather than trust the path alone.

Warm opens verify the small record/seal and marker, then retain a GC lease in the
executor and native child; they do not reimport or fully hash the tree. Durable
catalog pins also preserve stopped Sessions after the preparer exits. Rootfs ownership
does not snapshot the workspace, promote OCI/lazy paths, or enable the default-off
lower-data/local-FLUSH experiments. Native execution checkpoint capture and
restore are unsupported for this source: the capability and Session admission report
that limit before capture, and no capture binding is installed. Workspace logical
checkpoints retain their independent behavior. See the runtime README for the
ownership and platform limits.

Successful owner process-tree cleanup is idempotent. Completion wakes the
watchdog for cleanup without waiting for the next cancellation poll. On Linux
the Session owner is a subreaper before the workload starts. Its watchdog discovers
descendants at cleanup rather than scanning `/proc` while the workload runs. It uses pidfds,
observes stopped forkers before rescanning, and reaps adopted descendants.
The frontend reaps its own owner child. After
Execution terminal publication, the owner allows the existing bounded RAM and storage
cleanup window before escalating. macOS keeps
birth-identity checks, polling and its existing limitations for missed reparented
orphans. These paths require platform-specific integration coverage.

## Prepared VM workspace

An explicit prepared workspace reads one fixed, owned generation while retaining
the live caller workspace as the apply destination. Prepare a quiescent source
before the Run using the Rust SDK's `SnapshotStore::prepare_workspace`. Use the
returned base's `reference().id` for `WORKSPACE_ID`.

```bash
pvisor run --config vm.toml --rootfs-base-store /opt/rootfs-bases --rootfs-base ROOTFS_ID \
  --workspace-base-store /opt/workspace-bases --workspace-base WORKSPACE_ID -- /bin/sh
```

A rootfs catalog record cannot substitute
for a workspace record. Preparation copies a quiescent source once; warm Runs
authenticate the catalog and seal without reimporting the source or auditing the
whole tree. The private store and generation must remain externally unmodified.

Run options require the workspace pair together. TOML uses
`[overlayfs.prepared_workspace]` with `store` and `base = { id = "..." }`.
`PreparedBase` selects both workspace and rootfs generations. The
`vm.prepared_rootfs` JSON/TOML representation is unchanged. A conflicting
CLI/config workspace selector fails. Sessions persist its canonical store/id for
independent later owners; serialized fields do not carry leases or ownership.

The first supported path requires a native VM, an authenticated prepared rootfs,
independent rootfs/workspace stores, one lower and fresh stage backing. It rejects
JSON `--spec`, host execution, staged compose layers, additional shares,
custom guest workspace positions, workspace checkpoint fork, and native execution
restore. The default live
workspace path is preserved inside the guest. Stores must be disjoint from that
live target, stage, root share, mutable VM backing and any
guest-visible sources, including canonical symlink aliases. Existing stage or
Run metadata is not permission to reopen or overwrite a previous Session.

The Session owner reopens the workspace-purpose catalog and passes its
typed lease with the exact prepared-rootfs `Arc<VmExecutor>` to the runtime. Fresh
upper/compact-journal creation occurs under the Run lease. The native child
independently authenticates the physical seal and holds its own lease; it does
not recheck catalog purpose. Completion/cancellation notifications retain their
pre-teardown timing through a read-only runtime executor-output observer.

Reads use the selected generation even when live files change. Staged mutations
retain that generation as their baseline; manual apply targets the live workspace
and keeps normal content-conflict detection. Immutable lower does not mean the
live apply target is protected. No new VM cache, writeback or DAX setting is
enabled by this selector. Default Runs retain their existing live-workspace
semantics. These interface changes do not establish a performance result.

## Source layout

- `src/cli.rs` and `src/windows.rs`: Unix and Windows root command dispatch.
- `src/session/`: Session arguments, configuration, launch, fork, checkpoint,
  status, inspection, review, apply and export.
  - `spawn.rs` starts a fresh configured Session or a workspace fork. Only the
    fork carries a parent isolation requirement and checkpoint lineage.
    `SessionService` owns checkpoint selection, retention and copying for both
    `fork --state workspace` and `run --workspace-from`; the CLI supplies
    command overrides, policy preflight and name reservations.
  - `spec.rs` executes prepared JSON without applying presets or current policy defaults.
  - `layout.rs` resolves workspace, lower layers, storage and result destinations.
  - `execution.rs` connects runtime drivers, Owner notifications and cancellation.
    `exec.rs` attaches to the selected live Host sandbox for both `exec`
    and `exec ./stage COMMAND`. It does not retry a failed lookup.
- `src/docker/`: Docker-compatible commands, image transfers, Compose and
  table formatting. `run.rs` selects the launch target, `container.rs` handles
  container operations, and `query.rs` handles listing, inspection and filters.
  `src/container_args.rs` is shared with Windows.
- `src/host/`: frontend and owner processes, bootstrap protocol, executable
  identity, signals, process cleanup and daemon discovery for memory pools.
  `protocol.rs` pins workspace and container selectors before owner dispatch.
- `src/terminal/`: platform terminal control, shell quoting and bounded diffs.
- `src/companions.rs`: trusted same-installation companion discovery/dispatch.
- `src/daemon/`: service commands, sandbox lifecycle,
  cache workers, pressure scheduling and detached memory pools.
- `src/api.rs`: uniform process-entry contracts; implementations live in
  `src/application.rs`.
- `src/bin/pvisor.rs`: executable entry point.
- `tests/`: executable/frontend integration tests, including tests that combine
  runtime APIs with command execution. Runtime-only tests remain in `pvisor`.

Normal startup, prepared JSON specs and restored Sessions share
`PVisorConfig::from_session_config` for network, Gateway and overlay settings.
Only fresh configured launches call `SessionService::configured_spec`.
The CLI resolves the policy workspace once, reuses its canonical path for the
workspace overlay, and selects storage from the same ordered lowers. Whole-root
stages keep the host project separate from the guest root. `LaunchFilesystem`
transfers image and prepared-base leases into the runtime before startup.
Prepared specs remain host-only; restored execution retains its existing
network restrictions. Sharing field assembly
does not grant additional restore or checkpoint capabilities.

For configurable runs, `session/config.rs` resolves the command, executor and
Gateway routes before selecting grants from the internal `session/agent.rs`
adapter. `session/safe/` applies the supplied rules and isolation defaults
directly to `SessionConfig` without matching client names.
Explicit environment, filesystem and network options take precedence over the
preset. File rules append unless `--clear-access` clears earlier rules.
Validation reads `run.profile` directly. Workspace forks preserve the parent's
required sandbox without reapplying current presets or defaults. Prepared JSON
runs do not enter this merge path.

The runtime README retains detailed execution, control, storage, service and
platform limits. Its command examples refer to these installed frontends.

## Build and validation

`gateway` forwards to `pvisor/gateway`; default builds keep Gateway optional.
Use `mise run test -- pvisor-cli` for application tests and `mise run test -- pvisor` for
runtime tests. Native VM and ignored environment-dependent gates retain their
existing prerequisites; compile checks are not real-guest validation.
`api_boundary` guards the single public module, declaration-only API and private
implementation methods. `api_contract` checks the process contracts through the
installed binary entries. Private parser/state tests stay inside the library;
Docker and Compose executable regressions retain their feature-owned targets.
Production builds deny Clippy's `unwrap_used` and `expect_used`; test assertions
may still use them. Run `mise run test-doc -- pvisor-cli` for API doctests and
`RUSTDOCFLAGS='-D warnings' mise exec -- cargo doc --locked --no-deps -p pvisor-cli`
for strict public documentation checks.

`command_extensions` checks executable help and dispatch. Select it with
`mise run test -- pvisor-cli -- --test command_extensions`.

`mise run test-isolation` checks prerequisites, then delegates building,
discovery and execution to one native nextest run. Its `rootless` profile selects
`rootless_local`, `run_config_cli` and `prepared_rootfs_cli`. Missing Linux
namespaces or writable FUSE access fail before the build. These tests also fail
when run directly without those capabilities.

On macOS, `macos_safe` tests Seatbelt and refusal of Host staging by default.
Real VM acceptance requires an HVF-capable machine. See the
[test architecture](../../tests/README.md#capability-gates-and-coverage)
for capability gates and coverage boundaries.

Interactive apply acceptance treats PTY output as a byte stream: picker checks
wait for complete candidate rows, and preview/restoration checks wait for complete
lines. The same nine interaction modes also run with one-byte reads, retaining
exclusion, conflict, writeback and exact saved-terminal-state assertions.

The pool-startup cancellation integration test reserves nextest's test-thread
slots while it runs. Concurrent cold execution of copied Mach-O binaries can
stall before `main` on macOS and consume its five-second resolver readiness
budget.

The `rootless_local` nested-stage/backing-visibility regression also reserves all
nextest slots, across test binaries. Its checkout-local fixture temporarily
creates real FUSE mounts in the host mount namespace. When CI checks out beneath
HOME, a concurrent safe Session staging that HOME would inherit those mounts and
correctly reject unsupported nested mounts. Its fixture variants run sequentially
within the test.
Use nextest (including `mise run test`) for this scheduling guarantee; direct
libtest execution must be serialized with `--test-threads=1`, with no concurrent
test binaries or independent test runners sharing the host mount namespace.

The ignored `minimal_guest_without_dev_repeatedly_reaches_ready_with_captured_stdio`
Session test needs KVM, a static C compiler and (for GNU builds)
`PVISOR_TEST_LIBRARY_DIR` pointing to local firmware. It boots an image containing
only a static Ready executable ten times each with one and two vCPUs, checks
unique Ready output and zero exit, and keeps every execution's logs on failure.
It covers PID 1's pre-Rust standard-stream repair when the image has no `/dev`.
Native Session tests pin an immutable CLI copy for each test thread. Its temporary
directory is removed when that thread exits normally; a process-static temporary
directory would never be destructed and would leak one executable per test
process. A regression checks removal after joining the owning thread. Abrupt
process death can still leave temporary evidence and is not claimed cleaned.

The ignored `native_stage_preserves_device_and_inode_across_ancestor_copy_up`
`run @root` test requires Linux x86_64/KVM and `/usr/bin/python3`. It stages a
write beneath the checkout's mount and checks pathname/open-FD device and inode
identity across mutable-backing metadata expiry, as well as unchanged host files.
Use `PVISOR_TEST_LIBRARY_DIR` for a GNU executable's local firmware;
`PVISOR_TEST_STAGE_BINARY` optionally selects an independently built CLI, copied
privately by the native stage fixture, for baseline/candidate comparisons:

```bash
PVISOR_TEST_LIBRARY_DIR=/absolute/firmware/directory mise run test -- pvisor-cli -- \
  -E 'test(native_stage_preserves_device_and_inode_across_ancestor_copy_up)' --run-ignored only
```

The Docker native acceptance test uses an isolated store and a native Linux
rootfs containing `sh`, `cat` and `sleep`. On macOS it signs a private binary
copy with the existing Hypervisor entitlement. Run it with local socket and
virtualization access:

```bash
PVISOR_DOCKER_TEST_ROOTFS=/absolute/path/to/rootfs mise run test -- pvisor-cli -- \
  -E 'binary(docker_cli)' --run-ignored only
```

It checks startup failure, exit codes, stdout/stderr, stdin EOF, PTY allocation,
detached lifetime, stop/start persistence, foreground signal forwarding, orphan
reaping and concurrent exec exit routing. A separate ordinary Session VM case checks
the default launch configuration's orphan reaping and exit status.

Set `PVISOR_DOCKER_TEST_IMAGE` to a pinned native Alpine reference to run the
container/build acceptance cases on freshly pulled compressed-pool images;
the fixture asserts a pool binding instead of installing a directory-backed
image. `PVISOR_DOCKER_TEST_ROOTFS` remains required by the separate ordinary Session
case. `PVISOR_DOCKER_TEST_BINARY` can select the static product executable with
embedded firmware, independently of Cargo's dynamic test artifact. It is copied
privately before use; macOS copies retain the existing signing procedure.


## VM-isolated image builds (experimental)

```bash
pvisor build --check .
pvisor build -t app:local --network=none .
pvisor run --rm app:local
pvisor build -f Dockerfile -t app:local --build-arg VERSION=1 \
  --output type=oci,dest=app.oci.tar .
pvisor build --no-cache -t app:local .
pvisor builder prune
pvisor builder prune --all --force --filter until=24h --keep-storage 2GB
```

`build` looks for `Dockerfile`, then `Containerfile`, unless `-f` is explicit.
`pvisor build -f - -t app:local . < Dockerfile.dev` reads a UTF-8 Dockerfile
of up to 16 MiB from stdin while keeping `.` as the local COPY context.
`--check` uses the same input. Stdin and inline Dockerfiles use the context
ignore files, not `Dockerfile.dockerignore`. The context itself cannot be a
tar stream. Repeat `--label KEY=VALUE` to override final image labels.
Progress on stderr identifies the stage and step; Compose also identifies the
service. The target (last stage by default) selects its transitive FROM and
COPY --from dependencies. Unrelated stages do not pull bases or execute RUN.
A variable in `COPY --from` conservatively retains all earlier stages. Numeric
stage references keep their original zero-based numbering.
`--check` validates the local context directory, definition syntax, stage
references, native platform and ignore rules. `--target` selects a stage by
name or zero-based index. `--check -q` is silent on success. For local COPY,
it checks that literal paths and globs match visible entries after filtering,
without following links or reading file payloads. Actual builds still check
variable-dependent paths, previous-stage files, storage boundaries and image
contents. Checks never open storage, pull bases, execute RUN or publish.
`--check` conflicts with `--pull`, `--no-cache`, `--iidfile` and `--output`.

`--ignorefile PATH` replaces default rules. Otherwise a definition-specific
`.dockerignore` wins, then `.dockerignore` or `.containerignore` (the latter
first for `Containerfile`). `--format docker` selects Docker schema 2 media
types instead of OCI. The export is still an image layout, not a Docker archive.

`build` reuses the image catalog, OverlayCore and the container VM launch path.
Every `RUN` executes in a fresh native VM as the host's ordinary user, with only
its private rootfs overlay and optional cache mounts writable. The build context is captured without
following symlinks; it is copied by `COPY`, never mounted into a RUN VM. No host
shell, Docker socket, host bind mount or privileged build mode is exposed.
The frontend owns each VMM through a private pipe; timeout/error reaps it, and
frontend death closes the pipe and terminates it. A stage's filesystem persists
between RUNs; guest processes do not. `--network=none` omits the NIC. The default
network retains the existing public IPv4 TCP/DNS restrictions.

The Dockerfile subset includes `FROM`/`AS`, completed-stage `COPY --from`,
`RUN` (shell/JSON), local `COPY` (JSON, globs, numeric or named `--chown`, octal `--chmod`),
`ARG`, `ENV`, `WORKDIR`, `USER`, `CMD`, `ENTRYPOINT`, `SHELL`, `LABEL`, `EXPOSE`,
`VOLUME` metadata, `STOPSIGNAL` and `HEALTHCHECK`. `.dockerignore`, negation and Dockerfile-specific
ignore files are supported. ARG values are not persisted as image environment;
explicit `--build-arg NAME` forwards only that host variable. Build arguments
are not secret storage. Simple `$NAME`/`${NAME}` expansion is supported.
`COPY --chown=user:group` resolves names from the destination image's
`/etc/passwd` and `/etc/group` during execution, never from host accounts.
Omitting the group uses the UID as the GID. Preflight only checks syntax.
`RUN <<END sh` or `RUN <<END bash` executes a terminated heredoc in the guest,
including quoted delimiters and `<<-` tab stripping. The full script affects
the cache key. `COPY --link` accepts one source into a fresh destination
without following prior symlinks. It does not produce an independent reusable
layer. `--check` can validate a WASI scratch output without RUN; actual
publication and execution still require the native platform.

Each finished stage becomes one flattened OCI layer with guest ownership/mode,
symlinks, hardlinks and merged deletions preserved. Successful `RUN` instructions
write persistent filesystem/configuration checkpoints. An unchanged build prints
`Using cache` for each reused RUN and does not launch its VM. Keys include the
native base manifest digest, instruction prefix, in-scope ARG values, selected
COPY paths/content/modes/symlinks/hardlinks, resource/network/time settings, and
the content digest of preceding RUN results. Unrelated context files and file
mtime changes alone do not invalidate a selected COPY; copying `.` naturally
includes the Dockerfile unless ignored. COPY and metadata instructions still
execute locally; their effects participate in subsequent RUN keys.
`--pull` resolves bases before checking RUN cache. `--no-cache` bypasses reads
but still refreshes successful checkpoints. Failed RUNs never enter the cache;
successful prefixes remain reusable. Cache blobs are verified before restoring.
Network resources are not polled on a cache hit: use `--no-cache` when external
dependencies must be refreshed. Build arguments are persisted in local cache
records and must not contain secrets.

Checkpoints live in `PVISOR_DOCKER_HOME/build-cache-v1`, independently of published
image data. Identical concurrent RUNs share a per-key lock and result. A shared
lease protects checkpoints through final publication. Sealed layers are reused
when only image metadata changes, avoiding a second full filesystem export.
Cache storage still uses flattened layers rather than incremental layers; cold
builds pay checkpoint export/import and warm builds pay blob verification/import.
`RUN --mount=type=cache,target=/path` shares scratch by target during one
build. For reuse across builds in the same store and canonical context, use
`RUN --mount=type=cache,id=packages,target=/path,sharing=locked ...`.
An explicit ID or `sharing=locked|shared` enables persistence; without an ID
the latter two use the target path. Writers are serialized even for `shared`.
`sharing=private` uses build-local scratch without an ID. Mount contents are
not part of image layers or checkpoint keys. `--no-cache` reruns instructions
but does not empty mounts. `builder prune` reclaims persistent mounts as
unused entries. No remote cache or automatic quota is implemented.

For a **trusted** Dockerfile, use a file grant rather than ARG or ENV:

```dockerfile
RUN --mount=type=secret,id=registry,required=true npm ci --userconfig=/run/secrets/registry
```

```bash
pvisor build --secret id=registry,src=/private/npmrc -t app:local .
```

The Compose equivalent is:

```yaml
services:
  app:
    build:
      context: .
      secrets:
        - source: credentials
          target: registry
secrets:
  credentials:
    file: /private/npmrc
```

Short form `build.secrets: [credentials]` uses the source name as the ID.
The Dockerfile may specify another absolute guest `target`; an ungranted
optional ID is not mounted. Only regular nonsymlink files permitting a hard
link into the store are supported. No host environment secret lookup.
Keep credentials outside **every** build context. Granted inodes, including
hard links, are excluded from that build's COPY snapshot. Other services
may have different grants. The build disables persistent checkpoints,
persistent cache mounts and guest RUN output when granted secrets. Commands
and their arguments remain visible; never put credentials in them. Only the
requesting RUN gets the read-only file. A malicious or careless command can
still persist the contents in an artifact or send them over the network.

`pvisor builder prune` follows Docker's builder command layout. It prompts unless
`-f`/`--force` is supplied; noninteractive calls require that flag. By default it
removes dangling checkpoints (configuration IDs absent from the image catalog);
`-a`/`--all` also removes checkpoints matching published images, never the images
themselves. It waits for active builds to finish, so live checkpoints are not
deleted. `--filter until=24h` selects records unused for at least that duration;
integer `ms`, `s`, `m`, and `h` durations are supported, not timestamps or compound
durations. Repeated filters require all age conditions to hold. `--keep-storage`
evicts least recently used eligible records until total logical cache bytes are
at most the target (integer bytes or decimal KB/MB/GB); protected or age-filtered
records can leave usage above it. The report counts logical file bytes, not
guaranteed filesystem free space. Repeated prune is safe. This command does not
prune containers, volumes, image pool content, abandoned build workspaces, or
the shared image cache service.

Tags are published after the shared content and immutable index are committed. A failed
step leaves existing tags unchanged. OCI output must name a new file and contains
only the standard layout/config/manifest/layer blobs, not the private rootfs.
Builds and instances share `PVISOR_DOCKER_HOME`; temporary builds do not appear in
`ps` and are removed on ordinary failure/success. Abrupt frontend death can leave
an unpublished temporary build directory.

This is a bounded Docker build profile, not full BuildKit compatibility. Remote
or stdin contexts, `ADD`, `ONBUILD`, implicit heredoc interpreters, non-cache RUN mounts,
external-image `COPY --from`, extended variable substitutions,
foreign architectures, device nodes and file capabilities are rejected. Source
paths traversing a symlink are rejected; copied symlinks remain symlinks. There
are no registry push, Docker archive output, remote cache or multi-platform
builds. Native acceptance must be recorded separately for Apple Silicon/HVF and
Linux/KVM. Rootless Linux preserves default guest-root symlink owners
in OCI output without host chown; non-root symlink owners are rejected when the
host cannot represent them. Guest-visible symlink-owner virtualization is not
claimed by this build profile.

## Same-host peer networks

The container network CLI follows Docker's network names and IPv4 options:

```bash
pvisor network create --subnet 172.20.0.0/24 dev
pvisor run -d --name web --network dev --ip 172.20.0.11 \
  python:3.12-alpine python -m http.server 8000
pvisor run --rm --network dev alpine:3.20 wget -qO- http://web:8000/
pvisor network ls
pvisor network inspect dev
pvisor stop web
pvisor rm web
pvisor network rm dev
```

`run --network` (alias `--net`) selects `bridge` by default, `none` for no NIC,
or an existing network name/unique ID prefix. The former `--peer-network` and
`--peer-address` options are rejected. The default bridge is a shared
`172.17.0.0/24` network; it supports IP-address communication without container
name DNS. User-defined networks provide live container-name DNS. A service bound
only to guest loopback is not reachable from another container. Port publication
is needed only for host access, not for member-to-member traffic.

Use `network ls --no-trunc` for full IDs. A 64-hex selector always refers
to an ID, never a name, even after removal. New names cannot be 64-hex IDs
or match an existing ID prefix. If a name and a prefix select different
networks, use a full ID; even `network rm -f` refuses ambiguous selectors.

`network create` accepts `-d/--driver bridge`, `--subnet` and `--gateway`.
Only canonical IPv4 /24 subnets in RFC1918 or `192.0.2.0/24` are supported.
Omitting the subnet allocates a free /24 from `172.18.0.0`–`172.31.255.0`.
Gateway defaults to the first host. Existing networks in this store cannot overlap.
`run --ip` requires a user-defined network and a non-gateway host address in its
subnet. Stopping a standalone container releases its address after teardown.
`start` must reacquire an explicit `--ip` or fail without disturbing the new
holder. Without `--ip`, `start` chooses a free address, which can change.
Use the container name for service discovery on user-defined networks.
An automatic restart retains the address through the owner's retry backoff.
Network names follow container-name syntax (1–128 ASCII letters/digits and
`_`, `.`, `-`, starting with a letter/digit). Container DNS labels are at most
63 bytes and must be unique on a network ignoring case. Network definitions and reservations are scoped to
`PVISOR_DOCKER_HOME`, persisted in that store and survive CLI restarts.

`network ls` supports `-q/--quiet`, `--no-trunc` and alias `list`.
`network inspect NAME...` emits Docker-style JSON including IPAM and active
endpoints. `network rm NAME...` (alias `remove`) refuses built-ins, live
endpoints, pending starts and project networks with retained members.
`-f/--force` only ignores missing networks and never disconnects containers.
Removing a network with stopped standalone containers leaves their original
network ID in `inspect`. Recreating the same name does not reconnect them:
recreate those containers to select the new network. Use `ps -a --filter
network=ID` to find references to a specific network, even after removal.

Each logical bridge uses direct Unix sockets with independent peer send budgets;
no host bridge or packet broker is created. The catalog lock is used only for
network configuration and address reservation. IPv4 TCP, UDP, ICMP and targeted
ARP are supported between members. External traffic retains ordinary TCP/DNS
egress. MTU is 1500. IPv6, non-/24 subnets, host/container modes, multiple network
attachments, `network connect/disconnect`, DNS aliases, general broadcast/multicast
and IPv4 fragments are unsupported and rejected/dropped explicitly.

Native Session `run --config` and embedded callers retain explicit
`[overlaynet.peers]`/`PeerNetworkSettings` for low-level user-private groups,
independently of the container store catalog. See the
[runtime contract](../../crates/pvisor/README.md#explicit-same-host-vm-peer-networks).

The Session owner calls `VmExecutor::prepare_process()` after self-exec and environment
restoration, before creating Tokio threads. Linux can then grow its high-FD table
while it is unshared. The temporary descriptors are closed immediately; no existing
FD, reserved runner destination or resource limit changes. Preparation failure is
nonfatal so a low descriptor limit does not disable host Sessions. A failed later VM
FD duplication retains its normal error. Other platforms keep their existing path.

## Optional ephemeral Session stages

For disposable sessions that do not need apply or checkpoint/restart recovery:

```bash
pvisor run --config host.toml --stage /path/to/fresh-stage --stage-durability ephemeral -- COMMAND
```

The equivalent configuration is `[overlayfs] durability = "ephemeral"`.
The default remains `checkpoint`; `strict` remains available. Ephemeral completion
retains ordinary output and validates observations, but omits the automatic
upper/preimage tree sync. It publishes a volatile marker instead of a durable
seal. Apply (including auto-apply), logical/execution checkpoints, and reuse
for another Execution are unsupported. Read-only inspection does not certify
post-crash output. Use a new stage for each session.

Guest fsync, normal writes, preimage hashing, audit/Session metadata persistence and
RAM offload writeback are unchanged. This is a stage completion option, not a
global persistence-off switch. Any comparison must disclose the reduced stage
guarantee and use the same binary/input for the two durability settings; no
performance or cross-runtime fairness claim follows from enabling it.

To also omit execution-time observations used for apply/recovery:

```bash
pvisor run --config host.toml --stage /path/to/fresh-stage --stage-durability ephemeral \
  --stage-recording off -- COMMAND
```

`--stage-recording on|off` defaults to `on`; `off` requires `ephemeral`, including
when settings come from TOML. The equivalent config is `[overlayfs]` with
`durability = "ephemeral"` and `recording = "off"`. This skips per-file journals
and their fingerprints, not ordinary writes, explicit fsync, image integrity
checks, execution results or audit logs. Outputs remain inspectable, but cannot
be applied, checkpointed or reused. Existing ephemeral behavior is unchanged
without this additional option. No performance benefit has yet been measured
for recording-off mode.

Network catalog commands report closed-output errors through the normal CLI
error path instead of panicking. A create/remove may already have committed
before its output fails; inspect the catalog before retrying a mutation.

## VM-backed product workflows

Use Docker-compatible `pvisor run` for containers and `pvisor run --config vm.toml`
for Agent Sessions on supported platforms. Virtualization is an execution backend,
not a separate public execution command. These workflows retain their existing
ownership, resource, output and lifecycle contracts.

`PVISOR_GUEST_KERNEL=rust-native` explicitly selects the embedded Rust kernel.
The automatic preference for RNGK applies only to ordinary Linux x86-64
image containers with a compatible bundle, not `--config` VM Sessions,
Dockerfile builds, live forks or managed/shared memory profiles. Other
platforms keep their existing defaults. See [staged container binds](#staged-container-binds-linux-only).

Direct rootfs execution is confined to the `pvisor-vm` example `vm_api_case` and
the hardware test driver. Neither is installed as a product command. Windows
builds use `cargo build --locked -p pvisor-cli --bin pvisor`; parser tests use
`mise run test -- pvisor-cli -- --lib --bin pvisor`. Unix runtime dependencies
are excluded; Windows container commands use the native profile below.

Full Unix installations include `pvisor-agent` and `pvisor-replay`. Automatic pools
and shared services use `pvisor daemon`.
Companion dispatch checks trusted adjacent executables. These components,
Session workflows and Windows packaging remain unported. `whp_smoke.exe`
is a test probe; embedded `pvisor-init` runs inside Linux guests.

### Windows container commands

The native WHP profile supports `pull`, `images`, `rmi`, `run`, `ps`, `exec`,
`logs`, `start`, `stop` and `rm`. It does not use Docker, WSL or a user-managed
Linux VM. Enable Windows Hypervisor Platform and hardware virtualization, then
place matching `libkrunfw.dll` and `pvisor-rootfs.bin.gz` beside `pvisor.exe`.

```powershell
pvisor run -d --name box --cpus 2 -m 512MiB -w /work alpine sleep 300
pvisor exec -e MESSAGE=hello -w /work box sh -c 'echo "$MESSAGE" > /work/result'
pvisor stop box
pvisor start box
pvisor exec box cat /work/result
pvisor rm -f box
pvisor rmi alpine
```

Run accepts `--name`, `-d`, `--rm`, `-i`, `-t`, `-e`, `--env-file`, `-w`, `-u`,
`--entrypoint`, whole `--cpus` (1–64), and Docker byte/k/m/g memory sizes
(128–65536 MiB). Exec accepts `-i`, `-t`, `-e`, `--env-file`, `-w` and `-u`;
independent execs can run concurrently. Environment files precede explicit
overrides and use the same literal parsing as Unix. A bare absent host variable
removes the inherited image/launch value.

Docker grouped spellings dispatch to the same operations: `container
run/exec/ls/start/stop/rm/logs` and `image pull/ls/rm`. `ls` also accepts `list`
(`container ls` also accepts `ps`), and `rm` also accepts `remove`.
`--net` aliases `--network`; `bridge` is the default and `none` omits the NIC. `run --help`
prints help; `run -h` is reserved/unsupported as on Unix, not a help shortcut.

`ps -a/-q/--no-trunc` uses the same columns, command quoting, status strings and
12-character default IDs as Unix, including quiet mode. Windows retains its
additional `--json` projection. `logs -f` follows the selected owner generation,
drains its final stdout/stderr through auto-removal, and ends when that owner
exits or is replaced. Boot diagnostics and exec output remain separate.

Stop accepts `-s/--signal` (Linux names or numbers) and `-t/--timeout`: default
10 seconds, `-1` waits indefinitely without force-stop, other negative values
fail during parsing. Without `-s`, the pinned image `StopSignal` applies,
defaulting to TERM. Finite waits must fit the monotonic clock; there is no
one-day limit. Batched start/stop/rm/rmi continue after individual errors and
return 1 if any target fails, matching Unix.

Start preserves private Linux filesystem writes and logs without pulling or
reapplying the image. A new owner generation fences old attachments. Unknown
or unconfirmed preparation cannot restart. `rmi -f` untags in-use images without
deleting container data; blob garbage collection is not yet provided.

Use `pvisor image prune-staging` to reclaim temporary downloads and extracted
files left by interrupted local image imports. The command checks each import
lease and leaves active imports, published images and legacy staging directories
in place.

Unix unit-test builds also compile and test the actual Windows argument parser.
This checks command/option spelling and literal values, not native pipe I/O or
WHP execution; those still require the Windows acceptance driver.

The bridge reuses OverlayNet for DNS/IPv4 TCP egress and same-store peer traffic.
It allocates retained addresses in `172.17.0.0/24`; `.1` is the virtual router.
`run -i` and `exec -i` support binary piped stdin and explicit EOF. `-it` uses
a real guest PTY with the initial console dimensions, UTF-8 and Ctrl+C bytes
handled by the guest terminal. Console modes/code pages are restored on return;
guest completion cancels an idle host stdin reader without another keystroke.
Live terminal resizing is not supplied by this frontend.

`-v`, `-p`, custom/host networks, build, Engine/Compose APIs, Sessions and their staged
filesystem workflows are not implemented. These fail explicitly rather than
silently falling back to host execution. See the
[native profile contract](../../crates/pvisor-containers/README.md) for ownership and bounds.

See the [platform matrix](../../docs/src/en/reference/platforms.md),
[binary inventory and implementation comparison](../../docs/src/en/reference/platforms.md#binaries)
and [shared real-VM API test driver](../../tests/vm_api_contract.py).

On Linux x86-64, `pvisor container branch SOURCE --offload --names a b`
enables explicit memory management for the two children. At an idle command
boundary, use `pvisor container offload a` and wait for its acknowledgement;
use `pvisor container resume a` before sending the next guest command.

## First run

`pvisor doctor` prints the next step on a terminal. Use `--verbose` for
platform details. Redirected text and `--json` retain the full diagnostic.
`pvisor onboard` asks the adjacent agent companion for a project image when installed.
It uses Alpine if the companion or Node.js is absent or no image is inferred
(use `--demo` for standalone Alpine) and uses a temporary project to verify a staged
write, reviewed preview and approved writeback. The demo removes its project
and stage. The demo warms the staged adapter cache. Native agent images use the container image catalog.
