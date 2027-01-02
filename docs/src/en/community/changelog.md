# Release notes

## pVisor 0.5.0 {#v050}

**Planned release.** These notes describe the changes since [0.4.0](#v040). Use the commands below with a matching 0.5.0 build.

**A container runtime for the agent era.** An image packages the tools an agent can use. The agent chooses its next command as it works. pVisor runs each image container in a dedicated VM, with a choice of persistent storage for services or a staged workspace for edits you want to review.

In 0.5.0 you can check Dockerfile and Compose inputs before launch, delegate commands from Codex to an offline VM and inspect writeback history. Retest the updated project after accepting changes. `apply` does not run tests.

[Watch the 40-second release film](media-kit.md#v050-film) · [What changed](#v050-highlights) · [Try it without a model account](#v050-demo)

### Before upgrading {#v050-upgrade}

Finish active work with the original executable. Review pending changes and resolve uncertain writes before replacing it. Preserve the old binaries, records, image store and any logs you need. Keep `pvisor`, `pvisor-agent` and `pvisor-replay` from the same Unix distribution together.

| If you use… | Change and action |
| --- | --- |
| Bare commands | On Linux x86_64/KVM, `pvisor -- COMMAND` now uses [the host root in a VM](../reference/cli.md#bare-commands). The guest can read accessible host files, including credentials. For an isolated image choose `pvisor run IMAGE`. For a configured task use `pvisor run --config FILE`. `spawn` remains a legacy entry. |
| Native OCI task configs | `run.executor = "container"` and `[container]` are rejected. [Move to an image container or a VM task](../guides/executors/container.md). Deleting the executor setting alone can switch to direct host writes. |
| Automation | Replace `vm-check` with `pvisor doctor --json`. Use `pvisor --capabilities` to check CLI syntax. For unattended discard, supply `--reviewed` with the ID from the reviewed inventory. Recheck remaining files after a partial apply. [CI approval](../guides/ci.md#approve-result) |
| Image stores and logs | The local pool uses [Image Pack V1](../reference/shared-image-cache.md). Unsupported handles and unindexed image logs are not migrated. Recreate affected containers after preserving their data. If reverting, pair the old binary with its old store. |
| Daemon deployments | Replace `pvisor-daemon serve` with [`pvisor daemon start`](../guides/daemon/index.md#install) and explicit service flags. Pull or build images locally, then authorize them with `--sandbox-image` instead of `--images-dir`. Drain old assignments first. The daemon is single-node; distributed claims and the separate `pvisor_daemon` library are retired. |
| Embedded integrations and traces | Use [Session and Execution](../design/execution-model.md) instead of the previous Run and AgentCtl interfaces. Check [record versions](../design/records-and-versions.md) rather than assuming automatic migration. Gateway routing no longer records conversations. Use the agent's own trajectory for [replay](../guides/replay.md); rerunning tools can repeat external effects. |

### Try it without a model account {#v050-demo}

On Linux x86_64 with KVM or Apple Silicon macOS with Hypervisor.framework, [check the installed CLI](../start/installation.md#verify-installation). The host needs access to Docker Hub for the first Alpine pull.

```bash
pvisor --version
pvisor doctor --check-vm && pvisor onboard --demo
```

The demo previews a staged write, checks the result in a temporary project and cleans up. To review and apply changes yourself, try a [Linux staged bind](../start/first-run.md#docker-stage) or a [Mac VM workspace](../start/first-run.md#macos-stage).

### What's different in daily use {#v050-highlights}

- **Compatibility.** Check build inputs with `pvisor build --check .` and experimental Compose requirements with `pvisor compose config -q --check-runtime`. The latter cannot prove that images are available or services will be healthy. Follow foreground services, use file-backed secrets and filter logs by time. See the [supported Compose subset](../reference/cli.md#compose); there is no Docker Engine API.
- **Isolation.** Image containers use separate guest kernels. Linux `run @host` stages local edits offline on the host kernel. A writable bind still changes the host immediately. Choose [the execution and acceptance boundaries](../security/index.md#boundaries) independently.
- **Control.** Use `review --files` for the complete inventory and `review --history` for writeback batches. If an acknowledgement is lost, [check the original batch](../guides/review-apply.md#handoff) before retrying. Discarding the rest cannot undo accepted files or external requests.
- **Efficiency.** Eligible Linux x86_64 image runs can prefer the experimental Rust guest (RNGK). Eligible RNGK stages pin the imported baseline and journal writes privately. Pause host edits during import. Use `PVISOR_STAGE_BACKEND=native` for live lower reads or `PVISOR_GUEST_KERNEL=linux` for Linux. See [backend selection](../design/architecture.md#backend-selection) and [page sharing trade-offs](../concepts/resource-optimization.md).

### Coming from an alpha build? {#v050-codex}

For staged work, replace the former top-level `pvisor codex` with **`pvisor agent delegate codex`**. This needs Node.js 22.19+ and a signed-in host Codex CLI. Only delegated commands run in the offline VM. Interactive delegation offers checks in a fresh VM **after** writeback. [Native `pvisor agent codex`](../guides/agents/codex.md#native-codex) runs the client in a VM with **direct write access** to the project. [Choose the right workflow](../guides/agents/codex.md#codex-vm).

## pVisor 0.5.0a3 {#v050a3}

This alpha previews the container-first CLI, Image Pack V1, the embedded
experimental Rust native guest kernel (RNGK) and expanded agent workflows.
The [archived GitHub release](https://github.com/DeepLinkNext/pVisor/releases/tag/v0.5.0a3) contains native archives, wheels and checksums. CLI binaries report the SemVer form
`0.5.0-alpha.3`; package metadata and installers use the canonical PEP 440 form
`0.5.0a3`. Homebrew remains on stable releases.
[Release process](releasing.md) · [Platform support](../reference/platforms.md)

| Workflow | What you can do |
| --- | --- |
| Containers | Use `pvisor run IMAGE` and a wider Docker-compatible command subset; each image container has its own VM and no Docker daemon. Experimental `pvisor compose` remains available. [CLI reference](../reference/cli.md#container-commands) |
| Host tools and staged changes | On Linux, `pvisor run @host COMMAND` stages workspace changes with the host kernel, while `pvisor run @root COMMAND` runs host tools in a VM with staged writes. On Linux x86_64/KVM, bare `pvisor -- COMMAND` selects `run @root`. [Run host tools](../reference/cli.md#run-host-tools) |
| Images | The local store uses Image Pack V1. Publish lazy packs to `file://`, S3 or GCS with `pvisor push`, serve them from a static HTTPS mirror, and inspect, verify or clean pools with `pvisor image df`, `verify`, `prune` and `prune-staging`. [Shared image cache](../reference/shared-image-cache.md) |
| Guest kernel | Builds embed an experimental Rust native guest kernel (RNGK) for x86_64 and aarch64. Select it with `PVISOR_GUEST_KERNEL=rust-native`; Linux firmware remains the default. [RNGK comparison](../lab-notes/guest-kernels.md) |
| Agent workflows | `pvisor doctor` replaces `vm-check`; `pvisor onboard` prepares a project, and `pvisor codex` / `pvisor agent codex` add native Codex sessions. Staged review, interactive apply and guarded drop bind decisions to the reviewed changes and report recovery evidence. [Codex guide](../guides/agents/codex.md) · [Review and apply](../guides/review-apply.md) |
| Memory and lifecycle | The Linux/KVM runtime adds userspace page deduplication and extends CoW fork and offload/resume handling; the Rust guest adds root WAL, live fork and memory reclamation work. [VM lifecycle](../guides/infrastructure/lifecycle.md) |
| Services and replay | The Linux/KVM daemon runs authorized local images through the native guest engine. The containerd shim adds CRI stats, VM cgroup and pod network namespace support, and Agent replay compares Docker, Linux firmware and RNGK trajectories. [Daemon](../guides/daemon/index.md) · [Replay](../guides/replay.md) |

Breaking changes:

- `pvisor spawn` is a legacy entry point; new workloads should use `run` or
  `container run`.
- On Linux x86_64/KVM, `pvisor -- COMMAND` now maps to `run @root`; use
  explicit `spawn` for the previous native task behavior.
- `pvisor vm-check` is retired; use `pvisor doctor --json` and read its `vm`
  report.
- The daemon accepts images prepared locally with `pvisor pull` and authorized
  with `--sandbox-image`; automatic registry pulls and old template catalogs
  are removed.

See the [0.4.0 release notes](#v040) for the previous stable release.

## pVisor 0.4.0 {#v040}

Use `pvisor run` to run a container in its own VM or `pvisor spawn` to run a
task Session and review staged changes. Linux x86_64 and Apple Silicon macOS
have stable wheels and native archives. The experimental Windows x86_64 WHP
container profile is available from source. [Platform requirements](../reference/platforms.md) · [Install pVisor](../start/installation.md)

| Workflow | What you can do |
| --- | --- |
| Containers and Compose | On Unix, manage container-profile Sessions with Docker-style commands. Use experimental, daemonless `pvisor compose` for project startup, dependency checks and cleanup. [Compose](../reference/cli.md#compose) |
| Image distribution | Authenticate OCI pulls to a registry's Bearer token endpoint. Publish lazy images with `pvisor push` and import a pinned source with `pvisor image pull --from`. [Image backends](../reference/shared-image-cache.md) |
| Agent tasks | Monitor tasks from DSH and attach a terminal to eligible running Linux Host Sessions. The adapters prefer VM in `auto` mode and report the selected executor. [Agent plugins](../guides/agents/plugins.md) |
| VM reuse and reclamation | Fork eligible Linux/KVM containers on the same host with copy-on-write RAM. Enable offload/resume for fork children or enroll ordinary container VMs in the Linux pressure service with caller-managed wait boundaries. [VM lifecycle](../guides/infrastructure/lifecycle.md#container-memory) |
| containerd | Set node defaults for VM egress and optionally relay eligible guest TCP listeners within the pod network namespace. [Shim integration](../guides/infrastructure/integration.md#containerd) |
| File results | Apply returns failure and recovery evidence. Workspace snapshots exclude leased sibling stages. [Review and apply](../guides/review-apply.md) |

Replay collects resource samples separately from trajectory scheduling.
The release gate checks the acceptance receipt against the wheel and source
commit. See the [release process](releasing.md) and [feature tests](testing.md).
