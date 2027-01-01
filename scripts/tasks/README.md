# Task implementations

Use `mise run` for the project directory, pinned tools and shared environment.
The root [mise.toml](../../mise.toml) loads [domain tasks](../../tasks/) and
[script regressions](../../tests/tasks.toml).

Define task arguments in `usage`, shared prerequisites in `depends` and
ordered steps in `run` arrays. Use `alias` for alternate names. Pass native
runner arguments through unchanged. Keep scripts for work that needs its own
state or cleanup, such as isolated test runners and evidence collection.

Run `mise run test-task-routing` to check routing and failure behavior.
See [test architecture](../../tests/README.md) for suite ownership.
