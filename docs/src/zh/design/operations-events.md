# 操作与结果

## 执行什么

`PVisor::resolve_operation` 返回生效的 Operation，不派发工作负载。版本 2 描述 Session（`run_id`）、操作与输入（`kind`）、主体与绑定（`context`）、策略决定（`rules`）及有序执行层（`placements`）。运行时在准入阶段解析一次计划。参数和路径可能包含敏感信息。

## 执行结果

通过 `Execution::snapshot()` 查看当前状态，通过 `Execution::subscribe()` 观察变化。相邻更新可能合并。`ExecutionHandle::wait()` 返回执行结果。普通执行不发布操作事件序列。

保留存储的运行可查看 [Run Bundle](../reference/run-bundle.md)。`OperationObservation` 根据计划校验终态、逐规则计数和文件系统观察。计划描述请求的控制；观察描述执行器与驱动能够核实的情况。[完成回执](execution-model.md#execution-completion) 将结果与 Bundle 绑定。

[Gateway 捕获与回放文件](journal.md) 各有独立的所有者，两者都不能授权文件写回或重复执行命令。
