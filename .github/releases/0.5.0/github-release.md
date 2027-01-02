**Beyond Containers. Built for Agents.** · [中文发布说明](https://deeplinknext.github.io/pVisor/zh/community/changelog/#v050)

**pVisor 0.5.0 is a container runtime for the agent era.**

An image can tell you how to start a program. An agent decides what to run next as it works. With pVisor, you can keep your OCI images, give each image container its own VM and decide which changes reach your project when you use a staged workspace.

This release adds Dockerfile and Compose preflight checks, staged delegation from Codex and a history of writeback batches. Published Image Packs let a new worker fetch image data as it reads it.

**Upgrading from 0.4.0?** [Read the migration notes first](https://deeplinknext.github.io/pVisor/community/changelog/#v050-upgrade). Finish active tasks with their original binaries and preserve your old image store. On Linux x86_64/KVM, `pvisor -- COMMAND` now uses `@root`, which exposes readable host files to a VM. Use `pvisor run IMAGE` for an image. Native `executor = "container"` configurations are no longer accepted.

### Try it without a model account

Use the matching archive below for Linux x86_64 with KVM or Apple Silicon macOS with Hypervisor.framework. Verify it against `SHA256SUMS`, extract it and keep the `bin` directory together on your `PATH`. The host needs Docker Hub for the first pull.

```sh
pvisor --version
pvisor doctor --check-vm && pvisor onboard --demo
```

The demo confirms a staged write in a temporary project. Try the workflow on [Linux](https://deeplinknext.github.io/pVisor/start/first-run/#docker-stage) or [Mac](https://deeplinknext.github.io/pVisor/start/first-run/#macos-stage), or [delegate a failing test to Codex](https://deeplinknext.github.io/pVisor/guides/agents/codex/#codex-vm).

### What changed

- **Containers:** check build inputs and experimental Compose runtime requirements before starting services. Follow logs in the foreground and filter captured output by time. See the [supported Docker CLI subset](https://deeplinknext.github.io/pVisor/reference/cli/#container-commands); there is no Docker Engine API.
- **Review:** use `pvisor review NAME --files` for pending paths and `pvisor review NAME --history` for writeback batches. Discarding pending edits cannot reverse earlier writes or network calls.
- **Codex:** `pvisor agent delegate codex` stages delegated commands in an offline VM using a signed-in host Codex and Node.js 22.19+. `pvisor agent codex` runs the client inside a VM and **writes directly to your project**.
- **Storage:** eligible Linux x86_64 image containers can use the experimental Rust guest and a private workspace write-ahead log. Use `PVISOR_GUEST_KERNEL=linux` to select Linux explicitly.

Thanks to everyone who contributed code, examples, tests and reports. If an existing Docker workflow behaves differently, [share a minimal reproduction](https://github.com/DeepLinkNext/pVisor/issues/new/choose) with the image, host and first differing result.

[Full release notes](https://deeplinknext.github.io/pVisor/community/changelog/#v050) · [Changes since 0.4.0](https://github.com/DeepLinkNext/pVisor/compare/v0.4.0...v0.5.0) · [Discussions](https://github.com/DeepLinkNext/pVisor/discussions)
