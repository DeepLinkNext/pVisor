# 操作与结果

## 执行什么

用 `PVisor::resolve_operation` 可以预览任务，无需启动工作负载。实际启动时，运行时在准入阶段解析计划。排查已保留的任务时，应查阅该次执行的 [Run Bundle](../reference/run-bundle.md) 中的 `operation`。参数和路径可能包含敏感信息。

| Operation v2 字段 | 任务中的含义 |
| --- | --- |
| `run_id` | 序列化后的 Session ID。同一 Session 内的不同执行用 Execution ID 区分。 |
| `kind` | `op` 为 `session.execute`，输入为 `program`、`args` 和可选的 `cwd`。 |
| `context` | 主体、作用域、策略模式和执行器绑定 |
| `placements` | VM 任务先列出虚拟机层，运行时提供暂存区时再列出叠加层 |
| `rules` | 策略决定及其标识，如 `session.execute`、`fs.stage` 和 `net.aggregate` |

## 执行结果

用 `Execution::snapshot()` 读取当前状态，用 `Execution::subscribe()` 观察变化。相邻更新可能合并。调用 `ExecutionHandle::wait()` 获取结果后，还要检查 `ExecutionResult.completion_error`。[完成回执](execution-model.md#execution-completion) 将持久化结果与 Bundle 绑定。

排查问题时，分别核对 Bundle 的三个字段。

- `operation` 描述计划。规则出现在计划中，无法证明执行器已安装对应的控制措施。
- `executor_observations` 记录执行器实际安装了哪些控制措施。
- `run_observation` 记录执行结果和实测活动。运行时会对照计划校验这些观察值。按规则 ID 查找计数时，零表示实测为零，缺少观察记录或计数为 null 表示未知。

例如，代理允许一次请求后，建立连接仍可能失败。网络快照只向 `net.aggregate` 提供汇总计数，`succeeded` 留空。一般失败和 TCP 连接失败可能重复统计，因此失败次数取两者中的较大值。汇总计数无法说明具体命中了哪条放行规则。

[Gateway 捕获与回放文件](journal.md) 分别记录模型流量与续跑边界，两者都不能授权文件写回或重复执行命令。
