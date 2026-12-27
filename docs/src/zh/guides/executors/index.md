# 选择执行环境

`pvisor run` 默认使用 VM，只有显式指定 `@host` 才使用宿主内核。根据工具来源和需要读取的宿主文件选择运行方式。VM 启动失败时不会回退到宿主执行。

| 命令 | 工具与内核 | 工作区写入 | 运行条件 |
| --- | --- | --- | --- |
| `pvisor run IMAGE` | 镜像内的工具，独立 Linux 内核 | 默认不挂载项目。Linux 上可用 [`:stage`](../../reference/cli.md#container-staged-binds) 暂存待审查的改动。 | [平台和镜像支持](../../reference/platforms.md) |
| `pvisor -- COMMAND` 或 `pvisor run @root COMMAND` | VM 中的本机工具，独立 Linux 内核 | 暂存写入，默认 `apply` 仅覆盖项目范围。 | [Linux x86_64/KVM](../../reference/cli.md#run-host-tools) |
| `pvisor run @host COMMAND` | 本机工具，宿主内核 | 自动暂存工作区改动。 | [支持 FUSE 和用户命名空间的 Linux](host.md) |

## 怎么选

要限制可见的宿主目录，优先选择镜像。`@root` 默认断网，但仍可读取实时宿主文件系统，包括可读凭据。需要交互式 Shell 时用 `pvisor run -it @root /bin/sh`。要在虚拟机外使用本机工具并禁止出站连接，用 `pvisor run --network none @host COMMAND`。

高级原生任务 `spawn` 默认在宿主上直写。用 `spawn --vm` [自定义 VM 配置](vm.md)，或用 `spawn --executor container` 通过 `runc` 或 `crun` 在宿主内核上运行[原生 OCI 容器](container.md)。原生 OCI 不支持 `--safe`。在支持的平台上，`--safe` 无法安装所需文件和网络控制时拒绝启动。

<a id="_3"></a>

## 配置与验证 {#configuration-and-verification}

挂载、路径访问与暂存参数见 [CLI 文件系统参数](../../reference/cli.md#文件系统参数)；需要限定具体文件时，按[文件策略](../policies/files.md)配置。

运行后查看 `pvisor status --review`，核对 Run Bundle 中实际安装的控制与警告。各执行器的隔离范围和平台限制见[执行器边界](../../security/executor-boundaries.md)。
