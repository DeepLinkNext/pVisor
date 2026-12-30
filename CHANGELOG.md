# Changelog

## 0.5.0a1

Pre-release preview of the container-first CLI, Image Pack V1, the embedded
experimental Rust native guest kernel and expanded agent workflows. Install with
`python -m pip install --pre pvisor-sandbox==0.5.0a1`.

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

See the [0.5.0a1 release notes](docs/src/en/community/changelog.md#v050a1).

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
