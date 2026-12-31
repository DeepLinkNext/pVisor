# 捕获与回放文件

## 该看哪个文件 {#ownership}

普通运行不保留事件历史。执行结果见 [Run Bundle](../reference/run-bundle.md)。设置 `RUST_LOG=pvisor::execution=info` 可查看启动与结束诊断；日志过滤不参与完成判定。

| 文件 | 所有者与用途 |
| --- | --- |
| `.capture/events.trace.jsonl` | [Gateway](gateway.md) 记录经过它的模型流量，重建对话与调用关联 |
| `replay-events.jsonl` | [Replay](replay.md) 在运行锁保护下记录工具和续跑的起止边界 |

## JSONL 格式 {#format}

`pvisor_core::trace::TraceFile` 使用含文件身份的 `pvisor.trace/6` 文件头。后续每行包含 `position`（文件身份及从零连续递增的 `offset`）和 `event`。条目包含 `id`、`trace_id`、`observed_at_unix_ms`、`caused_by` 与 `data`。观察数据含 `domain`、`name`、`version` 与 `payload`。响应可引用请求。时间戳不能确定外部副作用的顺序。

每条记录的 `position.journal` 必须匹配文件头的 `journal`。`offset` 按记录计数，不是字节位置。`caused_by` 最多引用一个其他 ID。Core 校验引用格式，不查找被引用的记录。单个条目序列化后上限为 1 MiB。

## 写入 {#append}

![TraceFile 追加、数据同步与写入失败后的恢复路径](assets/journal-commit.svg)

一个写入方持有独占文件锁。每次调用追加一条已校验的记录并同步数据。重复调用可能追加另一条记录。写入方不维护 ID 索引或依赖图。读取已关闭的轨迹时获取共享锁。

Gateway 在 story worker 中检查已提交的 ID。Replay 持有 `run.lock`，检查工具调用和续跑边界。两项检查都由应用执行。用同一 ID 再次调用 `TraceFile::append` 仍可能产生新位置。

## 恢复 {#recovery}

打开写入方时，只能在有效前缀后截断不完整的末行。文件头不完整、完整行损坏或行长度超过 1 MiB 加 4096 字节都会报错。写入失败后应关闭所有句柄。包括 v5 在内的旧格式会被拒绝，不自动转换。

工具开始后缺少对应的结束记录或运行终态，或续跑尚未结束，Replay 都会阻止复用。使用新状态前先核对可能已发生的外部效果。不能因缺少日志消息就重试。
