# Changelog

## 0.5.0 (unreleased)

**Review before upgrading from 0.4.0.** Bare commands, native OCI tasks,
daemon startup and approval in scripts have changed. Finish active work with
the version that started it and preserve the old image store before switching.
[Upgrade notes in English](https://deeplinknext.github.io/pVisor/community/changelog/#v050)
· [中文升级说明](https://deeplinknext.github.io/pVisor/zh/community/changelog/#v050)

### Breaking changes

- On Linux x86_64/KVM, `pvisor -- COMMAND` selects `run @root`. The guest can
  read accessible host files. Use `pvisor run IMAGE` for an image or explicit
  `pvisor run --config FILE` for a configured task. `spawn` remains a legacy entry.
- Native `run.executor = "container"` and `[container]` are rejected. Use a
  VM-backed image or an explicit VM task. Simply removing the executor can
  select direct host writes. Replace `vm-check` with `pvisor doctor --json`.
- Use `pvisor daemon start` instead of the standalone daemon's `serve`.
  Prepare images locally and authorize them with `--sandbox-image`.
  The template catalog, distributed claims and `pvisor_daemon` library are retired.
- Unattended `drop` requires a reviewed ID. For staged Codex workflows from
  the preview builds, replace top-level `pvisor codex` with
  `pvisor agent delegate codex`. `pvisor agent codex` writes directly.
- The local image pool uses Image Pack V1. Legacy readers and automatic
  migration are not provided. Gateway routing no longer records conversations;
  use the agent's own trajectory for replay.

### Highlights

- Run `pvisor onboard --demo` in a disposable Alpine workspace without a model
  account. Inspect pending paths with `review --files`, bind approvals to a
  selection and reconcile interrupted writes with `review --history`.
- Check Dockerfile inputs with `build --check` and experimental Compose runtime
  requirements with `compose config -q --check-runtime`. Follow foreground
  services and filter indexed logs by time.
- Eligible Linux x86_64 image runs can prefer the experimental Rust guest
  (RNGK). Eligible staged workspaces use a pinned baseline and a private WAL.
  Linux remains available with `PVISOR_GUEST_KERNEL=linux`.

## 0.5.0a3

Pre-release preview of the container-first CLI, Image Pack V1, the embedded
experimental Rust native guest kernel and expanded agent workflows.
[Archived GitHub pre-release and checksums](https://github.com/DeepLinkNext/pVisor/releases/tag/v0.5.0a3).

- Make containers the primary CLI workflow with `pvisor run IMAGE`, an expanded
  Docker-compatible command subset, `run @host` and `run @root` targets, and bare
  `pvisor -- COMMAND` mapped to `run @root` on Linux x86_64/KVM. `pvisor spawn`
  remains as a legacy entry point; `pvisor vm-check` is retired in favor of
  `pvisor doctor --json`.
- Move the local image store to Image Pack V1 and publish lazy packs to file, S3
  and GCS sources or serve them from a static HTTPS mirror, with `image df`,
  `verify`, `prune` and `prune-staging` maintenance commands.
- Embed an experimental Rust native guest kernel (RNGK) for x86_64 and aarch64,
  selectable with `PVISOR_GUEST_KERNEL=rust-native`; Linux firmware remains the
  default.
- Add native Codex sessions, `pvisor onboard` and `pvisor doctor`. Bind staged
  apply/drop decisions to the reviewed changes and retain recovery evidence.
- Extend VM memory and lifecycle support with userspace page deduplication,
  CoW fork and offload/resume handling, plus Rust guest root WAL, live fork and
  memory reclamation work.
- Run the Linux/KVM daemon on authorized local images and the native guest
  engine; add containerd CRI stats, VM cgroup and pod network namespace support,
  and three-backend Agent replay comparisons.

See the [0.5.0a3 release notes](docs/src/en/community/changelog.md#v050a3).

## 0.4.0

- Unix container commands use the Session lifecycle. Experimental daemonless
  `pvisor compose` starts and manages multi-service projects.
- `pvisor push` publishes lazy images to S3 or an absolute local directory.
  `pvisor image pull --from` imports a pinned source. OCI pulls accept credentials
  for a registry's Bearer token endpoint.
- DSH provides a task monitor. Eligible running Linux Host Sessions support
  terminal attachment with `pvisor exec --session`. Agent adapters prefer VM
  execution in `auto` mode.
- Eligible Linux/KVM containers support same-host CoW branches and explicit
  offload/resume for enrolled children. The Linux pressure service offloads
  enrolled VMs at cooperative wait boundaries.
- The containerd shim supports node-wide VM network defaults and optional
  guest TCP exposure inside the pod network namespace.
- Linux x86_64 and macOS ARM64 have stable archives and wheels. Windows x86_64
  has an experimental source-built WHP container profile and native CI.
- Apply reports failure and recovery evidence. Workspace snapshots exclude
  leased sibling stages, and replay collects resource samples separately from
  trajectory scheduling.
- Rust consumers use the owning crate's `api` where declared. Contributors can
  validate behavior with feature-scoped Scrut cases and native regression runners.

See the [0.4.0 release notes](docs/src/en/community/changelog.md#v040).
