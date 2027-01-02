# 发布说明

## pVisor 0.5.0 {#v050}

**待发布。** 以下为相对 [0.4.0](#v040) 的变化。请在对应的 0.5.0 构建上使用下列命令。

**面向 Agent 时代的容器运行时。** 镜像打包了 Agent 可以使用的工具，Agent 则根据执行结果决定下一步运行什么。pVisor 让每个镜像容器在独立虚拟机中运行。服务可以使用持久卷，需要审阅的改动可以留在暂存工作区。

在 0.5.0 中，你可以在启动前检查 Dockerfile 和 Compose 配置，把 Codex 的命令委派给离线虚拟机，并按批次核对写回历史。接纳改动后，请对更新后的项目复测。`apply` 不会自动运行测试。

[观看 40 秒发布短片](media-kit.md#v050-film) · [版本亮点](#v050-highlights) · [无需模型账号即可体验](#v050-demo)

### 升级前先检查 {#v050-upgrade}

请用原版本结束正在运行的任务。先审查待处理改动，核对结果不明的写回批次，再替换程序。保留原有程序、记录、镜像存储和需要的日志。Unix 发行包中的 `pvisor`、`pvisor-agent`、`pvisor-replay` 请保持同版本、同目录。

| 使用场景 | 变化与应对 |
| --- | --- |
| 裸命令 | Linux x86_64/KVM 上，`pvisor -- COMMAND` 现在[在 VM 中使用宿主根目录](../reference/cli.md#bare-commands)。客户机能读取宿主可读文件，包括凭据。需要独立镜像请用 `pvisor run IMAGE`，配置任务请用 `pvisor run --config FILE`。`spawn` 仍作为旧入口保留。 |
| 原生 OCI 任务配置 | `run.executor = "container"` 和 `[container]` 会被拒绝。请[改用镜像容器或 VM 任务](../guides/executors/container.md)。仅删除执行器配置可能切换到宿主直写。 |
| 自动化脚本 | 将 `vm-check` 换为 `pvisor doctor --json`，用 `pvisor --capabilities` 检查 CLI 语法。非交互式丢弃改动时，通过 `--reviewed` 传入已审查清单的 ID。部分写回后重新核对剩余文件。详见 [CI 审批](../guides/ci.md#approve-result)。 |
| 镜像存储与日志 | 本地镜像池使用 [Image Pack V1](../reference/shared-image-cache.md)。不会自动迁移不支持的句柄或缺少索引的镜像容器日志。请先保留数据，再重建受影响的容器。回退时，旧程序与原镜像存储配套使用。 |
| Daemon 部署 | 用 [`pvisor daemon start`](../guides/daemon/index.md#install) 和显式服务参数替代 `pvisor-daemon serve`。先在本地拉取或构建镜像，再用 `--sandbox-image` 代替 `--images-dir` 授权。先处理完旧版本已分配的任务。Daemon 面向单节点，已移除分布式认领和独立的 `pvisor_daemon` 库。 |
| 嵌入式集成与轨迹 | 用 [Session 与 Execution](../design/execution-model.md) 替代原 Run 与 AgentCtl 接口。请核对[记录版本](../design/records-and-versions.md)，不要假定会自动迁移。Gateway 路由不再保存模型对话。[回放](../guides/replay.md)请使用 Agent 自身的轨迹，重新执行工具可能重复产生外部影响。 |

### 无需模型账号即可体验 {#v050-demo}

在支持 KVM 的 Linux x86_64 或支持 Hypervisor.framework 的 Apple Silicon Mac 上，[确认安装的 CLI](../start/installation.md#verify-installation)。首次拉取 Alpine 时，宿主需要访问 Docker Hub。

```bash
pvisor --version
pvisor doctor --check-vm && pvisor onboard --demo
```

演示会预览暂存改动、在临时项目中确认写回结果，最后清理演示目录。要亲自审阅和写回改动，可以试试 [Linux 暂存挂载](../start/first-run.md#docker-stage)或 [Mac VM 工作区](../start/first-run.md#macos-stage)。

### 日常工作流的变化 {#v050-highlights}

- **兼容。** 用 `pvisor build --check .` 检查构建输入，用 `pvisor compose config -q --check-runtime` 检查实验性 Compose 工作负载的运行要求。后者不能证明镜像可用或服务能健康启动。还可跟随前台服务输出、使用文件形式的密钥、按时间筛选日志。详见 [Compose 支持范围](../reference/cli.md#compose)。不提供 Docker Engine API。
- **隔离。** 每个镜像容器使用独立的客户机内核。Linux 的 `run @host` 则在宿主内核上离线运行并暂存改动。可写绑定挂载仍会立即修改宿主文件。请分别选择[执行边界和接纳边界](../security/index.md#boundaries)。
- **可控。** 用 `review --files` 查看完整清单，用 `review --history` 查看写回批次。响应丢失时，先[核对原批次](../guides/review-apply.md#handoff)再决定是否重试。丢弃剩余修改不能撤销已写回的文件或外部请求。
- **高效。** Linux x86_64 上符合条件的镜像容器可优先使用实验性 Rust 客户机内核（RNGK）。符合条件的 RNGK 暂存工作区会固定导入的基线，将写入记录在私有日志中。导入期间请暂停宿主修改。需要实时读取基础目录时可用 `PVISOR_STAGE_BACKEND=native`；需要 Linux 客户机时可用 `PVISOR_GUEST_KERNEL=linux`。详见[后端选择](../design/architecture.md#backend-selection)和[内存页共享的取舍](../concepts/resource-optimization.md)。

### 从 Alpha 版升级？ {#v050-codex}

暂存任务请把原来的顶层 `pvisor codex` 改为 **`pvisor agent delegate codex`**。需要 Node.js 22.19+ 和已登录的宿主 Codex CLI。只有委派的命令在离线 VM 中运行。交互式委派可以在**写回后**用新 VM 复测。[原生 `pvisor agent codex`](../guides/agents/codex.md#native-codex) 让客户端在 VM 中运行，能**直接写入项目**。详见[委派工作流](../guides/agents/codex.md#codex-vm)。

## pVisor 0.5.0a3 {#v050a3}

这个 alpha 版本预览以容器为主的 CLI、Image Pack V1、内嵌的实验性 Rust 原生
guest kernel（RNGK）以及扩展的 Agent 工作流。[GitHub 历史发行页](https://github.com/DeepLinkNext/pVisor/releases/tag/v0.5.0a3)提供原生归档、wheel 和校验清单。CLI 二进制显示 SemVer 形式
`0.5.0-alpha.3`；包元数据和安装器使用规范 PEP 440 形式 `0.5.0a3`。
Homebrew 继续跟踪稳定版。
[发布流程](releasing.md) · [平台支持](../reference/platforms.md)

| 工作流 | 可用能力 |
| --- | --- |
| 容器 | 用 `pvisor run IMAGE` 运行镜像，支持更多 Docker 兼容命令；每个镜像容器使用独立 VM，无需 Docker daemon。实验性 `pvisor compose` 继续可用。[CLI 参考](../reference/cli.md#container-commands) |
| 宿主工具与暂存改动 | 在 Linux 上，`pvisor run @host COMMAND` 使用宿主内核并暂存工作区改动；`pvisor run @root COMMAND` 在 VM 中运行宿主工具并暂存写入。在 Linux x86_64/KVM 上，裸 `pvisor -- COMMAND` 等价于 `run @root`。[运行宿主工具](../reference/cli.md#run-host-tools) |
| 镜像 | 本地存储改用 Image Pack V1。用 `pvisor push` 将惰性镜像包发布到 `file://`、S3 或 GCS，也可由静态 HTTPS 镜像站提供；用 `pvisor image df`、`verify`、`prune` 和 `prune-staging` 查看、校验和清理镜像池。[共享镜像缓存](../reference/shared-image-cache.md) |
| Guest 内核 | 构建内嵌 x86_64 和 aarch64 的实验性 Rust 原生 guest kernel（RNGK）。用 `PVISOR_GUEST_KERNEL=rust-native` 选择；Linux 固件仍是默认值。[RNGK 对照](../lab-notes/guest-kernels.md) |
| Agent 工作流 | `pvisor doctor` 取代 `vm-check`；`pvisor onboard` 准备项目，`pvisor codex` / `pvisor agent codex` 增加原生 Codex 会话。暂存审查、交互式 apply 和受保护的 drop 会把决定绑定到已审查改动，并报告恢复证据。[Codex 指南](../guides/agents/codex.md) · [审查与写回](../guides/review-apply.md) |
| 内存与生命周期 | Linux/KVM 运行时增加用户态页去重，并扩展 CoW 分叉和 offload/resume 处理；Rust guest 增加 root WAL、live fork 和内存回收相关改动。[VM 生命周期](../guides/infrastructure/lifecycle.md) |
| 服务与回放 | Linux/KVM daemon 通过原生 guest 引擎运行获授权的本地镜像。containerd shim 增加 CRI 统计、VM cgroup 和 Pod 网络命名空间支持；Agent 回放对照 Docker、Linux 固件和 RNGK 轨迹。[Daemon](../guides/daemon/index.md) · [回放](../guides/replay.md) |

破坏性变更：

- `pvisor spawn` 现在是旧入口；新工作负载应使用 `run` 或 `container run`。
- 在 Linux x86_64/KVM 上，`pvisor -- COMMAND` 现在映射到 `run @root`；需要旧版原生任务行为时请显式使用 `spawn`。
- `pvisor vm-check` 已退役；请使用 `pvisor doctor --json` 读取其中的 `vm` 报告。
- daemon 只接受用 `pvisor pull` 在本地准备、并通过 `--sandbox-image` 授权的镜像；自动 registry 拉取和旧模板目录已移除。

上一稳定版的说明见 [0.4.0 发布说明](#v040)。

## pVisor 0.4.0 {#v040}

用 `pvisor run` 在独立 VM 中运行容器，或用 `pvisor spawn` 运行任务 Session 并审查暂存改动。
Linux x86_64 和 Apple Silicon macOS 提供稳定版 wheel 与原生归档。Windows x86_64
可从源码构建实验性的 WHP 容器 profile。[平台要求](../reference/platforms.md) · [安装 pVisor](../start/installation.md)

| 工作流 | 可用能力 |
| --- | --- |
| 容器与 Compose | 在 Unix 上用 Docker 风格命令管理容器型 Session。实验性的 `pvisor compose` 无需 daemon，可按项目启动服务、检查依赖和清理资源。[Compose](../reference/cli.md#compose) |
| 镜像分发 | OCI 拉取可向仓库的 Bearer token 端点认证。用 `pvisor push` 发布懒加载镜像，用 `pvisor image pull --from` 导入固定来源。[镜像后端](../reference/shared-image-cache.md) |
| Agent 任务 | 在 DSH 中监控任务，为符合条件的运行中 Linux Host Session 连接终端。适配器在 `auto` 模式优先使用 VM，并报告选中的执行器。[Agent 插件](../guides/agents/plugins.md) |
| VM 复用与回收 | 符合条件的 Linux/KVM 容器可在同一宿主机进行写时复制分叉。可为子分支启用 offload/resume，或把普通容器 VM 登记到 Linux 内存压力服务，由调用方管理安全等待点。[VM 生命周期](../guides/infrastructure/lifecycle.md#container-memory) |
| containerd | 为 VM 设置节点级默认出口策略，并按需在 Pod 网络命名空间内转发符合条件的 guest TCP 监听端口。[Shim 接入](../guides/infrastructure/integration.md#containerd) |
| 文件结果 | apply 返回失败和恢复证据。工作区快照排除持有租约的同级暂存区。[审查并应用](../guides/review-apply.md) |

Replay 将资源采样与轨迹调度分开执行。发布门禁核对验收记录、待发布 wheel 和源码提交。
详见[发布流程](releasing.md)与[分特性测试](testing.md)。
