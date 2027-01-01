<span id="1-from-a-command-to-a-session"></span>

# 1. Run a native task

Start with familiar shell commands. Ordinary host execution writes directly to the workspace and uses ambient networking. Continue to chapter 2 to review changes before accepting them. Each case runs independently.

### S-USE-001: Run and write directly

Use `pvisor run --config host.toml -- COMMAND` with `run.executor = "host"` for a trusted script that should write directly to the workspace. The bare `pvisor -- COMMAND` form runs in an offline VM and stages writes instead.

**Contract**: The command writes hello.txt in the workspace; the task completes without a staged changeset.

**Violation**: A successful command writes elsewhere or silently stages the file.

Execution and assertions: [Scrut S-USE-001](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-USE-001.md).

<span id="s-use-002-inspect-a-failed-session"></span>

### S-USE-002: Inspect a failed task

When a script fails, inspect its task exit code instead of treating a file as success.

**Contract**: The CLI preserves child exit code 7 and records failed.

**Violation**: The exit code is lost or failure is recorded as completion.

Execution and assertions: [Scrut S-USE-002](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-USE-002.md).

### S-USE-003: Bound a long task

Use `--timeout` for unattended work to bound a stalled script.

**Contract**: A sleeping task is stopped by its deadline and reports deadline_exceeded.

**Violation**: The task sleeps to completion or reports success.

Execution and assertions: [Scrut S-USE-003](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-USE-003.md).

### S-USE-004: Make a task repeatable

Use explicit `--config` to keep a stable task command and name; CLI arguments can override them.

**Contract**: CLI command and name override the TOML values; captured output is override.

**Violation**: Implicit configuration is loaded or CLI overrides are ignored.

Execution and assertions: [Scrut S-USE-004](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-USE-004.md).

[Learning path](index.md) · [2. Review and accept file changes](02-review-and-decide.md)
