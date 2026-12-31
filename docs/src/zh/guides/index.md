---
description: 为编程 Agent、CI 构建和并行评测的云端执行节点选择容器工作流。
---

# 容器、Agent 与云端执行节点

如果测试依赖刚启动的服务，用 `exec` 在同一个容器里跑测试。如果想同时试两种修复方案，就分别启动两个镜像容器，每个容器都有自己的虚拟机。刚装好 pVisor？先[运行 Alpine](../start/container-quickstart.md)，不需要模型账号。

| 我想做什么 | 从这里开始 |
| --- | --- |
| 运行 OCI 镜像里的工具 | [容器命令演练](../start/first-run.md#docker-style)与 [Docker 命令支持范围](../reference/cli.md#container-commands) |
| 只保留 Agent 有用的改动 | [Linux 暂存挂载](../start/first-run.md#docker-stage)与[审查和写回](review-apply.md) |
| 使用宿主上已有的工具 | 开放宿主文件前先[比较 `@root` 和 `@host`](executors/index.md) |
| 在新节点上反复使用同一个镜像 | [发布一次，按需加载](../reference/shared-image-cache.md#publish-a-local-image) |
| 在同一台机器上并行运行多个 Agent | [内存页共享](../concepts/resource-optimization.md)与[独立工作区](parallel-agents.md) |
| 接入评测器、训练器或在线服务 | [选择接入方式](infrastructure/integration.md#entry-points) |

## 让编程 Agent 修复一个测试 {#prepare}

先选一个已经装好测试工具的镜像。确定 Agent 需要读取哪些输入、可以向哪里写入，以及是否需要访问模型 API。

### 选择挂载和网络权限 {#boundaries}

镜像容器默认不挂载项目。输入只读用 `:ro`，直接写入用 `:rw`。在 Linux 上，需要先审查再写回时用 `:stage`。暂存不会隐藏挂载目录里的凭据。离线测试用 `--network none`，远程调用则单独配置[网络访问](policies/network.md)和[凭据](policies/credentials.md)。

### 给工具一个可验证的目标 {#run-task}

用 `git status --short` 记录已有改动。让 Agent 只修改相关代码和测试，运行原先失败的测试并报告退出码。运行整个 CLI Agent 和只委派一条工具命令的区别见 [Agent 接入](agents/index.md)。任务失败时，先[检查日志与状态](troubleshooting.md)，再决定是否重试。

### 决定哪些改动进入项目 {#review}

假设容器名是 `edit`，已经停止，且只有一个暂存挂载：

```bash
pvisor review edit --files
pvisor review edit --diff
```

先看 Agent 删了哪些文件，有没有替换整个目录。再检查源码改动是否依赖新的测试或配置文件。如果项目里的目标文件也被改过，先[处理冲突](review-apply.md)再重试。

### 验证结果再清理 {#handoff}

停止其他写入进程。用 `pvisor apply edit --interactive` 选择文件，按 `d` 预览。核对目标、选区及必要路径后才按 `y`，然后在目标项目重跑测试。只需要副本时，[导出到项目外](../reference/cli.md#export)，确认 `files/` 和 `manifest.json` 正确后再考虑丢弃。

确认剩下的改动都不需要了，再用 `pvisor drop -i edit` 丢弃。处理完所有挂载后，用 `pvisor rm edit` 删除容器。还想沿用这些改动试另一种方案？[工作区分叉](fork-checkpoint.md)能保留文件改动，但不会保留运行中的进程。

## 扩展到 CI 与云端执行节点 {#automation}

给每个任务独立的名称和可写工作区。[CI 审批](ci.md)需要区分命令执行成功与允许写回。[云端执行节点](infrastructure/index.md)则要分别测量冷启动传输量、热缓存执行时间和[固定预算下完成的任务数](../benchmarks/density.md)。由你的调度系统选择节点和重试策略。

## 记录和回放 Agent 交互 {#trajectories}

用 [Gateway](capture.md) 转发模型请求，用 Agent 原生轨迹[回放](replay.md)。恢复运行中的机器需要[执行状态](infrastructure/integration.md#capabilities)，只有对话记录不够。将结果交给训练循环见 [RL rollout](rl-rollouts.md)。
