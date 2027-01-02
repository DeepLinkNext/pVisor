# pVisor

**Beyond Containers. Built for Agents.**

An agent-friendly sandbox and container runtime with Docker compatibility, VM isolation, and reviewable execution.

Use your existing OCI images without a Docker daemon. Each image container
runs in a separate VM. The CLI supports a [subset of Docker commands](https://deeplinknext.github.io/pVisor/reference/cli/#container-commands)
and experimental Compose workflows, not the Docker Engine API.

## Run your first container

The `pvisor-sandbox` wheel installs the native `pvisor` CLI. Use Python 3.10+
in a virtual environment on **Linux x86_64 with KVM** or **Apple Silicon macOS
with Hypervisor.framework**. Check [platform requirements](https://deeplinknext.github.io/pVisor/start/installation/#docker-prerequisites)
if you are running inside another VM.

```bash
python -m pip install pvisor-sandbox
pvisor --version
pvisor run --rm --network none alpine:3.20 echo hello
```

Expect `hello`. The host needs access to Docker Hub for the first pull.
The guest runs offline. No model account is required.

## Decide which edits to keep

An ordinary writable bind changes your project immediately. With staging,
the tool sees its own edits while you decide which files to accept. Dropping
the remaining edits cannot undo accepted files or external API calls.

The documentation also covers development builds. [Check the commands in
your installed version](https://deeplinknext.github.io/pVisor/start/installation/#verify-installation)
before trying the [staged workspace walkthrough](https://deeplinknext.github.io/pVisor/start/first-run/).
For a version-independent preview, see the [browser simulation](https://deeplinknext.github.io/pVisor/#staged-task-demo).

[Source](https://github.com/DeepLinkNext/pVisor) · [Releases](https://github.com/DeepLinkNext/pVisor/releases) · [中文文档](https://deeplinknext.github.io/pVisor/zh/) · [Third-party notices](https://github.com/DeepLinkNext/pVisor/blob/main/NOTICE)
