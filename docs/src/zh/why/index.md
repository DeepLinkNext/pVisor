---
description: pVisor 如何在独立 VM 中运行 OCI 镜像，为新节点按需提供镜像数据，并为相似负载共享内存。
---

# 为什么选择 pVisor？ {#overview}

<span id="policyvisor"></span>

一个测试失败了，Agent 提出了两种修复方案。你可以在同一台 CI 节点上用同一个 Python 镜像跑两次 `pvisor run IMAGE`。每次都会启动一台有[独立内核](../security/executor-boundaries.md)的虚拟机。给两次测试分别挂载工作目录，否则它们仍可能改到同一批宿主文件。

如果节点已经缓存了镜像，或者镜像很小，普通拉取就够了。如果每次都在新节点上跑测试，又只用到大型镜像里的一小部分文件，可以[发布 Image Pack](../reference/shared-image-cache.md#publish-a-local-image)，让节点按需下载。[冷缓存和热缓存的实测结果](../benchmarks/lazy-image-startup.md)差别很大。

两台虚拟机都加载了同一套 Python 库时，可以试试[共享页池](../benchmarks/vm-memory/index.md)。它们可以读取同一份内存页，写入时各自保留私有副本。比较两种配置时，除了看省了多少内存，也要看测试跑了多久。

## 容器与暂存改动 {#modes}

在 Linux 上，用 `:stage` 挂载项目即可在容器退出后审查改动，再按路径写回。

| 工作流 | 操作入口 | 隔离与结果管理 |
| --- | --- | --- |
| 镜像容器 | `pvisor run IMAGE`、`exec`、`stop`、`rm` | 使用独立 Linux VM。Linux 上用 `:stage` 暂存挂载改动，用 `:rw` 直接写入。 |
| Linux 本机工具 | `pvisor run --name edit @host COMMAND` | 使用宿主内核，不启动 VM，自动暂存工作区改动。 |
| 选择保留的文件 | `pvisor review edit --diff`、`apply`、`drop` | 始终使用同一容器名。先处理待接受的改动，再 `rm`。 |

CLI 支持 [Docker 命令子集](../reference/cli.md#container-commands)和实验性的 [Compose 项目](../reference/cli.md#compose)，不提供 Docker Engine API。先[运行一个镜像容器](../start/container-quickstart.md)，再[接入 Agent](../guides/agents/index.md)。

运行时还管理 VM 生命周期、镜像和内存资源，可接入推理、评测与 RL 后训练流程。具体能力取决于接口、执行器和平台；容量收益以对应工作负载的测量为准。

<span id="_3"></span>

## pVisor 在 Agent 系统中的位置 {#system-role}

Agent 决定下一步调用哪个工具。使用 VM 执行器时，工具在虚拟机里运行，pVisor 在宿主机上管理虚拟机的启停、镜像和内存。

![上层 Agent、包含 pVisor 管理模块和运行时的 Host 沙箱执行框架、下层 guest VM](../assets/diagrams/pvisor/agent-host-guest-zh.svg)

虚拟机监控器（VMM）运行虚拟机及其设备。运行时接入 [OverlayCore](../design/overlayfs.md) 和 [OverlayNet](../design/overlaynet.md) 后，pVisor 就能在宿主机上管理经过它们的文件读写和网络连接。哪些配置能在等待期间自动管理资源，见[实验记录](../design/experimental/vcpu-idle-offload/index.md)。是否接受结果、如何计算奖励、任务分配到哪台机器，仍由 Agent 或上层系统决定。

<span id="_2"></span>
<span id="_1"></span>
## 入口与范围 {#interfaces}

需要自定义宿主、OCI 或 VM 配置时，用 `spawn` 启动原生任务。普通宿主任务默认直写工作区。daemon 为已测试的 OpenSandbox/E2B 协议子集提供本机 VM 生命周期、命令和文件接口。

daemon 沙箱 ID 不能用作容器名或任务 ID。选择入口和平台见[CLI](../reference/cli.md)与[平台矩阵](../reference/platforms.md)。跨节点放置、业务重试和工作流由外部编排器负责。

<span id="task-flow"></span>
<span id="when-to-use"></span>

## 使用场景 {#workflows}

**本地 Agent 工作流**

当你希望限制 Agent 对工作区的影响，并在执行后审查和接受文件改动时，从[第一次运行](../start/first-run.md)开始，完成一次执行、审查与合入。

**Agent 执行基础设施**

当你需要为推理、评测或后训练管理多个执行环境，并降低模型等待与分支探索中的资源占用时，从[基础设施总览](../guides/infrastructure/index.md)开始，选择接入方式与运行配置。

## 哪些操作可以自动化？ {#trust-ladder}

你可以并行运行多个任务，也可以用 SDK 管理多个沙箱。每份改动是否需要人工审查、能否批量合入，要另外决定。跨节点调度仍由外部系统负责。

| 级别 | 人怎么介入 | 当前状态 |
| --- | --- | --- |
| L0 | 执行前逐条批准命令 | 可使用 Agent 自带审批 |
| L1 | 执行后审查改动，再选择合入 | 原生任务已有 stage、review、apply/drop 与冲突检查 |
| L2 | 策略与证据决定免审，人只抽查 | 可由调用方组合现有检查；统一免审策略与自动合入门禁仍待验收 |
| L3 | 持续审计，人只处理例外 | 证据汇聚和外部编排集成方向，尚无完整产品合同 |

原生任务的人工审查路径、独立工作区并行示例和 CI 接入今天可用，见[并行 Agent](../guides/parallel-agents.md)与[CI 指南](../guides/ci.md)。[Daemon](../guides/daemon/index.md) 的 SDK 接口用于沙箱生命周期与进程/文件操作，不继承任务的文件合入流程。

[RL rollout](../guides/rl-rollouts.md) 可复用现有记录、分叉和工具前缀回放；训练框架集成与端到端吞吐仍是独立验收项。

!!! note "自动化门禁与容量证据"
    「每单位 Agent 工作的人工监督成本」尚无实测，见[监督成本](../benchmarks/supervision-cost.md)；自动化门禁的缺口见[路线图](../community/roadmap.md)。资源容量以[并发密度](../benchmarks/density.md)的具体配置和证据为准。

!!! note "支持范围"
    文件改动隔离需启用[暂存](../concepts/staging.md)，且不撤销外部 API、数据库等副作用。隔离与资源管理能力以[执行器](../security/executor-boundaries.md)、[接口](../guides/infrastructure/integration.md#capabilities)及实验状态为准；性能收益见对应[基准测试](../benchmarks/index.md)。
