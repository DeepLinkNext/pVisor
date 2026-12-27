<div align="center">

<img src="docs/overrides/assets/logos/pvisor-logo.png" alt="PolicyVisor" width="420" />

# PolicyVisor

**A container runtime optimized for agent workloads**

[English](README.md) · [简体中文](README.zh-CN.md)

[Try staged edits](https://deeplinknext.github.io/pVisor/start/first-run/#agent-style) · [Install](https://deeplinknext.github.io/pVisor/start/installation/) · [Documentation](https://deeplinknext.github.io/pVisor/) · [Examples](examples/pvisor/README.md) · [中文文档](https://deeplinknext.github.io/pVisor/zh/)

[![CI](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml/badge.svg?branch=main)](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml)
[![Documentation](https://img.shields.io/badge/docs-latest-blue)](https://deeplinknext.github.io/pVisor/)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

</div>

pVisor lets you run a tool or agent first, then decide which file changes to keep.
On Linux use `run @host` for a local script or mount a project with `:stage` in
an image container. Staging controls writeback, not reads or external effects.

- **Stronger isolation**: Each image-based container has [its own Linux kernel](docs/src/en/security/executor-boundaries.md), keeping the agent's tools separate from host processes and other containers.
- **Lower memory use**: With [page sharing](docs/src/en/benchmarks/vm-memory/index.md) enabled, agents using the same tools and libraries can share one copy of identical pages across VMs.
- **Faster tool startup**: [Lazy images](docs/src/en/benchmarks/lazy-image-startup.md) load content on demand, so an agent can start a tool before the whole image downloads.

## Getting started

**Coming from Docker?** [Run a familiar image command](#run-a-container).
On Linux, try [`-v ./project:/work:stage`](docs/src/en/start/first-run.md#docker-stage)
next. Keep your image and script, then choose which edits reach the project after exit.

Already installed? [Try a local script](#review-local-changes-on-linux) or
[run a container](#run-a-container). Otherwise [install the CLI](docs/src/en/start/installation.md).
For the default [source build](docs/src/en/start/installation.md#nightly-source),
run `export PATH="$PWD/target/debug:$PATH"` at the repository root and stay in this terminal.

<details>
<summary>Have the source and a built CLI? Try review without FUSE or a VM</summary>

From the checkout with a current Unix CLI, Python 3.10+ and `diff`, run this
preview (replace the binary path if needed):

```bash
python3 examples/pvisor/02-changeset-management/approval.py target/debug/pvisor
```

You should see a proposed deletion and a refused broader selection. No VM,
FUSE, account or workload is needed. [Try accepting it](examples/pvisor/02-changeset-management/README.md)
in the disposable project.

</details>

### Review local changes on Linux

Let a shell write two files, then keep just the greeting. Use an interactive
terminal on Linux x86_64 with [FUSE and user namespaces](docs/src/en/start/installation.md#linux-setup).
No VM image or model account is needed. On Apple Silicon, [try a container](#run-a-container).

Check Host prerequisites in the terminal where you will run the task:

```bash
pvisor doctor
```

If you see `Host checks passed`, try the demo below. VM firmware is not required.
Otherwise resolve failed checks first. No `doctor`? [Check the installation path
and build capabilities](docs/src/en/start/installation.md#verify-installation).
The `v0.4.0` tag lacks `@host`; version numbers alone are not enough.

Use an unused container name (`edit-demo`) and a fresh directory. Run each block
separately in the same terminal. Stop on any error or unexpected result.

```bash
mkdir pvisor-demo && cd pvisor-demo && pwd
```

Note the project path. `@host` stages writes in this workspace. For tasks
spanning sibling directories, start in their common parent:

```bash
pvisor run --name edit-demo --network none @host sh -c '
  echo "Hello from pVisor" > hello.txt
  echo "Temporary notes" > scratch.txt
'
```

Stop other writers. Verify that neither file reached the project and review both additions:

```bash
test ! -e hello.txt && test ! -e scratch.txt && echo 'Workspace unchanged'
pvisor review edit-demo --diff
```

Expect `Workspace unchanged` and exactly the two files and lines above.
Open the picker with only `hello.txt` checked:

```bash
pvisor apply edit-demo --interactive --path hello.txt
```

Press `d` for the diff. **Only in the preview**, press `y` if the target
matches `pwd` and the only change adds `hello.txt` with `Hello from pVisor`.
Otherwise press `q` and stop. In the picker, `a` selects all.

After success, verify the project and review what remains:

```bash
cat hello.txt
test ! -e scratch.txt && echo 'scratch.txt: absent'
pvisor review edit-demo --diff
```

Expect `Hello from pVisor`, `scratch.txt: absent` and only `scratch.txt` in
the diff. **Keep `-i`** to see the full list before discarding:

```bash
pvisor drop -i edit-demo
```

Type `y` and press Enter only if the directory is right, the only file is
`scratch.txt` and you see `0 environment; 0 unclassified`. Enter alone cancels.
If anything changes or the command fails, keep the stage. Never retry without
`-i`. Only after a successful discard, release the name:

```bash
pvisor rm edit-demo
```

The greeting stays in your project. See the [walkthrough](docs/src/en/start/first-run.md#agent-style)
for recovery and [optional automation with `--reviewed`](docs/src/en/start/first-run.md#automation).

### Run a container

For the image example, install the released CLI with Python 3.10+ if needed:

```bash
python3 -m venv ~/.venvs/pvisor
source ~/.venvs/pvisor/bin/activate
python -m pip install pvisor-sandbox
command -v pvisor
pvisor --version
```

[Installation](https://deeplinknext.github.io/pVisor/start/installation/) covers
Homebrew, native packages, and the platform checks for each example.

Prepare KVM on Linux x86_64 or
Hypervisor.framework on Apple Silicon macOS, then run:

```bash
pvisor run --rm alpine:3.20 echo hello
```

Expect `hello`. The command runs in a separate Linux VM and removes its container
after exit. First use downloads the image. Follow the
[Docker walkthrough](https://deeplinknext.github.io/pVisor/start/first-run/#docker-style)
to keep a sandbox running, execute another command, inspect it, and clean up.

| Goal | Bind mode | When writes reach the host project |
| --- | --- | --- |
| Read source only | `:ro` | No writes through this mount |
| Generate files directly | `:rw` | Immediately |
| Review before accepting | `:stage` (Linux) | Only on `apply`; use `--name`, not `--rm` |

The experimental command subset includes image-based
[`pvisor compose`](apps/cli/README.md#compose-command-profile-experimental);
it does not implement the Docker Engine API or the full Compose specification.

### Choose where to run your tools

| Goal | Use | What to check |
| --- | --- | --- |
| Review a local script's edits offline on Linux | [`run @host`](docs/src/en/start/first-run.md#agent-style) | Uses the host kernel and stages workspace edits. Only `--network none` is supported; startup fails if required controls are unavailable. |
| Give tools a separate kernel and limit host files they can see | `run IMAGE` | Install tools in the image. Mount only what they need; on Linux use [`:stage`](docs/src/en/reference/cli.md#container-staged-binds) for review, not `:rw`. Use `--network none` for offline guest execution. |
| Reuse host tools inside a VM without an image | [`run @root`](docs/src/en/reference/cli.md#run-host-tools) (Linux x86_64/KVM) | Guest networking defaults off. Writes are staged, but the VM can read live host files, including accessible credentials. |

Staging controls writeback, not reads or network access. For a remote model,
[choose credentials and network policy](docs/src/en/guides/agents/index.md#controls)
before launch. `drop` cannot undo API calls, database writes, charges or applied files.

### Command shortcuts in this source tree

For the supported Unix command profile, `alias docker=pvisor` lets you use
familiar commands: `inspect` queries container or image metadata, `kill` signals
containers, and `export` writes a stopped container rootfs tar. Unknown commands
fail rather than executing a host workload. Native tasks use explicit `spawn`;
options-only `--config` / `--spec`
invocations remain supported. Use `inspect --files` for a task filesystem view
and `kill --session` to stop a task. Docker lookups never fall back to tasks.
A shell alias does not redirect SDK Docker sockets or subprocess executable lookup.

Check `pvisor --help` before using shortcuts: older builds can run bare
commands directly on the host. In this checkout on Linux x86_64/KVM,
**`pvisor -- COMMAND` means `pvisor run @root COMMAND`**.
Startup failure never falls back to the host. Native options such as `--timeout`
before `--` select `spawn` instead. Plain host `spawn` writes directly by default;
`spawn --safe` stages workspace edits but can allow model APIs by program name.

### Complete a task with your agent

After the staged-edit demo, [connect the agent or script you already use](https://deeplinknext.github.io/pVisor/guides/agents/).
Start with a small task in your own project, review the diff, then apply the
files you want or discard the stage. For a practice project, follow the
[Claude Code repair tutorial](https://deeplinknext.github.io/pVisor/guides/agents/claude-code/#repair-task).

> Developer preview: approval-free agent operation still needs validation
> for cloud models and approval behavior. The agent guide lists the recorded
> controlled-client tests. pVisor does not automatically disable agent or IDE approvals.

<a id="linux-preview-host-tools-and-staged-container-binds"></a>

## Review changes from a container (Linux preview)

Use a fresh directory and an unused container name. Mount the project with `:stage`:

```bash
mkdir project
pvisor run --name edit -v ./project:/workspace:stage alpine:3.20 \
  sh -c 'echo "Hello from a VM" > /workspace/hello.txt'
pvisor review edit --diff
```

If the run and review succeeded and the only addition is `hello.txt`
containing `Hello from a VM`, open the picker:

```bash
pvisor apply edit --interactive --path hello.txt
```

Press `d` to preview the selected file. In the preview, press `y` only if
the target and diff match your review. After success, verify the file before cleanup:

```bash
cat project/hello.txt && pvisor rm edit
```

`:stage` is a pVisor extension; ordinary `:ro` and `:rw` mounts keep their existing
behavior. Only staged binds write results back to recorded host sources, not the
instance rootfs. Review after exit; multiple staged binds require `--mount`.
Staged binds cannot use `--rm` or mix with direct-writable mounts. Use drop for
remaining candidates when needed before removing the instance. See
[mount selection and lifecycle](docs/src/en/reference/cli.md#container-staged-binds).

## Execution and integration

pVisor also supplies execution environments for agentic inference, evaluation,
and RL post-training. Resource sharing and idle-memory reclamation help manage
machine capacity; execution records and staged changes help you review results.
Capabilities depend on the interface, executor, and platform.

- Existing experiments: `pvisor spawn` is **planned for retirement**, with no removal date set. Existing scripts can keep using it. Prefer `pvisor run` for new workloads; check [option compatibility](docs/src/en/reference/cli.md#spawn-migration) before migrating.
- Agent plugins: [Pi, DSH and Codex task adapters](plugins/README.md) use native `spawn → review → apply/drop`; built-in Agent tools remain separate.
- Embedded runtime: integrate the [Rust runtime](crates/pvisor/README.md).
- Platform APIs: use the [local daemon](apps/cli/DAEMON.md) for partial OpenSandbox/E2B SDK profiles on Linux/KVM, or the [containerd shim](apps/shim/README.md).
- Container workflows: the experimental [Docker-style CLI](apps/cli/README.md#docker-command-profile-experimental) runs one VM per image-based container.

These interfaces have separate lifecycle and capability contracts. Daemon APIs do not expose staged file acceptance. Container staged
binds have their own review/apply/drop contract. Start with the
[VM tool-execution tutorial](https://deeplinknext.github.io/pVisor/start/infrastructure/)
for a caller-script example, or consult the
[integration matrix](https://deeplinknext.github.io/pVisor/guides/infrastructure/integration/).

### Try the experimental Rust guest kernel

On Linux x86_64 with KVM, use a `pvisor` build that embeds the Rust guest kernel
(`mise run build` builds one from this checkout). Select it for a single run:

```bash
PVISOR_GUEST_KERNEL=rust-native pvisor run --rm --cpus 2 --memory 16m alpine:3.20 echo hello
```

Expect `hello`. The environment setting applies only to this command. Linux
remains the default; if you exported the variable, run `unset PVISOR_GUEST_KERNEL`
to switch back. The Rust profile on x86_64 supports 1–64 vCPUs with at least
16 MiB or 1.5 MiB per vCPU rounded up, whichever is larger. Workloads may need
more RAM. Snapshot and restore are not supported. See the
[Rust guest kernel README](pvisor-kernel/README.md#experimental-selection) for details.

## Documentation

- [pVisor 0.4.0 release notes](docs/src/en/community/changelog.md#v040)
- [Installation](https://deeplinknext.github.io/pVisor/start/installation/): prepare and verify your environment
- [First run](https://deeplinknext.github.io/pVisor/start/first-run/): run a container or review a staged task from launch to cleanup
- [Agent guides](https://deeplinknext.github.io/pVisor/guides/agents/): command setup, credentials, and network access
- [CLI reference](https://deeplinknext.github.io/pVisor/reference/cli/): commands and configuration
- [Benchmarks](https://deeplinknext.github.io/pVisor/benchmarks/): measured workloads and conditions
- [Architecture](https://deeplinknext.github.io/pVisor/design/architecture/): execution mechanisms and ownership

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) to set up the toolchain and run targeted
checks. Ask questions in [Discussions](https://github.com/DeepLinkNext/pVisor/discussions)
and report vulnerabilities through [SECURITY.md](SECURITY.md).

## License

[Apache-2.0](LICENSE). See [NOTICE](NOTICE) for bundled third-party components.
