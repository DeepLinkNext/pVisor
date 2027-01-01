# 验证文件改动、网络访问和模型路由

需要 VM 示例时，先试[镜像容器](../start/container-quickstart.md)或[评测任务](../start/infrastructure.md)。
下列 [`examples/`](https://github.com/DeepLinkNext/pVisor/tree/main/examples) 脚本分别验证文件、网络和模型调用行为。每个 `run.sh` 管理自己的 `.work/` 目录，并报告保留的产物。

```bash
mise run examples
```

## pVisor

| 示例 | 说明 |
|---|---|
| `01-filesystem-isolation` | 事务性工作区隔离 |
| `02-changeset-management` | 审查、应用和丢弃 |
| `03-network-isolation` | 显式代理策略及其边界 |
| `04-gateway-llm-control` | 内嵌 Gateway 路由，不保存本地对话 |

需要 macOS 或 Linux、Cargo、Python 3，以及 `jq` 等常见 POSIX 工具。
文件系统示例需要 Linux FUSE3。`mise run examples -- 01-filesystem-isolation 02-changeset-management` 跑需要 FUSE 的 01/02；
`mise run examples -- 03-network-isolation 04-gateway-llm-control` 跑不需要 FUSE 的 03/04。

从 `pvisor/01-filesystem-isolation` 开始，再进入 changeset 管理。

任务说明见 [pVisor 指南](../guides/index.md)。示例验证产品路径；精确命令语法以
[CLI 参考](../reference/cli.md)为准。
