# pVisor Agent Instructions

## Default project scope

The `pvisor` runtime owns Session admission, Execution lifecycle and completion.
`pvisor-core` defines shared records, lifecycle transitions and trace framing.
Executors, OverlayFS and OverlayNet provide execution and access controls.
Gateway capture and replay own separate traces. The CLI and daemon live in
`apps/cli`. Replay and the containerd shim live in `apps/replay` and `apps/shim`.

Prefer targeted build, lint, and test commands over workspace-wide commands
when a workspace-wide command would pull unrelated crates into scope.

## Directory READMEs

Before changing any file, read the `README.md` of every directory on the path
from the repository root to that file. A directory README's rules apply to
everything below it and are not optional context.

## Comment discipline

- Keep comments short and factual. Explain only non-obvious constraints or
  reasons the code cannot express; do not repeat code or narrate edits.
- Never use comments to excuse workarounds, deferred fixes or unnecessary
  complexity. Fix the cause; any retained limitation must state its concrete
  effect and removal condition, without defending it on effort or scope grounds.
- Preserve required API documentation and necessary safety, ownership,
  synchronization and platform preconditions. Brevity must not omit a contract.
- Prefer code, types or tests for enforceable rules. Remove stale or redundant
  comments when touching the relevant code.

## Crate API boundaries

Migrate one crate at a time, following `pvisor-vm`'s API model. Do not turn an
incremental boundary change into a workspace-wide rewrite. Each migrated crate
must satisfy these rules:

- `lib.rs` exposes only `pub mod api`; implementation modules remain private.
  Do not retain root-level compatibility exports or expose an internal module
  to work around the boundary.
- `api` owns public data contracts and trait method declarations. Opaque owners
  may be re-exported from private implementations, but their state stays private.
  Method bodies, validation, platform dispatch and resource management belong
  in private implementations. Do not add public inherent methods there or put
  default method bodies in API traits.
- Keep API declarations uniform across the crate's supported platforms and
  features. Document capabilities and explicit unsupported-operation errors;
  keep platform conditionals in implementations rather than public signatures.
- Cross-crate callers use the owning crate's `api`, not its implementation state.
  Internal module collaboration should pass explicit inputs and ownership rather
  than sharing mutable implementation details. Avoid equivalent duplicate DTOs,
  blanket re-exports and wrappers that merely relocate the old public surface.
- Document every public contract, including fields and methods. Explain input
  validation, ownership, lifecycle/call ordering, synchronization, side effects,
  unsupported cases and state after failure where applicable. Enforce missing
  API documentation and check rustdoc with warnings denied.
- Test contracts from outside the crate through `api`: construction/defaults,
  validation, errors and ownership/lifecycle behavior. Keep private-state tests
  inside the crate. Add boundary guards against implementation exports, API
  bodies/conditional declarations and undeclared public methods. Do not expose
  internals solely for tests or weaken existing coverage during migration.
- Update affected callers and the crate README in the same step. Validate the
  selected crate and compile affected consumers; report environmental/platform
  coverage gaps separately from passing contract tests.

The following crates use this boundary.

- Runtime components include `pvisor-vm`, `pvisor-overlayfs`, `pvisor-overlaynet`,
  `pvisor-containers` and `pvisor-guest`.
- Applications include `pvisor-cli`, `pvisor-replay` and `pvisor-shim`.

Other crates retain their current interfaces until their own focused refactor.

## Documentation

Follow `docs/README.md` for site changes. Update matching pages in
`docs/src/zh/` and `docs/src/en/` together. After reviewing both versions, run
`python3 scripts/docs/check_site.py --record-translations` and `mise run ci-docs`.

## Benchmarks

Follow `benchmark/REGISTRY.md` for work under `benchmark/`,
`docs/src/*/benchmarks/` and `docs/overrides/assets/benchmarks/`. Find the
benchmark in `benchmark/registry.csv` before measuring or writing. Each user
page has three sections. Start with motivation, follow with experiment design
and finish with data and analysis. Keep engineering A/B and diagnostic results
out of user pages.

## Rust test discipline

1. In-file tests primarily use doctests for executable documentation and
   `rstest` in `#[cfg(test)]` modules for implementation rules and private state.
   Use named boundary/equivalence cases, meaningful parameter combinations and
   local fixtures; retain async runtime and time settings.
2. Every `api.rs` must provide doctests documenting key public workflows:
   construction, normal use, validation/errors and ownership/lifecycle where
   applicable. Examples use only the public API and assert observable results.
   Private behavior belongs in unit tests. Prefer runnable, self-contained
   examples; use `compile_fail` for compile-time contracts. Use `no_run` only
   when execution requires external services or platform resources, and state
   that prerequisite; compilation alone does not validate runtime behavior.
3. Crate `tests/` directories primarily use `proptest` to exercise public API
   contracts and cross-component behavior with bounded meaningful inputs or
   operation sequences. Assert independent invariants, validation errors and
   state after failure. Keep shrinking and failure persistence, and promote
   discovered failures to fixed regressions. Do not wrap fixed examples in
   property macros merely to satisfy this convention.

Keep deterministic boundaries, exact wire assertions and fixed scenario/resource
regressions, using `rstest` where appropriate. Source/architecture guards and
hardware/fault runners retain their native forms. Each case or generated input,
including shrinking attempts, owns fresh mutable resources, bounded waits and
cleanup. Random sampling must not replace explicit boundary coverage. Migrate
one crate at a time; preserve existing coverage and assertions during migration.

## Test command

Use `mise run test` as the default validation command. With no arguments it
runs the Rust workspace through `cargo nextest` in debug mode, then runs script
tests, Python tests, benchmark tooling tests and the default API doctests.

Pass one or more Cargo package names to run only their Rust nextest suites,
for example `mise run test -- pvisor pvisor-cli`. The runner accepts `cli`
for `pvisor-cli`, `core` (also `control` and `agentctl`) for `pvisor-core`,
`capture` for `pvisor-gateway` and `shim` for `pvisor-shim`. Use direct
`cargo test` only for doctests or an explicitly documented special runner.

After changing public API documentation or examples, also run
`mise run test-doc -- <package>` and rustdoc with warnings denied; a package-only
nextest run does not execute doctests.

## Semantic preservation specifications

AI may draft new cases, repair the subject implementation and maintain
conventional fixture tests. AI must not approve/revoke specifications, edit real
`REVIEWED.toml` ledgers or `.approved/` snapshots, or weaken existing
claims/checks/xfail annotations to obtain PASS.
Product specifications live in `tests/spec/<feature>/` and run through native
Scrut using `mise run cases`. Use `mise run test-spec-fixtures` for their
preservation, isolation and failure contracts. Human approval remains
distinct from a passing test; the Scrut digest-review replacement is pending
an explicit maintainer decision and `--require-reviewed` fails closed.
