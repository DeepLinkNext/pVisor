# Contributing to pVisor

Thanks for helping. This page is the short version; the full guide is
[community/contributing](https://deeplinknext.github.io/pVisor/community/contributing/).

## Before you start

- Ask in [Discussions](https://github.com/DeepLinkNext/pVisor/discussions) or [choose an issue form](https://github.com/DeepLinkNext/pVisor/issues/new/choose) for bugs, Docker compatibility, performance or feature requests. See [SUPPORT.md](SUPPORT.md) for what to include. Security problems follow [SECURITY.md](SECURITY.md) instead.
- Follow the [code of conduct](CODE_OF_CONDUCT.md). Contributions are licensed under [Apache-2.0](LICENSE).
- Larger changes: open an issue first so the design can be discussed before code.
- Documentation fixes should update both languages. Engineering follow-ups and
  acceptance requirements are collected in `docs/README.md`.

## Your first contribution

Start with a confusing instruction, a small regression test or a reproducible
compatibility report. Check [open starter issues](https://github.com/DeepLinkNext/pVisor/labels/good%20first%20issue)
and related PRs first. If none fit, describe the gap in a new issue. Comment
with your approach before starting a larger change. If someone is already
working on it, ask to collaborate. Leave a handoff note if you need to stop.

You don't need KVM or a model account to work on the homepage demo. With
Node.js 22.19+ in a checkout, run `node --test tests/home_demo.test.mjs`
from the repository root. It checks the simulated workspace, including a
partial apply and a conflict. It doesn't launch a VM.

For documentation, [prepare the development tools](#development-loop), edit
the matching `docs/src/en/` and `docs/src/zh/` pages, review both versions,
then run `python3 scripts/docs/check_site.py --record-translations` and
`mise run ci-docs`. See [docs/README.md](docs/README.md) for the site rules.

## Development loop

Install [mise](https://mise.jdx.dev/installing-mise.html) 2026.8.5 or newer, then run:

```bash
mise trust
mise install --locked
mise run setup
```

Tool versions live in `mise.toml`; Python development dependencies use `uv.lock`
and `.venv`. Platform libraries and virtualization permissions are documented in
the development guide. Task arguments follow `--`.
The main workspace and Rust native kernel use the same dated nightly, currently
`nightly-2026-07-21`. Keep `rust-toolchain.toml`, the mise pin and lockfile, and
the kernel's toolchain/provenance pins synchronized; do not use floating `nightly`.
Kernel builds reuse the selected Rustup home instead of installing a separate
toolchain under Cargo's `target/` cache.
The minimum mise version is a tested compatibility floor. CI and wheel builds
continue to use mise 2026.10.18 and the committed tool versions and lockfiles.

`mise run setup -- python` syncs only Python development dependencies, without
installing guest Rust targets. CI's shared setup action accepts a `tools` subset
and a `setup` scope (`none`, `python`, or `full`); tool versions stay in `mise.toml`.
CI disables automatic tool installation after provisioning so nested tasks keep
the requested scope. Full local setup and builds retain the complete tools.

For CLI work, `mise run dev` builds host debug binaries without preparing the
two kernels or enabling Gateway. Before the first product, VM shim or wheel
build on a fresh toolchain, run `mise run setup -- kernel`. This installs the
Rust source, compiler development libraries, LLVM tools and bare-metal target.
Native builds check the guest caches without installing these components.

```bash
mise run dev              # host binaries for local iteration
mise run setup -- kernel  # once per toolchain and guest architecture
mise run build:product    # debug CLI, agent and replay with embedded guest inputs
mise run build:product -- release
mise run build            # debug build of all supported components
mise run smoke            # build and check the debug product
mise run test             # Rust tests via cargo nextest, then Python tests
mise run test -- pvisor-core # limit Rust tests to one package
mise run ci -- "fmt-rust --check" "fmt-py --check"        # formatting
mise run lint             # clippy and ruff
mise run docs-build       # build and check the documentation site
```

`build:product`, `build:shim`, `build:shim-vm` and `build:all` accept `debug`
(default), `release` or `performance`. `mise run build -- PROFILE COMPONENT`
remains equivalent. `all` also builds the standalone guest init on Linux and
the VM-enabled containerd shim on Linux x86_64. `product` skips those separate
executables, not the guest inputs embedded in the CLI.

`mise run guest:init` builds the embedded supervisor as a release Linux musl
executable, even for debug hosts. `dev` only needs this guest input. The
product and VM shim also share `guest:linux` and `guest:rngk`. Direct Cargo
builds with `init-blob` still prepare their own supervisor by default.

Use `$CARGO_TARGET_DIR/product/PROFILE` (default `target/product/PROFILE`) for
the product executables, `libkrunfw.SOURCE` and `manifest.json`. The manifest
records guest paths for local probes and SHA-256 digests for packaging.
`mise run wheel` verifies the staged files against those digests. Direct
PEP 517 builds without mise still compile from source. The old `target/PROFILE`
paths remain usable but may be replaced by a host Cargo build.

`mise.toml` pins tools and loads the task files in [tasks/](tasks/).
`mise tasks ls` lists common entry points. Use `mise tasks ls --hidden --extended`
to find specialized tasks, their aliases and the file that defines each one.
Use `mise tasks deps ci:runtime` to see prerequisites and
`mise run --dry-run build:product -- release` to inspect a build. After changing
a task, run `mise tasks validate` and `mise run test-task-routing`. The existing hyphenated
names and their namespaced aliases (for example `ci-runtime` and `ci:runtime`)
run the same task.

See [development](https://deeplinknext.github.io/pVisor/community/development/)
for platform setup (Linux FUSE, KVM/HVF, OCI runtimes).

### Local tool overrides

Put compatible personal tool selections in `mise.local.toml`, which is ignored
along with `mise.local.lock`. To use Python, uv and jq already available on your
`PATH`, create:

```toml
# mise.local.toml
[settings]
disable_tools = ["python", "uv", "jq"]
```

Only disable tools you provide yourself. Python development tasks require
Python 3.12 or newer; when Python is disabled, `UV_PYTHON` falls back to `python3`
on `PATH`. Other project tools retain their default selections.

To select a different mise-managed version, use a local tool declaration:

```toml
# mise.local.toml
[tools]
python = "3.12.11"
```

Remove that tool from `disable_tools` if present. Check the effective selections
with `mise ls --current` and run the checks relevant to your change. Rust,
rustfmt, Clippy and Ruff versions can affect diagnostics and formatting; the
committed defaults remain the CI reference. Keep personal changes out of the
committed tool and dependency lockfiles. Release builds and recorded benchmark
comparisons use a clean checkout without personal overrides or disabled tools.
Use `mise install --locked` with the committed lockfile; regenerate it with
CI's mise 2026.10.18 when intentionally updating shared tool versions.

## Semantic specifications

Product promises are native Scrut specifications under `tests/spec/<feature>/`,
linked from the user documentation. Related public-behavior regressions live
beside each feature. A passing case is not
an approval:

- you may draft new cases and fix the implementation;
- you must not weaken existing claims, checks, or `xfail` annotations to get a pass;
- approving/revoking a case and editing `REVIEWED.toml` or `.approved/`
  snapshots are human-only maintainer actions.

Run `mise run cases -- --suite stage` for the STAGE specifications and
`mise run test-spec-fixtures` for native parsing, preservation and resource
contracts. Scrut has no digest-review mechanism; pending an explicit maintainer
decision, `--require-reviewed` fails closed and historical approval records stay
unchanged. Details: [testing](https://deeplinknext.github.io/pVisor/community/testing/).

## Pull requests

- Keep each PR focused; describe the behavior change and how you verified it.
- Run `mise run ci -- "fmt-rust --check" "fmt-py --check"`, `mise run lint`, and the relevant `mise run test` targets.
- Update the documentation that owns the behavior you changed, and keep
  `docs/README.md` conventions (one canonical page per subject).

### CI execution plan

The [PR and push workflow](.github/workflows/pvisor-benchmark.yml) runs on
`main`, `develop` and `next`. [CI scope](scripts/ci/ci_scope.py) examines the entire PR merge
diff or the push's before/after trees. Renames count as removal and addition.
Preview a committed diff locally (without GitHub history or artifact lookup):

```sh
mise run ci-plan -- --base "$(git merge-base origin/main HEAD)"
mise run ci-plan                 # full inventory
mise run ci-fast                 # task, workflow, format and Python lint
mise run ci-clippy               # workspace Clippy and strict API docs
```

1. Documentation PRs build the site without a product build or Pages credentials.
   Only the separate [documentation workflow](.github/workflows/docs.yml) deploys.
2. [Fast checks](.github/workflows/ci-fast.yml) validate the plan, workflows,
   task definitions and formatting, and run Python lint. Once they pass,
   [Rust, Python and Node preflight](.github/workflows/ci-preflight.yml),
   [product checks](.github/workflows/ci-product.yml),
   [macOS](.github/workflows/macos.yml) and performance checks run in parallel.
   For source-only workspace changes Clippy follows Cargo's reverse dependencies,
   including optional, target and test edges. If either `pvisor` or `pvisor-vm`
   is affected, Linux `rust-test` runs both with default features, separately
   from `gateway-features`. Runtime contracts also cover non-Cargo consumers.
3. Linux builds share the kernel and firmware. The product build supplies
   frozen binaries and matching firmware to the selected runtime tests.
   Only the Scrut feature jobs also wait for the tested `scrut-linux` executable.
   Changes confined to `tests/spec/<feature>/S-*.md` select those features;
   changing shared inputs or removing an owner widens discovery.
4. Each gate checks required successes and expected skips. The final `CI` check
   also compares the forwarded plan to the original. A missing prerequisite,
   cancellation or unexpected skip cannot satisfy a selected check.

Unknown inputs and unavailable dependency information retain broad coverage.
PRs can reuse complete Benchmark, macOS Core, macOS Runtime and Windows
results independently for an unchanged group on the same PR and base.
The summary links the evidence. A failed or incomplete group must run again.
Benchmark builds can restore the exact baseline from a successful `main`
push; both revisions are still measured on the same runner per suite.
Prefer **Re-run failed jobs** for targeted retries.

[Manual correctness](.github/workflows/ci.yml), nightly and release verification
use full preflight and product plans without PR history. Manually dispatch the
PR entry point to include performance comparisons.

For PRs, [allocation retries](.github/workflows/retry-macos.yml) require a
cancelled macOS job with no runner or steps and a GitHub hosted-runner
acquisition error. The workflow rechecks the open PR head and attempt after
1, 3 or 5 minutes, then retries the affected job and its dependents (failed
jobs only if both runners were unavailable). A cancelled workflow, another
test failure or attempt four ends automatic retries. The listener runs from
the default branch, never from the PR.

### Incremental Rust review

Run the same [standalone checker](scripts/ci/rust-review/) against committed
changes from the repository root. It builds only the checker, not pVisor:

```sh
cargo +stable run --locked --manifest-path scripts/ci/rust-review/Cargo.toml -- "$(git merge-base origin/main HEAD)"
RUSTUP_TOOLCHAIN=stable python3 -I scripts/ci/rust-review/test_review.py
```

On PRs, Repository cleanliness compares the PR base SHA to the checked-out
merge commit. See the job summary and full step log. **A pass is not safety
or API approval.** Reviewers must verify the invariants and public exposure.

- **Required:** place `// SAFETY: ...` directly above the line containing each
  new `unsafe` block, `impl`, function, trait or `extern` block (or above a
  `let` split just after `=`). Explain *why* the operation is sound, e.g.
  `// SAFETY: The owning file keeps this descriptor live until poll returns.`
  For `Send` explain ownership transfer; for `Sync` explain how concurrent
  access is synchronized. Give each impl its own rationale. For unsafe functions
  and traits, an adjacent `/// # Safety` section also counts. Contiguous line
  comments may continue the explanation. The check rejects fewer than 12
  alphanumeric characters and common placeholders such as `TODO`.
- **Advisory:** consider splitting new files over 1,000 implementation lines,
  files crossing that threshold, and files growing by at least 100 lines to
  over 2,000. Lines with Rust tokens count, excluding docs and test items.
  Check new unrestricted `pub` declarations (including re-exports, named
  fields and methods) and public trait methods. These are syntax hints, not
  effective visibility or signature compatibility analysis.

The checker reads changed `.rs` files in `src/` and at the root of each
explicit `workspace.members` entry. It skips test paths (`tests`, `*_tests`,
`tests_*`, `test_support`), test functions and common `cfg(test)` or
`cfg(all(test, ...))` items. A leading `// @generated` or rust-bindgen header
within ten lines gets an exclusion notice. Examples, integration tests,
vendor trees and the separate native kernel are outside this scope.

Git renames retain their baseline. Within each file, matching declarations
and token-equivalent unsafe sites count once per occurrence, independent of
line numbers. Changed block bodies and removed rationales are checked; unchanged
legacy debt is not. The parser also looks for literal unsafe blocks and impls
in macro input. It does not expand macros, resolve names, evaluate arbitrary
`cfg` expressions or infer unsafe calls. Review those manually. Missing Git
history or unparseable in-scope Rust fails the check.
