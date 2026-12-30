# 发布说明

## pVisor 0.5.0a2 {#v050a2}

这个 alpha 版本预览以容器为主的 CLI、Image Pack V1、内嵌的实验性 Rust 原生
guest kernel（RNGK）以及扩展的 Agent 工作流。安装命令为
`python -m pip install --pre pvisor-sandbox==0.5.0a2` 或
`sh scripts/install.sh --version 0.5.0a2`。CLI 二进制显示 SemVer 形式
`0.5.0-alpha.2`；包元数据和安装器使用规范 PEP 440 形式 `0.5.0a2`。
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
