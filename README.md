<h1 align="center" id="pvisor"><img src="docs/overrides/assets/logos/pvisor-logo.png" alt="pVisor" width="280" /></h1>

<div align="center">

**Beyond Containers. Built for Agents.**

An agent-friendly sandbox and container runtime with Docker compatibility, VM isolation, and reviewable execution.

[Quick start](#quick-start) · [Interactive demo](https://deeplinknext.github.io/pVisor/#staged-task-demo) · [Review edits](#review-staged-changes) · [Benchmarks](#benchmarks) · [Docs](https://deeplinknext.github.io/pVisor/) · [简体中文](README.zh-CN.md)

[![CI](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml/badge.svg?branch=main)](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml)
[![Documentation](https://img.shields.io/badge/docs-latest-blue)](https://deeplinknext.github.io/pVisor/)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

</div>

<a id="running-tools-for-ai-agents"></a>

## Why pVisor?

**Run your existing images in dedicated VMs. Choose which edits reach your project.**
An agent can build and test a patch in a staged workspace while you keep editing
your checkout. Review the diff, apply the files you want, then test what you kept.
For a database that needs to persist writes immediately, use a volume instead.

| | What to check |
| --- | --- |
| **Compatibility** | Reuse OCI images and [familiar Docker commands](#coming-from-docker) without a Docker daemon. |
| **Isolation** | Each image container gets [its own VM and guest kernel](docs/src/en/security/executor-boundaries.md). You control mounts and network access. |
| **Control** | [Review a staged diff](#review-staged-changes) before writing to the host. A writable bind writes through immediately. |
| **Efficiency** | Fetch [published Image Packs](docs/src/en/reference/shared-image-cache.md) on demand or share identical memory pages across VMs. [Compare the trade-offs](#benchmarks). |

<a id="getting-started"></a>

## Quick start

<a id="run-a-container"></a>

### Run a container with the released CLI

Use **Linux x86_64 with KVM** or **Apple Silicon macOS with Hypervisor.framework**.
No Docker daemon, model account or API key is required. The host needs access to
GitHub and Docker Hub. [Check your host](docs/src/en/start/container-quickstart.md)
or [install with pip or Homebrew](docs/src/en/start/installation.md).

Run the [shell installer](scripts/install.sh) as your regular user:

```sh
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install.sh | sh
```

After `Installed pVisor` appears, select the stable CLI in this terminal.
The installer does not edit your shell startup files.

```sh
export PATH="$HOME/.local/share/pvisor/cli/current/bin:$PATH"
command -v pvisor
pvisor --version
```

Check that the path ends in `cli/current/bin/pvisor`, then run Alpine:

```sh
pvisor run --rm --network none alpine:3.20 echo hello
```

```text
hello
```

`hello` comes from the guest. The host pulls Alpine on first use; `--network none`
keeps the guest offline. `--rm` removes the container but keeps the image.
If the pull succeeds but the VM fails to boot, [check virtualization access](https://deeplinknext.github.io/pVisor/start/installation/#docker-prerequisites).

### Coming from Docker?

pVisor manages its own images and containers. It supports a [subset of Docker CLI commands](apps/cli/README.md#docker-command-profile-experimental)
and [experimental Compose workflows](apps/cli/README.md#compose-command-profile-experimental).
Keep Docker Engine for clients that require its socket or API.

### Run a second command in the same VM

Use the ID returned by `run -d` so a failed launch cannot target an existing
container. Run the block in the same terminal:

```sh
cid=$(pvisor run -d --network none alpine:3.20 sleep 600) &&
test -n "$cid" &&
pvisor exec "$cid" sh -c 'echo "inside the VM" > /tmp/result.txt' &&
pvisor exec "$cid" cat /tmp/result.txt
```

Expect `inside the VM`. The file is in the guest, not your project. Once you
have confirmed the result, remove this container and its writable layer:

```sh
test -n "$cid" && pvisor stop "$cid" && pvisor rm "$cid"
```

If any step fails, stop and [check the container's state](https://deeplinknext.github.io/pVisor/start/first-run/#docker-cleanup) before retrying.

### Try the current source build

The stable `0.4.0` CLI runs the examples above. It lacks `doctor`, `review --files`,
`drop -i` and `--workspace-stage`. For the full review workflow, [build from source](https://deeplinknext.github.io/pVisor/start/installation/#nightly-source)
and confirm `command -v pvisor` ends in `target/debug/pvisor`. Then run:

```bash
pvisor doctor --check-vm && pvisor onboard --demo
```

The probe checks VM creation and firmware discovery. The demo tests isolation
and a single writeback in a disposable Alpine project, without a model account.

## Choose how files reach the project

An image container has its own writable layer. What happens to a mounted directory depends on the mount:

| Bind mount | What happens to writes |
| --- | --- |
| `./project:/work:ro` | The container cannot write through this mount. |
| `./project:/work:rw` | Writes reach the host immediately. |
| `./project:/work:stage` | Writes stay pending until you accept them. Linux only. |

Use a managed volume for persistent service data. `:stage` applies to directory binds only. Don't combine it with `--rm` or a writable bind or volume. Pause host edits during import. [Staging rules and storage backends](apps/cli/README.md#staged-container-binds-linux-only)

On Apple Silicon, [stage the current directory in an offline VM](https://deeplinknext.github.io/pVisor/start/first-run/#macos-stage).
Use `--workspace-stage` with a directory outside the project. Pass that path to `review`, `apply -i` and `drop -i`.

### Review a saved version while an agent keeps working

**Current source build · Linux x86_64/KVM with RNGK.** [Workspace versions](https://deeplinknext.github.io/pVisor/reference/cli/#workspace-versions)
are available on `main` ([#365](https://github.com/DeepLinkNext/pVisor/pull/365)), not in stable `0.4.0`.
They capture confirmed file states, not every edit or a running process.

<details>
<summary>Pin a version, retest it in a fresh VM and preview writeback</summary>

Check the project with `pvisor doctor --workspace .`. For one eligible OCI
`:stage` bind, add `run --versioned` to refuse fallback to ordinary staging.
Before accepting or discarding changes, run `pvisor history NAME`.

1. Pause writers. On the host, `pvisor history pin NAME tested` synchronizes and pins
   the current files. Use `pvisor history pin NAME@3 tested` for an existing version.
2. Resume work. Inspect `pvisor review NAME@tested --diff` or run
   `pvisor exec NAME@tested COMMAND` in a fresh offline VM. The label is not proof of a passing test.
3. After confirmed exit, preview `pvisor apply NAME@tested --all --dry-run --diff`.
   Check writeback records separately with `pvisor history NAME --applied`.

Host pins survive full apply and drop. List them with `pvisor history NAME --pinned`.
Release each unneeded pin with `pvisor history unpin NAME@tested` before restarting or removing the container.

</details>

<a id="linux-preview-host-tools-and-staged-container-binds"></a>
<a id="review-changes-from-a-container-linux-preview"></a>
<a id="keep-one-file-from-a-container"></a>

### Review staged changes

**Linux with KVM · [check your build](https://deeplinknext.github.io/pVisor/start/installation/#verify-installation) first.**
Use a shell in place of an agent. It creates two files; you keep one.
Start in a fresh directory, check that `edit` is unused with `pvisor ps -a`,
and run each block separately. Stop on errors or unexpected output.

```bash
mkdir stage-demo &&
pvisor run --name edit --network none \
  -v ./stage-demo:/work:stage alpine:3.20 \
  sh -ec 'echo useful > /work/result.txt; echo temporary > /work/scratch.txt' &&
ls -A stage-demo &&
pvisor review edit --diff
```

`ls` should print nothing. The diff should show **two additions**: `result.txt`
and `scratch.txt`. Stop other writers, then open the picker:

```bash
pvisor apply edit --interactive --path result.txt
```

Press `d` to preview. Confirm with `y` only if the target is `stage-demo` and the
only addition is `result.txt` containing `useful`. Otherwise press `q` and stop.

```bash
cat stage-demo/result.txt &&
pvisor review edit --files
```

Expect `useful` and only `scratch.txt` pending. If the result is uncertain,
[check the writeback history](https://deeplinknext.github.io/pVisor/guides/review-apply/#handoff) before retrying or discarding anything.
To discard the temporary file, check the prompt and type `y` then Enter only
if it lists `scratch.txt` alone. Enter alone cancels.

```bash
pvisor drop -i edit
```

After a successful discard, remove the container and verify that `result.txt` remains:

```bash
pvisor rm edit && ls -A stage-demo
```

## Agent workflows

**A VM alone does not prevent writes to your checkout.** Choose how Codex
accesses the project. Both modes need a [current build](#try-the-current-source-build)
with `pvisor-agent` beside `pvisor`. Check `pvisor agent --help` first.

| Workflow | Where Codex runs | Where changes go |
| --- | --- | --- |
| [Delegate commands](https://deeplinknext.github.io/pVisor/guides/agents/codex/#codex-vm) | On the host. Only delegated commands run in an offline VM. | Review staged edits before applying them. |
| [Run Codex in a VM](https://deeplinknext.github.io/pVisor/guides/agents/codex/#native-codex) | In a networked VM with a separate login volume. | The writable bind updates your project immediately. |

To delegate, use a trusted Git project, Node.js 22.19+ and a signed-in host
Codex CLI. This uses your model quota:

```bash
pvisor agent delegate codex "Fix the failing tests"
```

**Retest the files you kept.** If you accept code but leave out a changed
lockfile, the VM tested a different set of files. Interactive delegation can
run checks in a fresh VM after writeback. A failed check does not roll it back.

### Review local changes on Linux

With a current build, [`run @host`](https://deeplinknext.github.io/pVisor/start/first-run/#agent-style)
stages edits from offline tools using the host kernel. It needs [FUSE and user namespaces](https://deeplinknext.github.io/pVisor/start/installation/#linux-setup).
[`run @root`](https://deeplinknext.github.io/pVisor/reference/cli/#run-host-tools) uses a VM but can read host files, including credentials.
Neither mode is the stable `0.4.0` workflow.

Limit [credentials and network access](https://deeplinknext.github.io/pVisor/guides/agents/#controls) before starting.
`drop` cannot undo writes you accepted, API calls or charges. Agent and IDE approvals still apply.
[Preview approval without a VM or FUSE](examples/pvisor/02-changeset-management/README.md).

## Benchmarks

**Cold start · pVisor 0.4.0 on Linux/KVM.** [Median of 30 runs](docs/src/en/benchmarks/lazy-image-startup.md)
from empty caches against the same local HTTPS server. Docker pulled the full
image. The pVisor Linux guest used an Image Pack published before timing began.

| Task in Python 3.12 slim | Docker: transfer / first output | pVisor: transfer / first output |
| --- | ---: | ---: |
| Read the OS release with a shell | 41.31 MiB / 1,437 ms | 1.26 MiB / 253 ms |
| Run a Python SQLite query | 41.31 MiB / 1,474 ms | 4.77 MiB / 519 ms |

Transfer counts response bytes through exit. Time runs from the start of the pull
to the first correct output. With a **warm cache**, Docker returned the SQLite
result sooner (132 ms vs. 333 ms). Ordinary pulls do not use Image Packs automatically.

**Memory · [four Linux VMs](docs/src/en/benchmarks/vm-memory/index.md).** Each loaded the same 64 MiB dataset.
After 10 seconds idle, sharing cut group PSS from 475 to 281 MiB but increased
full readback from 244 to 471 ms. Each configuration ran once.
For capacity planning, count [completed tasks](docs/src/en/benchmarks/density.md),
including [review, writeback](docs/src/en/benchmarks/supervision-cost.md) and retesting.

## Execution and integration

The [execution model](docs/src/en/design/execution-model.md) separates the result of a command from the files you accept. To try a second approach, [branch a supported workspace checkpoint](docs/src/en/concepts/resource-reuse.md). A workspace fork carries file progress, not running processes or external services.

| If you want to… | Start here |
| --- | --- |
| Run a coding agent | [Claude Code](docs/src/en/guides/agents/claude-code.md) · [Codex](docs/src/en/guides/agents/codex.md) · [Agent plugins](plugins/README.md) |
| Approve changes in CI | [CI guide](docs/src/en/guides/ci.md) · [Review and apply](docs/src/en/guides/review-apply.md) |
| Run parallel evaluations or RL workloads | [VM tool execution](docs/src/en/start/infrastructure.md) · [Integration matrix](docs/src/en/guides/infrastructure/integration.md) |
| Integrate a runtime | [Rust](crates/pvisor/README.md) · [containerd shim](apps/shim/README.md) · [Local daemon](apps/cli/DAEMON.md) |
| Choose a guest and storage backend | [Linux and the experimental Rust guest](guest/kernel/README.md#experimental-selection) · [Workspace WAL and native storage](crates/pvisor/README.md#rngk-workspace-storage) |

The Linux/KVM daemon supports partial OpenSandbox and E2B SDK profiles, not staged file acceptance.
Use `pvisor run --config FILE` for [native tasks](https://deeplinknext.github.io/pVisor/reference/cli/#run-task). Plain Host tasks write directly by default.

## Documentation

- **Evaluate:** [Why pVisor?](docs/src/en/why/index.md) · [Platforms](docs/src/en/reference/platforms.md) · [Benchmarks](docs/src/en/benchmarks/index.md)
- **Use:** [Install](docs/src/en/start/installation.md) · [First run](docs/src/en/start/first-run.md) · [Guides](docs/src/en/guides/index.md) · [CLI](docs/src/en/reference/cli.md) · [Examples](examples/pvisor/README.md)
- **Follow development:** [Architecture](docs/src/en/design/architecture.md) · [Release notes](docs/src/en/community/changelog.md) · [Roadmap](docs/src/en/community/roadmap.md)

## Contributing

[Start contributing](CONTRIBUTING.md) · [Ask a question](https://github.com/DeepLinkNext/pVisor/discussions) · [Report an issue](https://github.com/DeepLinkNext/pVisor/issues/new/choose) · [Code of conduct](CODE_OF_CONDUCT.md)

Sharing pVisor? [Media kit and recording script](https://deeplinknext.github.io/pVisor/community/media-kit/) · [Sharing card](docs/overrides/assets/logos/pvisor-social.png) · [11-second π field animation](docs/overrides/assets/logos/pvisor-review.gif)

For suspected vulnerabilities, follow [SECURITY.md](SECURITY.md). Keep details out of public issues.

## License

[Apache-2.0](LICENSE). See [NOTICE](NOTICE) for bundled third-party components.
