---
description: 为编程 Agent、CI 构建和并行评测的云端执行节点选择容器工作流。
---

# 容器、Agent 与云端执行节点

第一次使用 pVisor，可以先[运行 Alpine](../start/container-quickstart.md)，无需模型账号。
已有具体任务时，先决定在哪里执行、文件如何写回。

| 目标 | 在哪里运行 | 需要核对什么 |
| --- | --- | --- |
| 测试已启动的服务 | 用 [`exec` 在同一个容器里执行](../start/first-run.md#docker-exec)。 | 核对 [Docker CLI 支持范围](../reference/cli.md#container-commands)和 [Compose 限制](../reference/cli.md#compose)。 |
| 比较两种修复方案 | 给每份方案[独立的工作区](parallel-agents.md)。 | 在 [Linux](../start/first-run.md#docker-stage) 或 [Mac](../start/first-run.md#macos-stage) 上暂存改动，复测实际保留的文件。 |
| 使用 Linux 本机工具 | [比较 `@host` 和 `@root`](executors/index.md)。 | `@host` 共用宿主内核。`@root` 使用 VM，但可以读取宿主凭据。 |
| 运行 CI 或评测 | [选择执行节点的接入方式](infrastructure/integration.md#entry-points)。 | 比较[每个完成任务的资源成本](../benchmarks/index.md)。 |

如果写回中断，重试或清理前请先[核对批次和写回历史](review-apply.md#handoff)。

## 让编程 Agent 修复一个测试 {#prepare}

先选一个已经装好测试工具的镜像。确定 Agent 需要读取哪些输入、可以向哪里写入，以及是否需要访问模型 API。

### 选择挂载和网络权限 {#boundaries}

[镜像容器](../security/executor-boundaries.md)默认不挂载项目。输入只读用 `:ro`，直接写入用 `:rw`。
在 Linux 上，需要先审阅再写回时用 `:stage`。暂存不会隐藏挂载目录里的凭据。
离线测试用 `--network none`，远程调用则单独配置[网络访问](policies/network.md)和[凭据](policies/credentials.md)。

### 给工具一个可验证的目标 {#run-task}

用 `git status --short` 记录已有改动。让 Agent 只修改相关代码和测试，运行原先失败的测试并报告退出码。运行整个 CLI Agent 和只委派一条工具命令的区别见 [Agent 接入](agents/index.md)。任务失败时，先[检查日志与状态](troubleshooting.md)，再决定是否重试。

### 决定哪些改动进入项目 {#review}

假设 Linux 容器 `edit` 已停止，且只有一个暂存挂载。先[核对 CLI 选项](../start/installation.md#verify-installation)，
下面的 `--files` 需要比 `0.4.0` 更新的构建。

```bash
pvisor review edit --files &&
pvisor review edit --diff
```

先看 Agent 删了哪些文件，有没有替换整个目录。再检查源码改动是否依赖新的测试或配置文件。如果项目里的目标文件也被改过，先[处理冲突](review-apply.md)再重试。

### 验证结果再清理 {#handoff}

停止其他写入进程。用 `pvisor apply edit --interactive` 选择文件，按 `d` 预览。核对目标、选区及必要路径后才按 `y`，然后在目标项目重跑测试。只需要副本时，[导出到项目外](../reference/cli.md#export)，确认 `files/` 和 `manifest.json` 正确后再考虑丢弃。

确认剩下的改动都不需要了，再用 `pvisor drop -i edit` 丢弃。处理完所有挂载后，用 `pvisor rm edit` 删除容器。若需要从保存的文件状态分叉，请从[支持工作区分叉的原生任务](fork-checkpoint.md)开始。

## 扩展到 CI 与云端执行节点 {#automation}

给每个任务独立的名称和可写工作区。[CI 审批](ci.md)需要区分命令执行成功与允许写回。[云端执行节点](infrastructure/index.md)则要分别测量冷启动传输量、热缓存执行时间和[固定预算下完成的任务数](../benchmarks/density.md)。由你的调度系统选择节点和重试策略。

如果新节点只读取大型镜像的一部分，可以[发布 Image Pack](../reference/shared-image-cache.md#publish-a-local-image)。
多台 VM 加载相同数据时，请一起比较[内存收益和读回成本](../concepts/resource-optimization.md)。

## 记录和回放 Agent 交互 {#trajectories}

用 [Gateway](capture.md) 转发模型请求，用 Agent 原生轨迹[回放](replay.md)。恢复运行中的机器需要[执行状态](infrastructure/integration.md#capabilities)，只有对话记录不够。将结果交给训练循环见 [RL rollout](rl-rollouts.md)。
