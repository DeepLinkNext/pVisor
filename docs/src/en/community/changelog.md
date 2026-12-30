# Release notes

## pVisor 0.5.0a1 {#v050a1}

This alpha previews the container-first CLI, Image Pack V1, the embedded
experimental Rust native guest kernel (RNGK) and expanded agent workflows.
Install it with `python -m pip install --pre pvisor-sandbox==0.5.0a1` or
`sh scripts/install.sh --version 0.5.0a1`. CLI binaries report the SemVer form
`0.5.0-alpha.1`; package metadata and installers use the canonical PEP 440 form
`0.5.0a1`. Homebrew remains on stable releases.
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
