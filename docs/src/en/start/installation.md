---
description: Install the pVisor CLI on Linux or Apple Silicon macOS and check VM support for image containers.
---

# Installation

For a first install, [run Alpine with the stable CLI](container-quickstart.md).
Use this guide to choose an installation method, check your host or switch builds.
Release packages support Linux x86_64 and Apple Silicon macOS.

Windows x86_64 users can build the experimental WHP container CLI from source. See the [Windows profile](../reference/platforms.md#windows-startup) for firmware and host prerequisites.

<a id="1-install-the-tools"></a>

## 1. Install the CLI {#install-cli}

Choose **one** method. The command is `pvisor` regardless of how you install it.

| If you need… | Use |
| --- | --- |
| A stable CLI without Python | [Shell installer](#shell-installer) or [Homebrew / native archive](#native-downloads) |
| An isolated Python installation | [pip in a virtual environment](#pip-install) |
| A feature missing from your release | [Nightly or a source build](#nightly-source), then [check the required options](#verify-installation) |

### Install with pip {#pip-install}

The `pvisor-sandbox` wheel installs the released CLI, not your checkout. Check Python first:

```bash
python3 --version
```

Expect 3.10 or newer. Create a dedicated virtual environment and install:

```bash
python3 -m venv ~/.venvs/pvisor &&
source ~/.venvs/pvisor/bin/activate &&
python -m pip install pvisor-sandbox
```

The installed command is `pvisor`; the Python distribution is `pvisor-sandbox`. In a new terminal, run `source ~/.venvs/pvisor/bin/activate` before using the CLI. If `venv` is unavailable, install your operating system's Python venv support first.

`command -v pvisor` should point to `$HOME/.venvs/pvisor/bin/pvisor` in this environment.

<a id="2-check-platform-prerequisites"></a>

## 2. Prepare your platform {#prepare-environment}

Follow only the section for your task. The container example does not need Host file staging.

### Container commands: VM support {#docker-prerequisites}

Install the [CLI](#install-cli) before running the VM probe below. On Linux x86_64, check architecture and your account's KVM access:

```bash
uname -m
test -r /dev/kvm && test -w /dev/kvm && echo 'KVM accessible'
```

Expect `x86_64` and `KVM accessible`. If the device is missing or inaccessible, ask the administrator to configure virtualization and account permissions. Virtualized servers also need nested virtualization. Namespace policy can affect Linux VMM restrictions; see the [VM guide](../guides/executors/vm.md) for startup permission failures.

On Apple Silicon macOS, `uname -m` should print `arm64`. Use a release package with the Hypervisor entitlement; source builds need signing as described in [VM platform setup](../guides/executors/vm.md). VM workspaces use virtio-fs directly.

**Released CLI:** test the installed package directly. The first pull needs
Docker Hub access and image-cache space. Expect `hello` from the guest.

```bash
pvisor run --rm --network none alpine:3.20 echo hello
```

**Current source build:** after [building the CLI](#nightly-source), use
`pvisor doctor --check-vm` before downloading an image. The probe creates
an empty VM and checks firmware discovery. Run Alpine above to verify boot.

If `/dev/kvm` is read-only or access is denied, check `id` and `ls -l /dev/kvm`
in the failing terminal. A sandbox can deny device writes or VM creation even
when the host account has access. Ask the administrator to check the device
and sandbox policy. For `unsafe owner executable ancestor`, verify the CLI
path and sandbox UID mapping rather than loosening system directory permissions.

### Agent tasks: Host file staging {#local-prerequisites}

Host staging requires Linux. [Check the CLI](#verify-installation) and use an
interactive terminal for the [offline demo](first-run.md#before-you-start).

#### Linux x86_64 {#linux-setup}

Check the architecture, FUSE device, and mount helper:

```bash
uname -m
test -r /dev/fuse && test -w /dev/fuse && echo 'FUSE accessible'
command -v fusermount3 || command -v fusermount
```

Expect `x86_64`, `FUSE accessible`, and a helper path from the final command. On Debian/Ubuntu, install `fuse3` if the helper is missing; use the equivalent package on other distributions. Ask the administrator to configure FUSE if the device is missing or inaccessible. Containers and managed servers must also allow device access and mounting.

Check basic user namespace availability:

```bash
unshare --user --map-root-user true
```

Success produces no output and exits 0. For `Operation not permitted`, `setgroups`, or `uid_map` errors, ask the administrator to check user namespace and AppArmor policies. This probe does not replace pVisor's actual startup checks; see the [Host executor](../guides/executors/host.md).

#### Apple Silicon macOS {#macos-setup}

Use a [VM workspace](first-run.md#macos-stage) to stage changes. Host staging is unsupported; no filesystem extension is needed. Ordinary host tasks write directly to the workspace. Removing `--safe` is not an equivalent replacement.

??? note "Optional: Linux VM tool execution setup"

    <a id="4-enable-vm-or-oci-execution-when-needed"></a>

    ### Execution infrastructure {#vm-and-oci}

    The [VM tool tutorial](infrastructure.md) runs on a Linux x86_64 node. In addition to the CLI, Python, Git, and Bash, check that your account can access KVM:

    ```bash
    test -r /dev/kvm && test -w /dev/kvm && echo 'KVM accessible'
    ```

    Expect `KVM accessible`. If absent, ask the administrator to check the device and account permissions. Virtualized servers also need nested virtualization. The example requires user namespaces too; KVM access alone does not establish readiness.

    Initial task-image preparation needs access to Docker Hub and enough disk space to cache the image. The image includes Python, test tools, and project code; it does not inherit the Host virtual environment. No Docker Daemon is needed. For offline rootfs preparation, see the [VM guide](../guides/executors/vm.md#prepare-a-rootfs).

    These checks apply to the Linux VM tutorial. For VM support and prerequisites on other platforms, see the [VM executor](../guides/executors/vm.md).

## 3. Check the installation {#verify-installation}

If the stable CLI printed `hello`, the VM booted. Stable `0.4.0` supports
Linux `:stage` binds and `review --diff`, but lacks `doctor`, `review --files`,
`drop -i` and `run --workspace-stage`. The full staging walkthrough needs a newer build.
On a current source build, run `pvisor doctor` and check the row for your task.

| Goal | Next step |
| --- | --- |
| Run an image | Check VM creation and firmware. After the empty VM check, run Alpine as shown. Seeing `hello` confirms the guest booted. |
| Review edits on an Apple Silicon Mac | After `hello`, use the [VM workspace example](first-run.md#macos-stage). You can skip Linux Host checks and FUSE. |
| Review edits in a Linux container | Once the guest boots, follow the [staged bind example](first-run.md#docker-stage) with `:stage` and omit `--rm`. |
| Stage writes from local tools | Linux only. Look for `Host checks passed` before [trying a local script](first-run.md#agent-style). No VM firmware is needed. |

Before using the source tutorials, check the build and its options.

```bash
command -v pvisor
pvisor --version
pvisor run --help
pvisor review --help
pvisor apply --help
pvisor drop --help
pvisor rm --help
```

Check the path first. For the pip commands above, expect
`$HOME/.venvs/pvisor/bin/pvisor`. If another CLI appears, reactivate the
environment or put the intended `bin` directory first in `PATH` and recheck.
Release and development binaries can print the same version.

For interactive review, look for `review --diff`, `review --files`, `apply --interactive --path` and `drop --interactive`. The Mac demo also needs `run --workspace-stage`. The Linux image demo needs `-v HOST:GUEST:stage`. Only the local tools demo requires `run @host`.

[Separate approval](first-run.md#automation) also needs `apply --reviewed`, `apply --approved` and `drop --reviewed`. The CI guide uses `apply --require-changes`. Combined foreground cleanup requires `rm --interactive`.

Check every channel, including nightly. If a required option is missing, [build a revision that
includes it](#nightly-source) and recheck, or use the image example.
Do not substitute bare `pvisor -- COMMAND`: older builds can write directly
on the host, while newer builds may start a VM.

| Problem | Action |
| --- | --- |
| `pvisor` is missing | Reactivate the virtual environment; native-package users should add the package's `bin` to `PATH`. |
| pip reports a system-managed Python environment | Install in the virtual environment above. |
| No package matches the platform | Check Python version and system architecture; see the [platform matrix](../reference/platforms.md). |
| An image downloads but the VM fails to start | Check [KVM or Hypervisor.framework](#docker-prerequisites) in the terminal running the command. |
| A Linux `@host` task fails to start | Check [FUSE and user namespaces](#local-prerequisites). On macOS use a [VM workspace](first-run.md#macos-stage). |

## 4. Complete your first task {#next-steps}

- Host staging ready: [review two candidate files offline and keep one](first-run.md#agent-style).
- VM ready: [run a container and clean it up](first-run.md#docker-style).
- Calling a VM from Python: [run a tool and collect its results](infrastructure.md).

<a id="other-installation-methods"></a>

## Other installation and maintenance options {#installation-options}

### Upgrade and uninstall {#upgrade-and-uninstall}

To **upgrade** the wheel, activate the Python environment you installed it in:

```bash
python -m pip install --upgrade pvisor-sandbox
```

Check `pvisor --version`. To **uninstall** the wheel instead, confirm the
environment with `python -m pip show pvisor-sandbox` before removing it:

```bash
python -m pip uninstall pvisor-sandbox
```

Uninstalling leaves task state and user caches in place.

### Install with `sh` {#shell-installer}

On Linux x86_64 or Apple Silicon macOS, use `sh`, `curl`, `tar` and either
`sha256sum` or `shasum`. Keep `flock` or Perl available for installation locking.
Both commands run the installer from the project
repository. It downloads the native archive for the chosen channel from
GitHub Releases and checks its SHA-256 before installing. It does not need
Python, Cargo or `sudo`. To review the script first, download it without
the pipe and run it separately.

Install the latest stable release:

```sh
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install.sh | sh
```

After `Installed pVisor`, use the stable CLI in this terminal:

```sh
export PATH="$HOME/.local/share/pvisor/cli/current/bin:$PATH"
command -v pvisor
pvisor --version
```

The path should end in `cli/current/bin/pvisor`. For a **nightly** build
from `main`, use this installer instead:

```sh
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install.sh | sh -s -- --nightly
```

Check the nightly binary without switching the active CLI:

```sh
"$HOME/.local/share/pvisor/cli-nightly/current/bin/pvisor" --version
```

Nightly versions include the suffix `+g<run-number>.<commit>`. To switch this
terminal to nightly, use `cli-nightly/current/bin` instead of `cli/current/bin`
in the `export` above. The installer does not edit shell startup files or start services.

Rerun a channel's command to upgrade it. Pass `--version 0.4.0` to `sh -s --`
to pin or roll back stable. Nightly always installs from the rolling nightly
release. Each install switches the complete CLI and companion set and
keeps previously installed versions. Use `--install-dir /absolute/path`
to choose another private install directory. To uninstall, remove only
the selected install directory and its `PATH` entry; task state and
user caches stay in place.

<a id="homebrew-and-native-downloads"></a>

### Homebrew and native downloads {#native-downloads}

Install from the [project Homebrew tap](https://github.com/DeepLink-org/Formula):

```bash
brew tap DeepLink-org/formula https://github.com/DeepLink-org/Formula.git &&
brew install DeepLink-org/formula/pvisor
```

The explicit repository URL is required because the tap is named `Formula`, rather than `homebrew-formula`. The tap contains package metadata; binaries come from GitHub Releases. Update with `brew update` and `brew upgrade DeepLink-org/formula/pvisor`.

To install without Python, download the native archive for your platform and `SHA256SUMS` from [GitHub Releases](https://github.com/DeepLinkNext/pVisor/releases). Compare the archive digest from `sha256sum` (Linux) or `shasum -a 256` (macOS) with its entry in `SHA256SUMS`. After it matches, extract the archive, add its `bin` directory to `PATH`, and keep its files together. Replace the complete directory when upgrading.

See the [release guide](../community/releasing.md#one-time-setup) for Homebrew tap publication requirements and configuration.

Task startup requires the executable and its ancestor directories to be owned by
you or root and not writable by other users; root-owned sticky directories such
as `/tmp` are allowed. Homebrew may create its Cellar with group write permission.
If startup reports `unsafe owner executable ancestor`, inspect the named directory.
For a single-owner Homebrew installation whose Cellar is group-writable, remove
write permission for group and other users before testing:

```bash
chmod go-w "$(brew --cellar)"
brew test DeepLink-org/formula/pvisor
```

This changes that directory's permissions, without recursing into installed
packages. For a shared Homebrew installation that needs group write access,
install the wheel or native archive under your own protected directory instead.

<a id="3-install-from-source-when-needed"></a>

<a id="3-nightly-and-source-builds"></a>

### Nightly and source builds {#nightly-source}

Use the [shell installer](#shell-installer) for native Nightly installation.
To install the nightly wheel instead, run this inside an activated Python environment:

```bash
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install-wheel-nightly.sh | bash
```

The installer checks the downloaded wheel against `SHA256SUMS` from the same
release before passing the local file to pip. If verification fails, it stops
without changing the Python environment.

For the staged demo, choose a source revision with the required options.
Follow the [development instructions](../community/development.md) to prepare the
toolchain. From the repository root with the default target directory:

```bash
mise run build &&
export PATH="$PWD/target/debug:$PATH" &&
command -v pvisor
```

After a successful build, expect the path to end in `target/debug/pvisor`.
Repeat the [capability checks](#verify-installation) in this shell before
changing to a fresh project directory.

### Single-node Daemon {#daemon}

Release packages include `pvisor daemon`. For OpenSandbox/E2B SDK access, follow the [Daemon guide](../guides/daemon/index.md) to prepare a Linux/KVM node and delegated cgroup v2, and check support for your chosen APIs. Both quick-start examples use the CLI and require no running Daemon.
