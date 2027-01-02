<div align="center">

<img src="docs/overrides/assets/logos/pvisor-logo.png" alt="pVisor" width="360" />

# pVisor

**A lightweight container runtime for AI agents and cloud workloads, combining Docker simplicity with VM isolation.**

[Quick start](#quick-start) · [Agent workflows](#agent-workflows) · [Benchmarks](#benchmarks) · [Documentation](https://deeplinknext.github.io/pVisor/) · [简体中文](README.zh-CN.md)

[![CI](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml/badge.svg?branch=main)](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml)
[![Documentation](https://img.shields.io/badge/docs-latest-blue)](https://deeplinknext.github.io/pVisor/)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

</div>

Use `run` to start an OCI image, `exec` to run another command in the same container, `logs` to check its output and `rm` to remove it. Each image container runs in its own VM with a separate guest kernel. You don't need a Docker daemon.

## Running tools for AI agents

An agent running a single test may need only a fraction of the tools in an image. With a [published Image Pack](docs/src/en/reference/shared-image-cache.md), a new CI worker can start before it downloads the entire image. It fetches data as the tools read it.

When you run evaluations in parallel, [each image container has its own kernel](docs/src/en/security/executor-boundaries.md). If the VMs load the same libraries or data, you can enable [page sharing](docs/src/en/benchmarks/vm-memory/index.md) with `-M` to reduce duplicate copies in memory.

You choose which project directories to mount. On Linux, use `:stage` to let the agent edit and test files, then decide which changes to keep after the container exits.

<a id="getting-started"></a>

## Quick start

<a id="run-a-container"></a>

### Run a container with the released CLI

Use **Linux x86_64 with KVM** or **Apple Silicon macOS with Hypervisor.framework**.
See [installation and VM prerequisites](docs/src/en/start/installation.md) for platform checks, Homebrew and native packages.
Use Python 3.10+ and allow access to PyPI and Docker Hub. To test this checkout instead, skip pip and [build from source](#try-the-current-source-build).

```bash
python3 -m venv ~/.venvs/pvisor
source ~/.venvs/pvisor/bin/activate
python -m pip install pvisor-sandbox
pvisor --version
```

Pip installs the released CLI, not this checkout. In a new terminal, run
`source ~/.venvs/pvisor/bin/activate` again. Use `command -v pvisor` to check
which installation you're testing.

Test guest boot directly with Alpine. No `doctor` command is required:

```bash
pvisor run --rm --network none alpine:3.20 echo hello
```

You should see `hello`. On the first run, the host downloads Alpine even though `--network none` keeps the guest offline. When the command exits, `--rm` removes the container but keeps the cached image.
If boot fails, [check the VM prerequisites](docs/src/en/start/installation.md#docker-prerequisites).

### Coming from Docker?

Keep the usual `run`, `ps -a`, `exec`, `logs`, `stop` and `rm` commands.
pVisor uses its own containers and images, not your Docker daemon. Check
`pvisor run --help` for supported flags **before** replacing `docker` in a script.

### Try the current source build

[Build from source](docs/src/en/start/installation.md#nightly-source) and confirm
`command -v pvisor` ends in `target/debug/pvisor`. In that same terminal:

```bash
pvisor doctor --check-vm && pvisor onboard --demo
```

The probe checks VM creation and firmware discovery. The demo verifies isolation
and a single writeback in a disposable Alpine project. For details, run `pvisor doctor --verbose`.
In a trusted project, `pvisor onboard` can also download and cache a toolchain image.

**Start native Codex in a VM** from a trusted project with `pvisor agent codex`.
Check `pvisor agent --help` first. Both workflows need `pvisor-agent` beside `pvisor`.
The first launch builds the image. Codex gets direct write access to the current
directory and a separate login in a named volume. Use `pvisor agent codex -- login --device-auth`
to sign in. No host Codex or Node.js installation is needed.

**Prefer staged edits with a signed-in host Codex?** [Have Codex fix a failing test in a VM](docs/src/en/guides/agents/codex.md#codex-vm) with this source checkout. Review two edits and keep just the code.

```bash
pvisor agent delegate codex "Fix the failing tests"
```

**Trying it without a model account?** Use a shell in Alpine to create a result and a scratch file, preview both and keep only the result.

- [Apple Silicon Mac — use a VM workspace](docs/src/en/start/first-run.md#macos-stage)
- [Linux with KVM — use a staged bind](#review-changes-from-a-container-linux-preview)

### Run a second command in the same VM

Use an unused name and run these commands in the same terminal:

```bash
pvisor run -d --name worker --network none alpine:3.20 sleep 600
pvisor ps
pvisor exec worker sh -c 'echo "tests passed" > /tmp/result.txt'
pvisor exec worker cat /tmp/result.txt
pvisor stop worker
pvisor rm worker
```

The second `exec` prints `tests passed`. The file lives inside the VM, not in your project.
Removing the container removes its writable layer.

pVisor supports a [subset of Docker CLI commands](apps/cli/README.md#docker-command-profile-experimental)
and [experimental Compose workflows](apps/cli/README.md#compose-command-profile-experimental).
It does not implement the Docker Engine API or the full Compose specification.

## Agent workflows

An agent fixing a test might also rewrite a lockfile or leave build artifacts behind.
Choose how its writes reach your project:

| Bind mount | What happens to writes |
| --- | --- |
| `./project:/work:ro` | The container cannot write through this mount. |
| `./project:/work:rw` | Writes reach the host immediately. |
| `./project:/work:stage` | Writes stay pending until you accept them. Linux only. |

On Linux x86-64, ordinary image runs prefer the bundled Rust guest (RNGK).
RNGK defaults to WAL + LSM for [eligible staged binds](apps/cli/README.md#staged-container-binds-linux-only)
and [VM Session workspaces](crates/pvisor/README.md#rngk-workspace-storage).
pVisor imports the project into an LSM snapshot and journals guest writes.
Pause host edits during import. Use `PVISOR_STAGE_BACKEND=native` for a live
lower directory or `PVISOR_GUEST_KERNEL=linux` for the Linux guest.

Before accepting or discarding changes, run `pvisor history NAME` to see
[saved workspace versions](docs/src/en/reference/cli.md#workspace-versions).
Check the project with `pvisor doctor --workspace .`. For a single OCI `:stage`
bind, add `run --versioned` to refuse fallback. Pause writers and use
`pvisor history pin NAME tested` from the host to publish and retain a version.
Use `pvisor history pin NAME@3 tested` instead to pin an existing version. Review
`NAME@tested` or start a fresh offline VM with `pvisor exec NAME@tested COMMAND`
while the agent continues. After confirmed exit, preview that version with
`pvisor apply NAME@tested --all --dry-run --diff`. Use `pvisor history NAME --applied`
for writeback records.
These are confirmed filesystem states, not every edit. Host pins survive
full apply and drop. List them with `pvisor history NAME --pinned` and release
them with `pvisor history unpin NAME@tested` before removing the container.

On Apple Silicon, [stage the current directory in an offline image VM](docs/src/en/start/first-run.md#macos-stage). Choose a `--workspace-stage` directory outside the project and pass that path to `review`, `apply -i` and `drop -i`.

<a id="linux-preview-host-tools-and-staged-container-binds"></a>
<a id="review-changes-from-a-container-linux-preview"></a>

### Keep one file from a container

On Linux with KVM and a [current build](https://deeplinknext.github.io/pVisor/start/installation/#verify-installation), try having a shell write a result and a temporary file. You won't need a model account. Use a new directory and an unused container name. Omit `--rm` so you can review both files after exit.

```bash
mkdir project && pvisor run --name edit --network none \
  -v ./project:/work:stage alpine:3.20 \
  sh -ec 'echo useful > /work/result.txt; echo temporary > /work/scratch.txt'
```

After a successful run, `ls` should show an empty directory and `review` should show both additions:

```bash
ls -A project
pvisor review edit --diff
```

Stop other writers. Open the picker with just `result.txt` selected:

```bash
pvisor apply edit --interactive --path result.txt
```

Press `d` to preview. Press `y` only if the target is your new project and the only addition is `result.txt` containing `useful`. Otherwise press `q` and stop.

```bash
cat project/result.txt
pvisor review edit --files
```

You should see `useful`. Only `scratch.txt` should still be staged. To discard it, check the list at the prompt and type `y` followed by Enter only if nothing else appears. Enter alone cancels.

```bash
pvisor drop -i edit && pvisor rm edit
```

The project keeps `result.txt`. For multiple staged mounts, [select each by its guest path](https://deeplinknext.github.io/pVisor/reference/cli/#container-staged-binds).

### Review local changes on Linux

To run tools already installed on Linux, use `run @host`. It stages edits in the current workspace and uses the host kernel, not a VM. It requires [FUSE and user namespaces](https://deeplinknext.github.io/pVisor/start/installation/#linux-setup) and runs offline only.

The `v0.4.0` release lacks `run @host`. Use a [current source build](https://deeplinknext.github.io/pVisor/start/installation/#nightly-source) or [check your installed commands](https://deeplinknext.github.io/pVisor/start/installation/#verify-installation). Version numbers alone may not distinguish builds.

<details>
<summary>Try a local script without a VM</summary>

Run `pvisor doctor` in your terminal. Continue only if you see `Host checks passed`.
Use an unused name and a fresh directory. Run each block separately and stop on unexpected results.

```bash
mkdir pvisor-demo && cd pvisor-demo && pwd
```

```bash
pvisor run --name edit-demo --network none @host sh -c '
  echo "Hello from pVisor" > hello.txt
  echo "Temporary notes" > scratch.txt
'
```

```bash
test ! -e hello.txt && test ! -e scratch.txt && echo 'Workspace unchanged'
pvisor review edit-demo --diff
```

Expect `Workspace unchanged` and exactly the two additions above. Stop other writers, then select the greeting:

```bash
pvisor apply edit-demo --interactive --path hello.txt
```

Press `d`. In the preview, press `y` only if the target matches `pwd` and just `hello.txt` is selected with the expected content. Otherwise press `q` and stop.

```bash
cat hello.txt
test ! -e scratch.txt && echo 'scratch.txt: absent'
pvisor review edit-demo --diff
```

Expect `Hello from pVisor`, `scratch.txt: absent` and only `scratch.txt` in the diff.
Confirm with `y` and Enter only if the discard list agrees and shows `0 environment; 0 unclassified`.

```bash
pvisor drop -i edit-demo && pvisor rm edit-demo
```

See the [full walkthrough](https://deeplinknext.github.io/pVisor/start/first-run/#agent-style) for recovery and separate approval steps.

</details>

<details>
<summary>No VM or FUSE? Preview an approval without launching a workload</summary>

From a source checkout with a built Unix CLI, Cargo with cached dependencies, Python 3.10+ and `diff`:

```bash
python3 examples/pvisor/02-changeset-management/approval.py target/debug/pvisor
```

The [offline example](examples/pvisor/02-changeset-management/README.md) previews a deletion and demonstrates why a broader selection cannot reuse the same approval.

</details>

**Staging controls writeback, not reads or external effects.** Mount only what the agent needs.
`drop` cannot undo accepted files, API calls or charges. To use host tools in a VM,
[`run @root`](https://deeplinknext.github.io/pVisor/reference/cli/#run-host-tools) stages writes but exposes readable host files, including credentials.
Check [credentials and network access](https://deeplinknext.github.io/pVisor/guides/agents/#controls) before connecting a model. pVisor does not disable agent or IDE approvals.

## Benchmarks

In a [30-round Linux/KVM benchmark](docs/src/en/benchmarks/lazy-image-startup.md), Docker pulled the full OCI image. pVisor ran the Linux guest and fetched data from an Image Pack published before timing began. Both started with empty caches and used the same local HTTPS server.

| Task in Python 3.12 slim | Docker: transfer / first output | pVisor: transfer / first output |
| --- | ---: | ---: |
| Read the OS release with a shell | 41.31 MiB / 1,437 ms | 1.26 MiB / 253 ms |
| Run a Python SQLite query | 41.31 MiB / 1,474 ms | 4.77 MiB / 519 ms |

Both columns show medians. We counted response bytes through process exit and timed the interval from the start of the pull to the first correct output. With a warm cache, Docker returned the SQLite result sooner (132 ms vs. 333 ms). A normal registry pull does not automatically use an Image Pack.

In a [separate memory experiment](docs/src/en/benchmarks/vm-memory/index.md), four Linux VMs each loaded the same 64 MiB dataset. After 10 seconds idle, group PSS was 475 MiB without page sharing and 281 MiB with it. Reading the data back took longer with sharing: 471 ms instead of 244 ms. The experiment measured each configuration once. Savings were smaller when each VM loaded different data.

## Execution and integration

| If you want to… | Start here |
| --- | --- |
| Run a coding agent | [Claude Code](docs/src/en/guides/agents/claude-code.md) · [Codex](docs/src/en/guides/agents/codex.md) · [Agent plugins](plugins/README.md) |
| Approve changes in CI | [CI guide](docs/src/en/guides/ci.md) · [Review and apply](docs/src/en/guides/review-apply.md) |
| Run parallel evaluations or RL workloads | [VM tool execution](docs/src/en/start/infrastructure.md) · [Integration matrix](docs/src/en/guides/infrastructure/integration.md) |
| Integrate a runtime | [Rust](crates/pvisor/README.md) · [containerd shim](apps/shim/README.md) · [Local daemon](apps/cli/DAEMON.md) |
| Try the experimental Rust guest kernel | [Build, selection and limits](guest/kernel/README.md#experimental-selection) |

The Linux/KVM daemon supports partial OpenSandbox and E2B SDK profiles, not staged file acceptance.
Use `pvisor run --config FILE` for [native tasks](https://deeplinknext.github.io/pVisor/reference/cli/#run-task). Plain Host tasks write directly by default.

## Documentation

[Installation](docs/src/en/start/installation.md) · [First run](docs/src/en/start/first-run.md) · [CLI reference](docs/src/en/reference/cli.md) · [Examples](examples/pvisor/README.md) · [Architecture](docs/src/en/design/architecture.md) · [All benchmarks](docs/src/en/benchmarks/index.md) · [Release notes](docs/src/en/community/changelog.md)

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development and testing. Ask questions in [Discussions](https://github.com/DeepLinkNext/pVisor/discussions) and report vulnerabilities through [SECURITY.md](SECURITY.md).

## License

[Apache-2.0](LICENSE). See [NOTICE](NOTICE) for bundled third-party components.
