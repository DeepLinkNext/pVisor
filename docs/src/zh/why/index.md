---
description: 容器命令、Agent 任务命令及各自的隔离与写回边界。
---

# 简介 {#overview}

<span id="policyvisor"></span>

PolicyVisor（pVisor）为每个从镜像启动的容器提供独立的 Linux VM。Agent 的工具能访问哪些宿主目录和网络服务，取决于挂载和网络配置。

当多个 Agent 加载相同的库时，[内存页共享](../benchmarks/vm-memory/index.md)让不同 VM 读取同一份物理页，写入时仍各自保留修改。冷启动时，[惰性镜像](../benchmarks/lazy-image-startup.md)优先取回工具实际读取的内容，未用到的文件无需下载。如果工具遍历整个镜像，仍需承担相应的读取开销。

## 容器与暂存改动 {#modes}

在 Linux 上，用 `:stage` 挂载项目即可在容器退出后审查改动，再按路径写回。

| 工作流 | 操作入口 | 隔离与结果管理 |
| --- | --- | --- |
| 镜像容器 | `pvisor run IMAGE`、`exec`、`stop`、`rm` | 使用独立 Linux VM。Linux 上用 `:stage` 暂存挂载改动，用 `:rw` 直接写入。 |
| Linux 本机工具 | `pvisor run --name edit @host COMMAND` | 使用宿主内核，不启动 VM，自动暂存工作区改动。 |
| 选择保留的文件 | `pvisor review edit --diff`、`apply`、`drop` | 始终使用同一容器名。先处理待接受的改动，再 `rm`。 |

CLI 支持 [Docker 命令子集](../reference/cli.md#container-commands)和实验性的 [Compose 项目](../reference/cli.md#compose)。Docker Engine API 客户端需要单独的 Engine。先完成[离线首跑](../start/first-run.md)，再按 [Agent 指南](../guides/agents/index.md)配置认证和网络。

运行时还管理 VM 生命周期、镜像和内存资源，可接入推理、评测与 RL 后训练流程。具体能力取决于接口、执行器和平台；容量收益以对应工作负载的测量为准。

<span id="_3"></span>

## pVisor 在 Agent 系统中的位置 {#system-role}

pVisor 将面向 Agent 的管理能力接入沙箱执行体系，在 Host 侧监管文件与网络交互、协调沙箱生命周期，并优化镜像与内存资源。下图以 VM 执行器为例，展示 pVisor 在沙箱执行框架中的集成位置。

![上层 Agent、包含 pVisor 管理模块和运行时的 Host 沙箱执行框架、下层 guest VM](../assets/diagrams/pvisor/agent-host-guest-zh.svg)

沙箱运行时 / VMM 承担 VM 的运行与设备执行；pVisor 通过生命周期与资源管理接点协调运行时，通过 Host 侧的 [OverlayCore](../design/overlayfs.md)、[OverlayNet](../design/overlaynet.md) 管理 guest 的文件与网络 I/O。图中的模块关系表示需要相应运行时接点的集成，自动等待管理的支持范围见[实验记录](../design/experimental/vcpu-idle-offload/index.md)。Agent 或上层系统负责决策、结果接受、奖励计算及跨节点调度。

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

## 今天，以及之后 {#trust-ladder}

监督方式与运行规模是两个独立维度：多个任务可以并发运行，SDK 也可以管理多个沙箱；这不自动建立免审、批量合入或分布式调度合同。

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
