# 云端 Agent 执行节点

pVisor 负责在节点上运行工具。你的 CI 系统或 Agent 平台负责选择节点、提交任务和决定何时重试。先跑通一个镜像容器，核对输出，并确认清理后只留下需要的结果。

| 节点上的负载 | 先做什么选择 | 测量什么 |
| --- | --- | --- |
| 新节点拉取大型工具链 | 对比普通 OCI 拉取与[预先发布的 Image Pack](../../reference/shared-image-cache.md#publish-a-local-image)。 | [传输量与首次正确输出时间](../../benchmarks/lazy-image-startup.md) |
| 并行测试加载相同的库 | 对比默认配置与 `pvisor run -M` 启用的[内存页共享](../../concepts/resource-optimization.md)。 | [整组内存占用和读回耗时](../../benchmarks/vm-memory/index.md) |
| Agent 在两次命令之间等待 | 若下次调用还需要运行中的进程，就保留容器运行状态。 | [相同 CPU 与内存预算下完成的任务数](../../benchmarks/density.md) |

- **选择接入方式**：用[接入矩阵](integration.md#entry-points)对比 CLI、嵌入式 Runtime、daemon API 和 containerd shim。
- **试跑一次工具调用**：跟着 [VM 快速开始](../../start/infrastructure.md)通过 CLI 跑一次任务，先核对结果与失败状态，再评估并发和状态复用。

## 两次工具调用之间要保留什么？ {#agent-native}

Agent 改完代码，等模型回复后再跑测试。如果测试只读刚改过的文件，保存工作区就够了。如果测试还要连上刚启动的服务，就得保留运行中的环境。等待期间，即使 CPU 空闲，虚拟机仍可能占用内存。宿主支持内存卸载时，可以测一下恢复服务要多久，再决定是否卸载。

## 一次任务的责任划分 {#lifecycle}

1. **准备输入**：调用方固定任务、Agent/模型版本、工作区基线、镜像身份和资源预算。
2. **创建并执行**：通过选定入口启动环境，检查准入和实际控制，运行工作负载。
3. **等待或保存**：依据所需状态选择保留运行环境、文件分支或受支持的执行检查点。
4. **交付结果**：按任务 ID 和执行 ID 保存退出状态、待审查的文件和执行记录。
5. **释放资源**：确认结果和所需文件都已保存，再通过创建环境时用的接口清理环境。

上层系统负责排队、选择节点、重试、模型采样和奖励计算。即使工具正常退出，补丁也可能没有修好问题。评测器或业务规则还要检查结果，决定这次尝试能否用作训练样本。

## 为推理服务保留上下文 {#inference}

推理请求可能需要连续运行多个工具，并在同一工作区中积累结果。先明确会话需要保留什么，再选择支持相应调用方式的入口；宿主进程的内存、guest 文件、Agent 历史和外部服务数据有各自的所有者。

| 要保留的状态 | 用途 | 选择时确认 |
| --- | --- | --- |
| 文件候选与冲突基线 | 换一个命令继续尝试，或接受部分改动 | workspace checkpoint/fork 的执行器与策略前提 |
| CPU、RAM、设备与文件系统状态 | 从保存的执行位置继续或分叉 | execution checkpoint 的 profile、版本与宿主约束 |
| Agent 轨迹与模型上下文 | 准备工具前缀并继续 Agent 会话 | 回放适配器支持、重新执行的副作用和输出差异 |

文件分支见[工作区检查点](../fork-checkpoint.md)，执行恢复见[CLI 合同](../../reference/cli.md#full-vm-execution-checkpoints)，轨迹续跑见[回放指南](../replay.md)。这些方式不能互相替代所保存的状态。

轨迹记录与回放也可用于[本地 Agent 工作流](../index.md#trajectories)。先用单个任务验证[捕获](../capture.md)与[回放](../replay.md)，再将同一流程接入推理或评测服务。

## 为评测与 RL 交付样本 {#rl}

先在一台机器上把现有评测器接到[单次 rollout 示例](../rl-rollouts.md)。运行一次原生任务，读取候选改动并评分，确认样本保存成功后再清理工作区。

批量运行时，给每次尝试独立的工作区和执行 ID。把任务 ID、执行 ID、输入版本、轨迹位置和得分记在一起。执行失败、访问被拒和记录失败要分开标记，别把环境故障算成模型答错。

需要模型通信记录时显式启用[捕获](../capture.md)。多节点任务的交接与集中证据仍由外部编排集成负责，当前设计与缺口见[执行与编排研究](../../design/research/index.md#ownership)。

## 按生命周期管理资源 {#resources}

环境准备阶段可使用[共享镜像缓存](../../reference/shared-image-cache.md)复用内容；工具执行阶段核对资源限制和实际占用；模型等待阶段再评估内存共享、压缩或卸载是否适合负载。

这些内存机制的可用平台、互斥条件和恢复语义不同，按[内存子系统](../../design/memory-optimization/index.md)选择。短时等待、写密集或难压缩的内容可能无法抵消扫描、保存与恢复的成本。

容量评估应覆盖有效完成量、工具延迟、宿主与共享服务总内存，以及失败和回收路径。[密度实验](../../benchmarks/density.md)与[VM 内存实验](../../benchmarks/vm-memory/index.md)分别描述自己的负载和制品，不能直接作为所有部署的并发承诺。

## 从当前接口开始 {#start}

需要文件结果与原生任务记录时，先验证 CLI 或 Rust Runtime；需要 HTTP 沙箱生命周期时，按[daemon 部署条件](../daemon/index.md)准备服务。已有 containerd 调用链则检查[shim 的接口范围](integration.md#containerd)。

daemon 的 bootstrap、端到端 SDK 验证及能力缺口在[接入矩阵](integration.md#capabilities)中单列。完整 RL 训练吞吐、reward 和跨主机规模收益仍需上层工作负载实验；已有成本分析见[RL 场景比较](../../benchmarks/compare-rl-infra.md)。
