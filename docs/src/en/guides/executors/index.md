# Choose an executor

`pvisor run IMAGE` starts a container in its own Linux VM. On Linux, `run @host` uses the host kernel and stages workspace changes. `run @root` uses host tools inside a VM on Linux x86_64 with KVM. `spawn` retains advanced Session configuration and defaults to direct Host execution. Its `--executor container` option forwards execution to an external OCI runtime on the Linux host kernel.

| Executor | Environment | Prerequisites | Guide |
| --- | --- | --- | --- |
| `host` (default for `spawn`) | Host kernel and installed tools | `run @host` and Host staging require Linux FUSE | [host](host.md) |
| `container` | OCI image userspace on the Linux host kernel | A native OCI runtime (`crun` or `runc`) and a matching Linux pVisor binary | [container](container.md) |
| `vm` | Linux guest kernel provided by libkrun | Linux KVM or Apple Silicon HVF, plus a Linux rootfs matching the host architecture | [VM](vm.md) |

The command must be installed in the chosen environment; for a container or VM, install the required agent in its image.

## Choosing

- To review file changes using local Linux tools, use `run @host`.
- For a mandatory network boundary, choose VM (`--overlaynet auto`), or host with `--overlaynet-deny-all`.
- For fixed Linux userspace, choose container or VM with an OCI image.
- For an independent kernel, choose VM.

Select an executor with `--executor`. `--safe` requires file and network isolation and refuses to start if it cannot enforce them. The container executor does not support `--safe`; see the [container executor guide](container.md) for staging and network configuration.

<a id="options-shared-by-every-executor"></a>

## Configuration and verification {#configuration-and-verification}

After choosing an executor, follow its guide in the table to prepare the environment. See [CLI filesystem parameters](../../reference/cli.md#文件系统参数) for mounts, path access, and staging; configure [file policies](../policies/files.md) to restrict specific files.

After execution, use `pvisor status --review` to check the controls actually installed and warnings in the Run Bundle. See [Executor boundaries](../../security/executor-boundaries.md) for isolation scope and platform limits.
