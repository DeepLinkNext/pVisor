# pVisor：验证 Agent 工具的访问与写入边界

用 `pvisor run IMAGE` 启动的镜像容器在独立 VM 内执行。先试[镜像容器与暂存挂载](../../docs/src/zh/start/first-run.md)，或从[云端执行节点指南](../../docs/src/zh/guides/infrastructure/index.md)了解并行工作负载。下面四个实验只验证各自的机制，不代表 VM 隔离或容量测试。

这组示例依次展示 pVisor 的事务工作区、changeset、显式网络代理和 Gateway。每个
`run.sh` 只保留场景准备、pVisor 命令和产物展示；`mise run examples` 中的场景配方
调用同一个 `run.sh`，再核对 lower/upper、Run Bundle 和日志。Gateway 示例还会检查
两轮请求与回复，并确认没有生成 `.capture/`。
这里不拥有隔离后端或 Gateway 实现。

| 示例 | 可复现结论 |
|---|---|
| [01-filesystem-isolation](01-filesystem-isolation) | Agent 写入 upper，lower 在 apply 前保持不变 |
| [02-changeset-management](02-changeset-management) | changeset 可 review，并可分别 apply 或 drop |
| [03-network-isolation](03-network-isolation) | 选择性拒绝规则会拦截经过代理的请求，但不会阻止直连同一目标 |
| [04-gateway-llm-control](04-gateway-llm-control) | Gateway 路由两次 OpenAI-compatible 调用，不保留对话 |

Host 暂存示例仅支持 Linux，需要 FUSE3。这里的“轻量级隔离”特指
事务工作区和示例中 cooperative public proxy 所覆盖的数据面；直接 socket 可绕过
该代理。Host executor 的完整文件系统与 deny-all 网络边界因平台而异，以 Run Bundle
和 pVisor 隔离文档为准。

## Run

```bash
mise run examples
mise run examples -- 01-filesystem-isolation 02-changeset-management  # 01/02，需要 FUSE
mise run examples -- 03-network-isolation 04-gateway-llm-control    # 03/04，普通 CI runner
mise run examples -- 03-network-isolation
```

`mise run examples` 统一构建、运行并验证场景，也可直接运行各场景的 `run.sh` 演示；
通过 `WORK_ROOT` 把临时产物放到指定目录。

## Links

- [Reproducible examples](../../docs/src/zh/community/examples.md)
- [pVisor get started](../../docs/src/zh/start/first-run.md)
- [Isolation architecture](../../docs/src/zh/design/isolation.md)

## 工具执行接入示例

[09-codex](09-codex) 使用已登录的 Codex CLI 和当前源码的 MCP 插件，修复一个小型 Python 项目，在 VM 中运行测试，再选择写回。会使用模型额度，独立运行。

[07-vm-task](07-vm-task) 以调用脚本和 CLI 适配函数执行 `qutebrowser-667` SWE 工具片段，
自动准备任务镜像、应用候选补丁，并收集两次原始工具调用的反馈与执行记录。需要安装 pVisor、Linux/KVM 及节点权限；
真实框架集成待补充。不需要源码编译。独立运行，不加入 `mise run examples` 场景集合。

## 真实应用 Compose 部署

[08-compose-apps](08-compose-apps) 用公开的 WordPress/MariaDB、
Gitea/PostgreSQL、Nginx/Grafana、Nextcloud、MinIO、SeaweedFS、Celery/Flower、
CouchDB、RabbitMQ 和 Prometheus/Grafana 镜像执行 HTTP/API、WebDAV、S3、
后台队列、文档/消息/指标与持久化验收。
原始 Awesome Compose 项目另有[隔离部署验收](08-compose-apps/README.md#部署原始-awesome-compose-项目)，
按应用响应和清理结果计分，不混入配置预检或改编部署。
需要 Linux/KVM、CLI/固件和镜像仓库网络；独立运行，不加入默认示例集合。

## 真实 Agent 轨迹回放

[Terminal-Bench 轨迹回放](../terminal_bench/replay/) 在同一 Linux/KVM 来宾终端中回放
每条 Terminal-Bench 轨迹的全部工具调用，不调用模型。每日回归将指定榜单提交的全部
445 条轨迹哈希分成十片，并用上游测试验收 `regex-log` 参考用例。失败时自动登记 issue，
不阻塞 PR CI。
