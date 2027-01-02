---
description: Install pVisor on Linux or Apple Silicon macOS and run an Alpine container in its own VM.
---

# Run your first container {#container-quickstart}

Run Alpine in its own VM and see `hello` in your terminal. You don't need
a Docker daemon, a model account or an API key.

## Before you start {#prerequisites}

- **Linux x86_64:** `uname -sm` prints `Linux x86_64`. Check access with
  `test -r /dev/kvm && test -w /dev/kvm && echo 'KVM accessible'`.
  If nothing prints, stop and [check KVM access](installation.md#docker-prerequisites).
  Inside another VM you also need nested virtualization.
- **Apple Silicon Mac:** `uname -sm` prints `Darwin arm64` and
  `sysctl -n kern.hv_support` prints `1`.
- **Tools:** `sh`, `curl`, `tar`, `sha256sum` or `shasum`, and `flock` or Perl
  for installation locking. For alternatives, see [installation](installation.md#install-cli).
- **Network access:** The installer downloads from GitHub, and the first run
  pulls `alpine:3.20` from Docker Hub. Allow room for the image cache.

## 1. Install the stable CLI {#install-cli}

Run the following in a terminal as your regular user. It executes the
[project installer](https://github.com/DeepLinkNext/pVisor/blob/main/scripts/install.sh).
To inspect the script first, omit `| sh`.

```sh
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install.sh | sh
```

Wait for `Installed pVisor` followed by the version and directory. If the
message is missing, stop and check GitHub access before running another command.

## 2. Verify the installed CLI {#check-vm}

Select the stable CLI for this terminal. Repeat this step in a new terminal;
the installer leaves your shell startup files alone.

```sh
export PATH="$HOME/.local/share/pvisor/cli/current/bin:$PATH"
command -v pvisor
pvisor --version
```

Expect a path ending in `cli/current/bin/pvisor`, then the version you installed.
If either differs, [check the installation path](installation.md#shell-installer)
before continuing. This example does not require `doctor`.

## 3. Run Alpine and see `hello` {#run-container}

```sh
pvisor run --rm --network none alpine:3.20 echo hello
```

After any image download messages, expect:

```text
hello
```

That line came from the container. `--rm` removes the container after it exits;
the downloaded image remains cached. The host pulls the image before the guest
starts with networking disabled.

If the pull fails, check Docker Hub access and disk space. If you see
`Pull complete` followed by `VM failed to start`, check [virtualization permissions](installation.md#docker-prerequisites)
in this terminal, then see [VM troubleshooting](../guides/executors/vm.md).

## Next steps {#next-steps}

`hello` verifies guest boot. It does not test your application's mounts, network or performance.

- **Keep using the stable CLI:** [Run two commands in the same VM](first-run.md#docker-exec).
- **Bring your own image:** check [supported flags](../reference/cli.md#container-commands) and [what the guest can access](../security/executor-boundaries.md).
- **Review edits:** try the <a href="../#staged-task-demo">browser simulation</a>. For the full local walkthrough, [check the CLI options](installation.md#verify-installation) first. Stable `0.4.0` lacks `review --files` and `drop -i`.
