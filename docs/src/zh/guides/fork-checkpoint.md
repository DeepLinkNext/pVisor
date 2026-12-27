# 逻辑检查点与分叉

工作区分叉保留当前文件提案，用新命令尝试另一种做法。先确认父任务是已停止、且启动策略可重建的 host 任务，父子 stage 位于同一文件系统，并且尚未全部 apply/drop 清理暂存数据。VM/container 或带 Gateway 路由的任务不支持这条工作区分叉路径。

假设 Linux 上名为 `coding` 的 `@host` 容器已停止，先保存暂存文件，再确认列表中有新建的检查点 ID：

```bash
pvisor checkpoint create coding --kind workspace
pvisor checkpoint list coding
```

用该 ID 替换 `CHECKPOINT_ID`，选择一个未占用的子容器名（这里用 `experiment`），基于保存的文件执行新命令：

```bash
pvisor fork coding --name experiment --checkpoint CHECKPOINT_ID -- sh -c 'echo trial > trial.txt'
pvisor ps -a
pvisor inspect experiment
pvisor review experiment --diff
```

确认 `coding` 与 `experiment` 的 ID 不同，且子容器的差异中包含 `trial.txt`。若名称冲突，分叉会在创建子暂存区前停止。

如果父容器的注册名与 ID 不同，省略 `--name` 时，子容器以新 ID 注册。如果父容器仅以 ID 注册（包括开启暂存的安全模式 `spawn` 任务），子容器也仅以 ID 注册，`--name` 仍是可重复的任务标签。未注册的原生任务分叉后仍使用任务标签，不注册容器。

分叉后，`last` 可能指向子任务。要再次选择父任务，请使用注册的容器名、[完整 ID 或暂存目录](../reference/sessions.md#selectors)。这些命令不接受镜像容器及其暂存挂载作为来源。

## 行为

- 工作区分叉要求源任务已停止。省略 `--checkpoint` 时，先保存暂存文件，再启动子任务；
- 子任务记录与源任务的来源关系，源任务的暂存改动不受影响，仍可单独审查、应用或丢弃；
- 省略 `--` 之后的命令时，子任务沿用源任务的命令。

## 检查点保存什么

| 保存 | 不保存 |
| --- | --- |
| 暂存工作区的上层（upper） | 进程内存与运行状态 |
| 首次修改时记录的冲突基线 | 外部服务状态、已发生的网络调用 |
| 与源任务的来源关系 | 所有底层宿主文件的不可变副本 |

子任务从这份文件改动启动新命令，原进程的内存不会继续。快照内容同步落盘后才发布 manifest。

对于[支持执行检查点的 VM 配置](../reference/cli.md#full-vm-execution-checkpoints)，`checkpoint create --kind execution` 保存执行状态，源任务继续运行。`fork --state execution` 启动独立分支。若要稍后继续同一个任务，先用 `suspend` 挂起，再用 `resume` 恢复。在线控制选项 `--vm-pause` 暂停 vCPU，`--vm-offload` 还会卸载内存；两者都要求管理 VM 的进程保持运行，都不会创建持久检查点。

## 嵌入式 API

嵌入 pVisor 的宿主可以调用 `RunHandle::checkpoint`：pVisor 通过 AgentCtl 发布 quiesce 指令，要求每个被纳入检查点的任务报告匹配的 quiesced 状态，快照 upper 后再发布 `continue`。这让协作的客户端可以在安全点上冻结文件状态，但不会让任意子进程变成可恢复的进程。恢复使用 `restore_logical_checkpoint(checkpoint, destination_upper, destination_preimages)`，同时恢复文件和冲突基线。机制见[执行模型](../design/execution-model.md)。
