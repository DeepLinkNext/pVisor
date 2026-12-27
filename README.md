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

pVisor supports a subset of Docker CLI commands and adds commands to review and accept an agent's changes.

- **Stronger isolation**: Each image-based container has [its own Linux kernel](docs/src/en/security/executor-boundaries.md), keeping the agent's tools separate from host processes and other containers.
- **Lower memory use**: With [page sharing](docs/src/en/benchmarks/vm-memory/index.md) enabled, agents using the same tools and libraries can share one copy of identical pages across VMs.
- **Faster tool startup**: [Lazy images](docs/src/en/benchmarks/lazy-image-startup.md) load content on demand, so an agent can start a tool before the whole image downloads.

On Linux, mount a project with `:stage` to keep file changes out of your working tree. After the container exits, use `review` to see the diff, `apply` to keep selected paths, and `drop` to discard the rest.

## Getting started

Choose what to try:

- [Review staged edits](https://deeplinknext.github.io/pVisor/start/first-run/#agent-style): use a local shell to create two candidate files and keep one. No model account or VM image is needed.
- [Run a container](https://deeplinknext.github.io/pVisor/start/first-run/#docker-style): start a separate Linux VM from an image and run a command.

### 1. Install the CLI

With Python 3.10+:

```bash
python3 -m venv ~/.venvs/pvisor
source ~/.venvs/pvisor/bin/activate
python -m pip install pvisor-sandbox
pvisor --version
```

[Installation](https://deeplinknext.github.io/pVisor/start/installation/) covers
Homebrew, native packages, and the platform checks for each example.

### 2. Try the CLI

#### Run a container

Prepare KVM on Linux x86_64 or
Hypervisor.framework on Apple Silicon macOS, then run:

```bash
pvisor run --rm alpine:3.20 echo hello
```

Expect `hello`. The command runs in a separate Linux VM and removes its container
after exit. First use downloads the image. Follow the
[Docker walkthrough](https://deeplinknext.github.io/pVisor/start/first-run/#docker-style)
to keep a sandbox running, execute another command, inspect it, and clean up.
The experimental command subset includes image-based
[`pvisor compose`](apps/cli/README.md#compose-command-profile-experimental);
it does not implement the Docker Engine API or the full Compose specification.

For the supported Unix command profile, `alias docker=pvisor` lets you use
familiar commands: `inspect` queries container or image metadata, `kill` signals
containers, and `export` writes a stopped container rootfs tar. Unknown commands
fail rather than executing a host workload. Native tasks use explicit `spawn`;
options-only `--config` / `--spec`
invocations remain supported. Use `inspect --files` for a task filesystem view
and `kill --session` to stop a task. Docker lookups never fall back to tasks.
A shell alias does not redirect SDK Docker sockets or subprocess executable lookup.

On Linux x86_64/KVM, **`pvisor -- COMMAND` now means `pvisor run @root COMMAND`**.
It runs in a VM with guest networking off and writes staged for review. The VM
can read accessible host files, including credentials. If it cannot start,
pVisor does not retry on the host. Use `run -it @root` for an interactive shell.
For the previous direct-write behavior, use `pvisor spawn -- COMMAND` explicitly.

#### Review local changes on Linux

On Linux x86_64, `pvisor run @host` uses installed tools and stages workspace
writes without a VM. It requires FUSE and user namespaces. On Apple Silicon
macOS, use a [VM workspace](docs/src/en/guides/executors/vm.md) for staging.
With a build from `main`, choose a new directory and an unused container name (`edit-demo` here).
Run each block separately in the same terminal. Stop if a command fails.

```bash
mkdir pvisor-demo
cd pvisor-demo
pvisor run --name edit-demo --network none @host sh -c '
  echo "Hello from pVisor" > hello.txt
  echo "Temporary notes" > scratch.txt
'
pvisor review edit-demo --diff
```

Check both additions. Stop other writers, then open the picker with only `hello.txt`
checked. Press `d` to preview the diff. **In the preview**, press `a` to accept
only the greeting, or `q` to cancel.

```bash
pvisor apply edit-demo --interactive --path hello.txt
```

After a successful apply, verify the greeting and review what remains:

```bash
cat hello.txt
pvisor review edit-demo --diff
```

Expect `Hello from pVisor`. Only if `scratch.txt` is the sole remaining change
and you do not need it, discard it and release the name:

```bash
pvisor drop edit-demo && pvisor rm edit-demo
```

Use `pvisor ps -a` to find stopped containers. `drop` discards pending changes;
`rm` releases the container name. The
[staged task walkthrough](https://deeplinknext.github.io/pVisor/start/first-run/#agent-style)
checks the original directory, staged view, and final file state at each step.
No model account or VM image is needed for this Host example.

### 3. Complete a task with your agent

After the staged-edit demo, [connect the agent or script you already use](https://deeplinknext.github.io/pVisor/guides/agents/).
Start with a small task in your own project, review the diff, then apply the
files you want or discard the stage. For a practice project, follow the
[Claude Code repair tutorial](https://deeplinknext.github.io/pVisor/guides/agents/claude-code/#repair-task).

> Developer preview: approval-free agent operation still needs validation
> for cloud models and approval behavior. The agent guide lists the recorded
> controlled-client tests. pVisor does not automatically disable agent or IDE approvals.

`@host` uses the `spawn --safe` preset and refuses to start if required controls
cannot be installed. Ordinary `spawn` tasks on the host write
through by default. File acceptance does not undo remote API calls, database
writes, charges, or previously applied files. See
[security boundaries](https://deeplinknext.github.io/pVisor/security/).

<a id="linux-preview-host-tools-and-staged-container-binds"></a>

## Review changes from a container (Linux preview)

Use a fresh directory and an unused container name. Mount the project with `:stage`:

```bash
mkdir project
pvisor run --name edit -v ./project:/workspace:stage alpine:3.20 \
  sh -c 'echo "Hello from a VM" > /workspace/hello.txt'
pvisor review edit --diff
```

If the run and review succeeded and only `hello.txt` was added, open the picker:

```bash
pvisor apply edit --interactive --path hello.txt
```

Press `d` to preview the selected file. In the preview, press `a` only if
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

On Linux x86_64/KVM, a build from `main` can also
[run host-installed tools with `pvisor run @root`](docs/src/en/reference/cli.md#run-host-tools)
without pulling an image. It can read the live host filesystem, including readable
credentials. Use `-v ../experiment:/:stage` to choose where to retain changes.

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
