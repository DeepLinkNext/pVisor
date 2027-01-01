<span id="choose-an-executor"></span>

# Choose where to run

`pvisor run` uses a VM unless you explicitly select `@host`. Choose where your tools come from and whether they should see host files. Failure to start a VM never triggers a retry on the host.

| Command | Tools and kernel | Workspace writes | Requirements |
| --- | --- | --- | --- |
| `pvisor run IMAGE` | Tools in the image, independent Linux kernel | No project mounted by default. On Linux use [`:stage`](../../reference/cli.md#container-staged-binds) for review. | [Platform and image support](../../reference/platforms.md) |
| `pvisor -- COMMAND` or `pvisor run @root COMMAND` | Local tools in a VM with an independent Linux kernel | Writes are staged. Default `apply` covers the project only. | [Linux x86_64/KVM](../../reference/cli.md#run-host-tools) |
| `pvisor run @host COMMAND` | Local tools on the host kernel | Workspace edits are staged. | [Linux with FUSE and user namespaces](host.md) |

## Choosing

Choose an image to limit which host directories are visible. `@root` reads the live host filesystem, including accessible credentials, even though guest networking is off by default. Use `pvisor run -it @root /bin/sh` for an interactive shell. To use local tools without a VM and deny egress, use `pvisor run --network none @host COMMAND`.

Native tasks default to direct host writes. Use `run --config vm.toml` for [custom VM settings](vm.md). Where supported, `--safe` refuses to start if required file or network controls cannot be installed. See [migrating native OCI tasks](container.md) for retired configurations.

<a id="options-shared-by-every-executor"></a>

## Configuration and verification {#configuration-and-verification}

See [CLI filesystem parameters](../../reference/cli.md#文件系统参数) for mounts, path access, and staging; configure [file policies](../policies/files.md) to restrict specific files.

After execution, use `pvisor review --details` to check the controls actually installed and warnings in the Run Bundle. See [Executor boundaries](../../security/executor-boundaries.md) for isolation scope and platform limits.
