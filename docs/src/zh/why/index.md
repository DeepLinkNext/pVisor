---
description: 根据实际负载评估 Docker 兼容范围、虚拟机隔离、变更控制与资源效率。
---

# 为什么选择 pVisor？ {#overview}

<span id="policyvisor"></span>

两个 Agent 同时修复一个失败的测试。你想在同一台 CI 节点上试跑两份补丁，又不希望任何一方覆盖原项目。
pVisor 让每个镜像容器在独立的 VM 中运行。给两份方案分别配置暂存工作区，就可以比较差异，再决定保留哪些文件。

**在哪里运行、何时写回，是两个独立的选择。** 数据库可以实时写入持久卷，编程 Agent 则可以先测试待审阅的改动。
没有模型账号，也可以<a href="../#staged-task-demo">在浏览器里观察一次写回冲突</a>，或[在本机练习选择文件](../start/first-run.md)。

## 兼容：能沿用已有工作流吗？ {#compatibility}

先[运行一个 OCI 镜像](../start/container-quickstart.md)，再对照 [Docker 命令子集](../reference/cli.md#container-commands)检查脚本参数。多服务测试还要核对[实验性 Compose 支持范围](../reference/cli.md#compose)，尤其是挂载和网络。依赖 Docker Engine Socket 的工具不能只换命令名，pVisor 不提供该 API。

命令能用后，还要验证应用行为。例如，给数据库写一条记录，停止并重启服务，通过服务名重新连接，再读回这条记录。首次启动只验证了第一步。

## 隔离：两次运行共享什么？ {#isolation}

执行两次 `pvisor run IMAGE`，每个容器都有[独立的虚拟机和客户机内核](../security/executor-boundaries.md)。在同一个容器里执行两次 `exec` 则会共用运行环境。即使分开了虚拟机，同一个可写挂载仍会让双方改到同一批文件。请分别准备工作区，并单独限制[凭据](../guides/policies/credentials.md)和[网络访问](../guides/policies/network.md)。

## 可控：哪些改动会进入项目？ {#control}

在 Linux 上，为两种方案分别创建带暂存挂载的具名容器。比较两份差异。如果选中的方案同时修改了代码和依赖，而你只保留代码，请[复测写回后的项目](../guides/review-apply.md#check-selection)。要继续接纳另一份改动，先以更新后的项目为准重新检查。

写回中断时，核对[写回历史](../guides/review-apply.md#handoff)。测试通过不代表写回完成。原生任务可通过 [Run Bundle](../reference/run-bundle.md)查看执行记录。这两类记录都不能撤销外部 API 调用。

## 高效：哪项成本最重要？ {#efficiency}

如果节点已经缓存了镜像，或者镜像很小，普通拉取就够了。如果每次都在新节点上跑测试，又只用到大型镜像里的一小部分文件，可以[发布 Image Pack](../reference/shared-image-cache.md#publish-a-local-image)，让节点按需下载。[冷缓存和热缓存的实测结果](../benchmarks/lazy-image-startup.md)差别很大。

两台虚拟机都加载了同一套 Python 库时，可以试试[共享页池](../benchmarks/vm-memory/index.md)。它们可以读取同一份内存页，写入时各自保留私有副本。比较两种配置时，除了看省了多少内存，也要看测试跑了多久。

## 容器与暂存改动 {#modes}

在 Linux 上，用 `:stage` 挂载项目即可在容器退出后审查改动，再按路径写回。

| 工作流 | 操作入口 | 隔离与结果管理 |
| --- | --- | --- |
| 镜像容器 | `pvisor run IMAGE`、`exec`、`stop`、`rm` | 使用独立 VM。Linux 上用 `:stage` 暂存挂载改动，用 `:rw` 直接写入。 |
| Apple Silicon 工作区 | `pvisor run --workspace-stage DIR`，后接镜像和命令 | 在离线 VM 里执行，[按暂存目录审阅](../start/first-run.md#macos-stage)，不用容器名。 |
| Linux 本机工具 | `pvisor run --name edit @host COMMAND` | 使用宿主内核，不启动 VM，自动暂存工作区改动。 |
| 审阅具名容器 | `pvisor review edit --diff`、`apply`、`drop` | 始终使用同一容器名或 ID。先处理待审阅的改动，再 `rm`。 |

尝试进阶示例前，请先[核对 CLI](../start/installation.md#verify-installation)。
稳定版 `0.4.0` 没有 `run @host` 和 `--workspace-stage`。

<span id="_3"></span>

## pVisor 在 Agent 系统中的位置 {#system-role}

Agent 决定下一步调用哪个工具。使用 VM 执行器时，工具在虚拟机里运行，pVisor 在宿主机上管理虚拟机的启停、镜像和内存。

![上层 Agent、包含 pVisor 管理模块和运行时的 Host 沙箱执行框架、下层 guest VM](../assets/diagrams/pvisor/agent-host-guest-zh.svg)

虚拟机监控器（VMM）运行虚拟机及其设备。运行时接入 [OverlayCore](../design/overlayfs.md) 和 [OverlayNet](../design/overlaynet.md) 后，pVisor 就能在宿主机上管理经过它们的文件读写和网络连接。哪些配置能在等待期间自动管理资源，见[实验记录](../design/experimental/vcpu-idle-offload/index.md)。是否接受结果、如何计算奖励、任务分配到哪台机器，仍由 Agent 或上层系统决定。

<span id="_2"></span>
<span id="_1"></span>
## 入口与范围 {#interfaces}

运行 OCI 镜像用 `pvisor run IMAGE`。在 Unix 上配置原生 Host 或 VM 任务，用
[`pvisor run --config FILE`](../reference/cli.md#run-task)。普通 Host 任务默认直写工作区。
旧的[原生 OCI 执行器](../guides/executors/container.md)已退役，不能再用它启动镜像。

[单机 Daemon](../guides/daemon/index.md) 支持部分 OpenSandbox 和 E2B API。
它的沙箱 ID 不能用作容器名或任务 ID。选定接口前，请核对[平台支持范围](../reference/platforms.md)。

<span id="task-flow"></span>
<span id="when-to-use"></span>

## 使用场景 {#workflows}

- **编程 Agent：** [委派一次测试修复](../guides/agents/codex.md#codex-vm)，只写回代码，再复测项目。
- **CI 与评测：** [选择接入方式](../guides/infrastructure/index.md)，再对比[固定预算下完成的任务数](../benchmarks/density.md)。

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
