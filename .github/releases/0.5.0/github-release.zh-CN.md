**Beyond Containers. Built for Agents.** · [English release notes](https://deeplinknext.github.io/pVisor/community/changelog/#v050)

**pVisor 0.5.0：面向 Agent 时代的容器运行时。**

镜像可以定义程序如何启动。Agent 则会根据每一步的结果，决定下一步运行什么。用 pVisor，你可以沿用现有 OCI 镜像，让每个镜像容器在独立虚拟机里运行。启用暂存工作区后，哪些改动进入项目，由你决定。

这个版本新增了 Dockerfile 和 Compose 预检、Codex 暂存委派与分批写回历史。使用已发布的 Image Pack，新节点还可以按需读取镜像数据。

**从 0.4.0 升级？** 请先看[迁移说明](https://deeplinknext.github.io/pVisor/zh/community/changelog/#v050-upgrade)。用原版本结束活跃任务，保留原镜像存储。Linux x86_64/KVM 上，`pvisor -- COMMAND` 现在使用 `@root`，虚拟机能看到宿主可读文件。需要独立镜像请用 `pvisor run IMAGE`。原生任务不再接受 `executor = "container"` 配置。

### 不用模型账号，体验一次写回

Linux x86_64 需要 KVM，Apple Silicon Mac 需要 Hypervisor.framework。在下方下载相应平台的原生归档，用 `SHA256SUMS` 核对文件后解压，将完整的 `bin` 目录加入 `PATH`。首次拉取镜像时宿主需能访问 Docker Hub。

```sh
pvisor --version
pvisor doctor --check-vm && pvisor onboard --demo
```

演示会在临时项目里检查暂存和写回。接下来可以试试 [Linux 暂存挂载](https://deeplinknext.github.io/pVisor/zh/start/first-run/#docker-stage)或 [Mac VM 工作区](https://deeplinknext.github.io/pVisor/zh/start/first-run/#macos-stage)，也可以[让 Codex 修复一个失败的测试](https://deeplinknext.github.io/pVisor/zh/guides/agents/codex/#codex-vm)。

### 主要变化

- **容器与编排**：启动服务前可以检查 Dockerfile 输入和实验性 Compose 工作负载的运行要求。支持跟随前台服务输出、按时间筛选日志。详见 [Docker CLI 支持范围](https://deeplinknext.github.io/pVisor/zh/reference/cli/#container-commands)，不提供 Docker Engine API。
- **审阅与写回**：用 `pvisor review NAME --files` 看待处理路径，用 `pvisor review NAME --history` 查写回批次。丢弃候选不会撤销已写入的文件或已发送的网络请求。
- **Codex**：`pvisor agent delegate codex` 使用已登录的宿主 Codex 和 Node.js 22.19+，把命令委派给离线 VM 并暂存改动。`pvisor agent codex` 则在 VM 内运行客户端，**直接写入项目**。
- **工作区存储**：符合条件的 Linux x86_64 镜像容器可使用实验性 Rust 客户机内核（RNGK）和私有工作区预写日志。需要 Linux 客户机时，显式设置 `PVISOR_GUEST_KERNEL=linux`。

感谢贡献代码、示例、测试和问题报告的开发者。如果你已有的 Docker 工作流表现不同，欢迎[提交最小复现](https://github.com/DeepLinkNext/pVisor/issues/new/choose)，附上镜像、宿主环境和首次出现差异的步骤。

[完整发布说明](https://deeplinknext.github.io/pVisor/zh/community/changelog/#v050) · [与 0.4.0 对比](https://github.com/DeepLinkNext/pVisor/compare/v0.4.0...v0.5.0) · [讨论区](https://github.com/DeepLinkNext/pVisor/discussions)
