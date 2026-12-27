# 逻辑检查点与分叉

工作区分叉保留当前文件提案，用新命令尝试另一种做法。先确认父任务是已停止、且启动策略可重建的 host 任务，父子 stage 位于同一文件系统，并且尚未全部 apply/drop 清理暂存数据。VM/container 或带 Gateway 路由的任务不支持这条工作区分叉路径。

满足这些条件后，可以分叉出一个新任务，让 Agent 换一种方式继续：

```bash
pvisor fork last -- codex
```

分叉后，`last` 可能指向子任务。要再次从同一个父任务分叉，请使用[父任务的完整 ID 或暂存目录](../reference/sessions.md#selectors)。

## 行为

- `fork` 要求源任务已停止，先为它的暂存文件系统创建逻辑检查点，再启动子任务；
- 子任务记录与源任务的来源关系，源任务的暂存改动不受影响，仍可单独审查、应用或丢弃；
- 传入 `--checkpoint ID` 可复用已有的逻辑检查点；
- 省略 `--` 之后的命令时，子任务沿用源任务的命令。

## 检查点保存什么

| 保存 | 不保存 |
| --- | --- |
| 暂存工作区的上层（upper） | 进程内存与运行状态 |
| 首次修改时记录的冲突基线 | 外部服务状态、已发生的网络调用 |
| 与源任务的来源关系 | 所有底层宿主文件的不可变副本 |

子任务从这份文件改动启动新命令，原进程的内存不会继续。快照内容同步落盘后才发布 manifest。需要继续 VM 执行状态时，使用另一种[execution checkpoint](../reference/cli.md#full-vm-execution-checkpoints)，并检查对应 profile 的支持条件。

## 嵌入式 API

嵌入 pVisor 的宿主可以调用 `RunHandle::checkpoint`：pVisor 通过 AgentCtl 发布 quiesce 指令，要求每个被纳入检查点的任务报告匹配的 quiesced 状态，快照 upper 后再发布 `continue`。这让协作的客户端可以在安全点上冻结文件状态，但不会让任意子进程变成可恢复的进程。恢复使用 `restore_logical_checkpoint(checkpoint, destination_upper, destination_preimages)`，同时恢复文件和冲突基线。机制见[执行模型](../design/execution-model.md)。
