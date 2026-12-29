---
description: Install pVisor on Linux or Apple Silicon macOS and run an Alpine container in its own VM.
---

# Run your first container {#container-quickstart}

Start Alpine with `run --rm`. The container prints `hello` from its own VM,
then pVisor removes it on exit. You don't need a Docker daemon, a model account or an API key.

## Before you start {#prerequisites}

- **Linux x86_64:** `uname -sm` prints `Linux x86_64`. Check access with
  `test -r /dev/kvm && test -w /dev/kvm && echo 'KVM accessible'`.
  On a cloud VM, [check nested virtualization](installation.md#docker-prerequisites) if this prints nothing.
- **Apple Silicon Mac:** `uname -sm` prints `Darwin arm64` and
  `sysctl -n kern.hv_support` prints `1`.
- **Download tools:** `curl`, `tar` and either `sha256sum` or `shasum`. See
  [other installation methods](installation.md#installation-options) if one is missing.
- **Network access:** The installer downloads from GitHub, and the first run
  pulls `alpine:3.20` from Docker Hub. Allow room for the image cache.

## 1. Install the stable CLI {#install-cli}

This command runs the project's shell installer. To review it first, download
the script without piping it to `sh`.

```sh
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install.sh | sh
```

Expect an `Installed pVisor` line. The installer uses your home directory and
doesn't change your shell configuration.

No installation message? Check access to GitHub or see the
[installation options](installation.md#installation-options).

## 2. Check that pVisor can create a VM {#check-vm}

Already ran `hello`? Go straight to [choosing files to keep](first-run.md). If an older CLI reports an unknown `doctor` command, use the platform checks above and try the image. [Check your build](installation.md#verify-installation) before reviewing edits.

```sh
"$HOME/.local/share/pvisor/cli/current/bin/pvisor" doctor --json
```

Look for `vm.can_create_vm` set to `true` and `vm.firmware` set to `embedded`
or `bundled_unloaded`. The check creates an empty VM without booting a guest.

If either value differs, check the [VM prerequisites](installation.md#docker-prerequisites).

## 3. Run Alpine and see `hello` {#run-container}

```sh
"$HOME/.local/share/pvisor/cli/current/bin/pvisor" run --rm --network none alpine:3.20 echo hello
```

After any image download messages, expect:

```text
hello
```

That line came from the container. `--rm` removes the container after it exits;
the downloaded image remains cached. The host pulls the image before the guest
starts with networking disabled.

If the pull fails, check Docker Hub access and disk space. If the image pulls
but the VM fails to start, see [VM troubleshooting](../guides/executors/vm.md).

## Next steps {#next-steps}

Add the [installed CLI to `PATH`](installation.md#shell-installer) before using the shorter commands below.

Signed in to Codex? Use the current source checkout to [have Codex fix a test in a VM](../guides/agents/codex.md#codex-vm). Review the code and changelog and keep just the code.

To practice selecting files without a model account, reuse Alpine with a shell.

- [Apple Silicon Mac: choose files in a VM workspace](first-run.md#macos-stage)
- [Review agent edits with a staged mount on Linux](first-run.md#docker-stage).
- [Keep the VM running between commands](first-run.md#docker-exec).
- [Choose an image and memory strategy for parallel workers](../concepts/resource-optimization.md).
