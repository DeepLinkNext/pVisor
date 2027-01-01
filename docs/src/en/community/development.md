# Engineering guide


Run commands from the repository root. `mise tasks ls` lists common entry points. Use `mise tasks ls --hidden --extended` to see all tasks, aliases and source files. `mise run ci` runs the local check sequence, and `mise run ci -- check "test pvisor-core"` runs selected tasks in order and stops on failure.

Install [mise](https://mise.jdx.dev/installing-mise.html) 2026.8.5 or newer, then prepare the development environment:

```bash
mise trust
mise install --locked
mise run setup
mise run doctor
```

Use `mise run dev` for host CLI work. Before your first product build on a fresh Rust toolchain, run `mise run setup -- kernel` to install the Rust source, compiler development libraries, LLVM tools and bare-metal target for the guest architecture. Native builds reuse validated kernel inputs without reinstalling these components.

`mise.toml` pins Rust (including rustfmt and Clippy), Python 3.12, uv, Ruff, actionlint, jq, Zig, nextest and cargo-zigbuild. `setup` installs the current architecture's Linux musl guest target and syncs development dependencies into `.venv` from `uv.lock`; it neither installs pVisor itself nor builds firmware. The Python product still supports 3.10+; development tools use 3.12.

CI and wheel builds use mise 2026.10.18 with the committed tool versions and lockfiles. For compatible local tools already on `PATH`, set `disable_tools = ["python", "uv", "jq"]` in the `[settings]` table of the ignored `mise.local.toml`; disabled tools must be provided by the caller. Python development tasks require 3.12 or newer, and `UV_PYTHON` falls back to `python3` when Python is disabled. Select other mise-managed versions in that file's `[tools]` table and check them with `mise ls --current`. Release builds and recorded benchmark comparisons use a clean checkout without personal overrides or disabled tools.

`mise run` selects the project tools and environment without shell activation. For direct Cargo or Python commands, use `mise exec -- cargo …` / `mise exec -- python3 …`, or activate your shell following mise's shell setup instructions. Separate task arguments from mise with `--`; Rust tests use a second `--` between package names and nextest options, for example `mise run test -- core -- --offline`.

Platform package managers still provide native dependencies: Linux build libraries, FUSE, KVM and cgroup permissions, or macOS Xcode Command Line Tools and LLVM/GNU tools. See Build environment below and the executor guides. Machine-specific overrides belong in ignored `mise.local.toml`; keep personal paths and credentials out of shared configuration. Update tool versions in `mise.toml`, use CI's mise 2026.10.18 to run `mise lock --platform linux-x64,macos-arm64` and commit `mise.lock`; after changing Python dependencies, run `mise exec -- uv lock` and commit `uv.lock`.

## Repository layout and ownership

The Cargo workspace is organized by product responsibility. Its default member is `pvisor-cli`. Python `python/pvisor/` is an installable version marker, not a launcher or runtime implementation. Wheels install native executable scripts directly into the environment's bin directory; the old Python launcher and its binary override are obsolete.

| Directory | Responsibility |
| --- | --- |
| `crates/pvisor/` | Embeddable runtime, Session/Execution orchestration, executors, durable Session service, image preparation and cache mechanisms |
| `apps/cli/` | `pvisor` commands, terminal adapters and companion dispatch |
| `apps/agent/` | `pvisor-agent` command, native agent images and staged delegation |
| `apps/replay/` | `pvisor-replay` command, managed launch, replay engine, native agent adapters and continuation bridges |
| `crates/pvisor-vm/` | Native VM runtime, portable API, private VMM/platform implementations, embedded guest and kernel/firmware integration |
| `apps/cli/src/daemon/` | Linux x86_64 sandbox API, native guest protocol adapters and cross-platform cache/pool components |
| `crates/pvisor-core/` | Operation, Placement, policies, external interactions, file publication and trace framing |
| `crates/pvisor-gateway/` | Model request authorization, forwarding, protocol conversion and delivery coordination |
| `crates/pvisor-overlay-core/` | FUSE-independent OverlayFS operations and file access controls |
| `crates/pvisor-overlayfs/` | FUSE adaptation and mounts |
| `crates/pvisor-overlaynet/` | Egress policy, HTTP proxy and VM virtio-net path |
| `crates/pvisor-containers/` | Native Windows container runtime and portable catalog |
| `crates/pvisor-linux-compat/` | Linux compatibility probes for the reference kernel, Linux firmware and Rust guest kernel |
| `guest/pvisor-init/` | Linux PID 1, shared launch contracts and native process/file control engine |
| `apps/shim/` | containerd Runtime v2 shim; optional VM execution |
| `tasks/` | Build, test, package and CI tasks loaded by `mise.toml` |
| `python/pvisor/`, `setup.py`, `scripts/packaging/` | Python version marker and native-script wheel packaging |
| `apps/*/tests/`, `crates/*/tests/`, `guest/pvisor-init/tests/` | Rust integration tests; unit tests stay with their modules |
| `tests/unit/`, `tests/regression/`, `tests/hardware/` | Python unit, real-process regression and explicit hardware tests; shared drivers/resources stay in `tests/` |
| `examples/`, `benchmark/` | Executable product scenarios and performance measurements |
| `scripts/ci/` | CI checks and smoke-test entry points |
| `docs/src/zh/`, `docs/src/en/` | Documentation source; `docs/site/` is generated |
| `vendor/` | Patched third-party dependencies; product orchestration belongs in `apps/` and `crates/` |

Direct normal workspace dependencies (including target-specific edges; names below omit the `pvisor-` prefix):

```text
cli ──> pvisor, core, init, containers, overlaynet, overlay-core, vm
cli --features gateway ──> gateway, pvisor/gateway
pvisor ──> core, overlaynet, overlayfs, overlay-core, init, vm
pvisor --features gateway ──> gateway
replay ──> core
replay --features cli ──> pvisor
shim ──> core, init, overlay-core
shim --features vm ──> vm, overlaynet
containers ──> core, init, vm, overlaynet
vm ──> core, overlay-core, init
gateway ──> core, overlaynet
overlaynet ──> core
overlayfs ──> core, overlay-core
overlay-core ──> core
core, init, linux-compat ──> no other workspace crates
```

The daemon is part of `apps/cli`. Replay is a separate application whose default `cli` feature enables managed launch. `pvisor` has no CLI or Clap normal dependency; Clap is a development dependency for examples only. Build all three Unix programs with `cargo build --locked -p pvisor-cli -p pvisor-agent -p pvisor-replay`. Build the replay library without `pvisor` or Clap with `cargo build --locked -p pvisor-replay --lib --no-default-features`.

### pVisor source modules

| Implementation entry | Ownership |
| --- | --- |
| `apps/cli/src/cli.rs`, `windows.rs` | Root command parsing, help and dispatch |
| `apps/cli/src/session/`, `docker/` | Session and Docker command adapters |
| `apps/cli/src/host/`, `terminal/` | Frontend/owner startup, signals, terminal handling and output |
| `crates/pvisor/src/runtime/session_service/` | Durable Session lifecycle, workspace, forks, capture, views and policy |
| `crates/pvisor/src/runtime/execution/mod.rs` | In-process live Execution status/pause/resume/termination shared by Sessions and daemon |
| `crates/pvisor/src/execution_context/lifecycle.rs` | Per-Execution driver preparation, execution and finalization |
| `crates/pvisor/src/runtime/completion.rs` | Commit and validate completion binding Bundle bytes to terminal results |
| `crates/pvisor/src/docker.rs`, `image/` | Per-container VMs, image catalog and shared compressed image pool; ordinary OCI execution remains separate |
| `apps/cli/src/daemon/sandbox/`, `runtime.rs` | APIs, admission, records, supervisors and cgroup/VM ownership |
| `apps/cli/src/daemon/native/` | OpenSandbox/E2B guest protocol adaptation |
| `apps/replay/src/adapter/`, `bridge/` | Trajectory planning, agent selection and native continuation bridges |

The CLI owns arguments/display; the runtime owns execution and durable Sessions. VM, filesystem and network implementations stay in their owning crates. Core defines shared policies and wire DTOs. Sessions and daemon reuse in-process control while retaining their own authentication, admission, storage and confirmed cleanup.

See [Core architecture](../design/architecture.md#api-boundaries) for public interfaces and resource ownership.

### Core implementation boundaries

Core defines the shared lifecycle transitions, policy records, file publication and trace framing. Session owns admission, staged changes and checkpoint selection. Execution owns the running workload, live controls and completion evidence. See [Core architecture](../design/architecture.md) for ownership and [Operations and outcomes](../design/operations-events.md) for fields.

## Core metrics and dependency boundaries {#core-reduction-budget}

Run `mise run check-application-boundaries` to check the default runtime and application dependencies. CI passes `target/product/release/pvisor` to also report the binary size. `scripts/ci/check_application_boundaries.py` rejects application and terminal UI dependencies in the normal `pvisor` closure, and Replay, Gateway and terminal UI dependencies in the default `pvisor-cli` closure. The script reports the toolchain, runtime/application dependency counts, runtime-closure source lines, public Core declarations and application binary bytes. These metrics are informational: growth does not fail CI, and no committed baseline or maximum-size/count options are maintained. Forbidden dependency edges still fail the architecture check. Compare the reported metrics on the same platform/toolchain.

## Contributor commands

| Command | Purpose |
| --- | --- |
| `mise run dev` | Build the host CLI, Agent and Replay without Gateway or embedded product kernels |
| `mise run build:product` / `mise run build:product -- release` | Build those three commands with Gateway and both guest kernels |
| `mise run build` / `mise run build -- release` | Build all workspace executables supported on this platform; sign Hypervisor entitlement on macOS |
| `mise run install-cli` | Install signed release CLI to `CARGO_INSTALL_ROOT` or `~/.cargo` |
| `mise run wheel` / `mise run wheel -- debug` | Build a fresh wheel; place it in `dist/` after installation validation |
| `mise run fw -- build` / `mise run fw -- test` | Build firmware or run bundle/ABI regressions |
| `mise run fw -- extract LIBRARY DIRECTORY` | Load a trusted local libkrunfw and export `kernel.bin` and `kernel.json` to a new or empty directory for `PVISOR_KRUNFW_KERNEL_BUNDLE` |
| `mise run doctor` / `mise run doctor -- test` | Tool/platform diagnostics; mise installs missing tools first |
| `mise run check` | Compilation checks for the product and its dependencies |
| `mise run fmt` / `mise run ci -- "fmt-rust --check" "fmt-py --check"` | Format Rust/Python or check formatting |
| `mise run lint` | Clippy, Python and workflow lint |
| `mise run test` | Workspace Rust tests via nextest, followed by Python tests |
| `mise run test -- core pvisor cli` | Selected Rust packages: shared contracts, runtime and application |
| `mise run test -- cli` / `mise run test -- pvisor-cli` | Executable/frontend tests; `mise run test -- pvisor` selects runtime tests |
| `mise run test -- pvisor-vm` | VM-owner tests; macOS signs Hypervisor entitlement before nextest |
| `mise run test-py -- -k packaging` | Filter Python unittest checks in both test directories |
| `mise run test-py-unit` / `mise run test-py-regression` | Select isolated logic/mocked operations or real process/toolchain regressions |
| `mise run test-benchmark-tools` | Benchmark-tool unittest checks; included in the no-argument `test` aggregate and CI |
| `PVISOR_TEST_VM_BIN=target/release/pvisor mise run test-py -- tests.regression.test_vm_terminal` | Real VM terminal interaction regressions |
| `mise run test-isolation` | Strict Linux rootless/FUSE regressions; missing user namespaces do not skip checks |
| `mise run smoke` | Build debug CLI and check main commands |
| `mise run examples` | Build release CLI and run all examples; append names for a subset |
| `mise run cases -- --case S-DOC-001,S-DOC-002` | Selected documentation cases |
| `mise run benchmark` / `mise run benchmark -- nightly` | Process and Run Bundle benchmarks |
| `mise run docs-build` | Build bilingual documentation and check links |
| `mise run docs-serve` / `mise run docs-serve -- en` | Native Zensical preview with live reload; Chinese on port 3000, English on port 3001 |
| `mise run ci` | Check format/lint/tests and build without rewriting source |
| `mise run clean` | Remove build artifacts, preserving development environment/local Run records |

`mise run test`/`mise run test-rust` accept Cargo package names and aliases `pvisor`, `cli` (`pvisor-cli`), `core`, `control`/`agentctl` (Core compatibility aliases), `capture` (Gateway) and `shim` (`pvisor-shim`). With package arguments, `mise run test` runs only those Rust tests. CI shards use `mise run test-rust` without additionally running Python tests.

Runtime-only Rust tests remain in `crates/pvisor/tests/`. Executable/frontend integration test files, including mixed runtime/command tests, live in `apps/cli/tests/`; mixed files retain their runtime-only cases in `pvisor`. Native VM and environment-dependent tests keep their existing prerequisites and skip/ignore gates; compile checks do not validate real guests.

Default `test-py` discovery includes `tests/unit/` and `tests/regression/`; CI runs those disjoint subsets separately. Benchmark tooling uses `test-benchmark-tools`, not a second discovery path in `test-py`. Rust tests in `pvisor-core` verify shared Operation/Overlay contracts. Benchmark tests requiring `/proc` and Linux rootfs tools run only on Linux.

VM filesystem checks run inside the Linux guest and require root, Python and tar. From the repository run `PVISOR_TEST_GUEST_FS_DIRS=/var/tmp:. mise run test-py -- tests.regression.test_vm_filesystem` to check guest root/workspace filesystems separately. Checks skip without directory configuration; explicitly enabled failures are errors.

For a specific Rust integration test/filter, pass nextest arguments after `--`, for example `mise run test-rust -- pvisor-gateway -- --test llm_fixtures`. Run `mise run test-doc -- <package>` separately for doctests.

## CI responsibilities

| Workflow | Trigger and responsibility |
| --- | --- |
| [pVisor Benchmark](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml) | PRs and pushes to `main`, `develop` and `next`: plan affected checks, including PR documentation builds. Manual runs include performance comparisons. |
| CI | Manual or reusable full correctness checks without performance comparisons |
| Documentation | Relevant pushes and manual runs build both languages; only upstream `main` deploys Pages |
| Nightly Build | Daily or manual runs on `main` verify distributions and run KVM regressions |
| Publish Release | Stable `v*` tags validate and publish releases. Manual runs build candidates or resume a channel from a verified tag run. |

Preview committed changes with `mise run ci-plan -- --base "$(git merge-base origin/main HEAD)"`.
Run `mise run ci-fast` before pushing. Once fast checks pass, CI runs the selected
Rust, Python and Node checks in parallel with product tests, macOS and performance checks.
The Linux isolation job requires user namespaces and FUSE and uses one
release build for the filesystem, network and Gateway examples.

Require the final `CI` check. It accepts skips only when the plan excludes a check or
reuses verified results. A selected check must succeed. See the
[execution plan](https://github.com/DeepLinkNext/pVisor/blob/main/CONTRIBUTING.md#ci-execution-plan)
for selection and retry rules.

The shared setup action installs the same mise tools and Python development dependencies as local development. Its `native-firmware` input prepares macOS native firmware tools, and `static-musl` installs Linux system build libraries; tool versions come from `mise.toml`. A reusable workflow owns the two-platform wheel matrix, including mise with the same configuration inside manylinux. PR documentation builds do not cancel Pages deployments.

## VM guest startup

`pvisor-init` provides the shared `GuestConfig` library and the `pvisor-init` executable. `mise run guest:init` uses `rust-lld` to build a release Linux musl ELF for the VM architecture, including for debug hosts. The product CLI and VM shim share that input. `mise run dev` prepares the supervisor without building either kernel.

With `init-blob` enabled, `crates/pvisor-vm/build.rs` checks the selected ELF and embeds it as `/init.pvisor`, which runs as guest PID 1. An invalid explicit input fails the build. Direct Cargo builds without an explicit input still compile the supervisor under `target/pvisor-init/` to avoid the outer Cargo artifact lock. Callers supplying their own init must place it at the same guest path.

CLI/shim inject `/.pvisor-guest.json` containing argv, environment, cwd, workspace mounts, limits, optional networking and shim agent arguments. The supervisor initializes guest filesystems/console I/O, mounts the workspace, configures networking, launches the workload directly and reaps children. On exit, it reports the workload exit code using libkrun's private rootfs ioctl `0x7602`, then syncs/reboots. Nonzero exit fails the Execution; normal VM shutdown without a reported code fails with 125.

See [Guest init comparison](https://github.com/DeepLinkNext/pVisor/blob/555e750105e8072e0b85030dfb36226c66dae206/benchmark/pvisor/README.md#guest-init-comparison-apple-silicon) for measurements and scope.

## Packaging and names

The PyPI distribution uses `pvisor-sandbox`; the Python import package, installed CLI and runtime Rust crate use `pvisor`; the application crate is `pvisor-cli`, and companion crates use `pvisor-*`; environment variables use `PVISOR_*`. Wheel names follow `pvisor_sandbox-<version>-py3-none-<platform>.whl`.

## Build environment

Use `mise tasks deps build:product` to inspect the guest prerequisites. The product executables, `libkrunfw.SOURCE` and `manifest.json` live in `target/product/PROFILE` by default. Use this directory for VM work: a host Cargo build can replace the compatibility copies in `target/PROFILE`. `mise run wheel` verifies the staged files against the manifest hashes. A standalone PEP 517 wheel build compiles from source without requiring mise.

Use the Rust toolchain pinned in `mise.toml`, the default LLVM backend and platform linker. `mise run setup` installs the current architecture's guest target. Rust's bundled linker builds the guest supervisor as a static Linux musl ELF; macOS VM builds do not require Zig.

| Artifact | Linux | Apple Silicon macOS |
| --- | --- | --- |
| Host CLI | Static Linux musl ELF | Native Darwin executable with HVF entitlement |
| Embedded guest | Static Linux musl ELF | Static Linux musl ELF |
| `pvisor-vm` | Single Rust runtime crate | Single Rust runtime crate |
| Guest kernel | Compressed and embedded at build time | Compressed and embedded at build time |

`CARGO_TARGET_DIR` selects native build output shared by build/install/smoke/examples/cases. Wheel verification uses a fresh staging directory so old `dist/` packages cannot be mistaken for new artifacts. Linux CLI links musl statically and embeds the VM kernel. The mise installation and `setup` provide Zig, cargo-zigbuild and the Linux musl target. Linux wheels retain manylinux_2_28 for glibc Python installers.

Documentation tasks use an isolated uv environment with the same pinned Zensical as CI; no separate docs virtual environment is required.

See [Release process](releasing.md) and [Reproducible examples](examples.md) for releases/runtime requirements.

The private runtime modules use a libkrun 1.19.3 base with selected upstream backports. See the [upstream synchronization ledger](https://github.com/DeepLinkNext/pVisor/blob/main/crates/pvisor-vm/provenance/libkrun/UPSTREAM.md) for source commits, local adaptations and validation limits; the version number does not imply a complete 1.19.6 or 2.0 upgrade.

## VM API boundary

`pvisor_vm::api` is the sole external runtime interface. It declares portable structs and trait signatures with no conditional compilation or method bodies. Private modules implement the contracts; consumers import `VmConfiguration`, `VmRuntime`, `VmControl` and the snapshot/RAM traits they use. Platform services use `RuntimeSupport` on `VmPlatform`.

CLI, shim, examples and the init benchmark use this interface. Low-level register/device tests and hardware probes belong inside `pvisor-vm`. Static kernel extraction/packing lives in `crates/pvisor-vm/build_kernel.rs`; its existing build environment variables remain compatible. Firmware data ABI and OS FFI remain private. Historical trace/receipt identifiers and benchmark evidence retain their original names.

Run `mise run test -- pvisor-vm`; macOS signs its test executables with the existing Hypervisor entitlement. Real VM tests require host HVF/KVM access; Linux VM-creation tests require `/dev/kvm`.
