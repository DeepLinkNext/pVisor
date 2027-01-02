# Session、Operation 与 Execution

Session 在多次尝试间保留任务身份。每个 Execution 管理一次尝试的工作负载、在线控制和结果。保留存储后，调用方可以在进程退出后核验结果、审查暂存文件。

创建和查找 Session 的方法见[Session 与存储](../concepts/sessions.md)。CLI 沿用 `run-*` ID、`run.json` 与 Run Bundle 文件名。

[单节点 daemon](daemon/index.md) 通过 VM-only NativeRuntime 管理 OpenSandbox profile 的 `sb-*` sandbox。私有 supervisor 记录把 generation 绑定到原生 Session/Execution ID；sandbox ID 不是公开 Session ID。API 不实现 stage/apply、checkpoint 或 Run Bundle 导出。它嵌入原生执行，但不自动暴露下列 Session 工作流；跨主机身份属于外部编排。

![Session 的执行完成与文件结果接受分别发布](assets/session-lifecycle.svg)

## Operation：核心处理对象

Operation 描述针对 Session 的请求。`session.execute` 包含程序、参数、工作目录、生效策略和执行位置，其他操作用于控制在线 VM。Core 定义记录，运行时负责准入和执行。

Run Bundle 记录生效计划和观察结果。参见[操作与结果](operations-events.md)。

## 任务身份与存储

进程退出和重启后，Session ID 仍标识同一项任务。`status`、`apply` 和 `drop` 通过该标识选择任务。使用 `review --details` 查看 Run Bundle 与暂存改动。

Unix 镜像容器使用 `Session<ContainerProfile>`。profile 保存镜像、命令和资源配置，Docker 命令读取由 Session 生成的视图。同一所有者自动重试时会创建新的 Execution，所有者代次（owner epoch）不变。更换所有者时会更新代次，防止旧所有者为后续执行发布结果。

`wait`、已结束执行的日志和暂存挂载审查都核对所选代次的完成证据。各暂存挂载分别持有租约、写回目标和审查清单。挂载的 Bundle 记录已封存的文件改动，不提供独立的隔离证明。见[容器暂存挂载](../reference/cli.md#container-staged-binds)。Windows 原生容器与 containerd 任务各自管理存储和身份。

## Session 内的执行记录

Execution 标识由某个执行器完成的一次执行。`PVisor::start_session` 每次成功调用启动一个 Execution。pvisor 使用 `ExecutionContext` 管理本次执行的资源准备、取消、清理和终态公布；`Session` 保存跨执行的持久状态。

准入只解析一次驱动网络配置，应用分层策略后，将最终配置传入 Execution 准备。Gateway、显式代理和 VM 网络消费这份配置，不重新读取原始配置。Guest workspace overlay 要求执行器显式声明支持；执行器名称是描述性记录，不是能力判断。网络不可绕过标记由实际 VM 网络 attachment 路径决定，后端名称不作为判断依据。

Workspace fork 从逻辑检查点创建文件分支；execution fork 从支持的机器检查点恢复新 Session。两者保存来源关系，具体恢复范围由检查点种类决定。

持久 Session 服务还负责完成结果的发布。`RunningSession` 将实际 Execution join 与 `Session::finish` 交给 runtime task，前端只持有等待适配。前端等待失败或被丢弃会请求取消，已接受的完成任务在 Tokio runtime 仍存活时继续核对和发布；runtime 关闭与宿主进程退出仍有自己的恢复边界。

## Execution 执行时间线

Session 生命周期与在线 VM 控制共享一个 `Execution` owner，通过 `ExecutionContext::execution()` 或 `ExecutionHandle::execution()` 获取。状态、订阅、取消、SDK 控制和 Host 命令派发均由它负责。`ExecutionHandle` 负责等待完成。执行器直接向 `Execution` 报告启动与就绪。

准入、派发、成功、失败与完成事实通过唯一的状态转移函数；status 与待处理控制是这些事实的投影。原生副作用在状态锁之外执行，使用转移锁、模型等待仲裁与 guest idle epoch 排序。最多保留 32 个待处理控制；等待原生结果期间仍可取消。迟到的启动通知与控制响应不能撤销暂停、取消或终态发布。

待处理的 VM 控制只保存在执行 owner 的内存中。调用方停止等待后，已接受的控制仍会继续。runner 明确拒绝时保留健康状态。结果不明时阻止进一步控制，仍允许清理。owner 丢失后不会自动重试，也不会将待处理的命令移交给新 owner。

`status --json` 展示本地修订号、有界执行进度、计数与少量观察样本，不包含完整请求历史与启动计划。schema 3 详见[机器可读输出](../reference/json-output.md#envelopes)。

`Execution::snapshot()` 一起读取状态和进度，`subscribe()` 在转移锁下发布同一个 `ExecutionSnapshot`。本地查询无需建立 socket 连接。等待协调器复用 Execution 的取消 token。无法释放的自动暂停和不明结果会触发取消。

`Session` 负责跨 Execution 的持久阶段，状态字段私有，捕获、恢复、完成与终结均应用带类型的转移。存储模块负责获取 lease 并持久化结果。普通记录读取与持锁恢复共用唯一的完成投影；迟到回执不能覆盖恢复后的后继，也不能恢复已撤销的继续执行权。查询模型统一生成有效 `state`，CLI 文本与 JSON 只负责渲染，不再从存活推断运行。`paused` 表示在线 VM 暂停，`hibernated` 表示原生终止已确认。

启用实例控制时，一个宿主实例控制 socket 服务于一次 Execution。同进程的查询、工作区 inspect 与执行捕获直接调用已注册的 owner。owner 使用唯一的有界 inspect 挂载表，并在清理可写工作区之前关闭挂载。已接受的捕获任务在前端超时后继续运行，请求回执、Session 锁与 suspended head 的终止确认保持有效。

## Execution 完成协议 {#execution-completion}

保留存储的 Execution 使用 `completion.json` 确认执行结果。回执包含 `ExecutionResult` 和已保存 Bundle 字节的 BLAKE3 摘要，并校验 Session／Execution 身份、终态、退出码及起止时间。Execution 和 Session 记录的状态是这份结果的投影；单独看到终态字段、Bundle 文件或进程退出，都不足以确认完成。

对保留存储的原生任务，`ExecutionContext` 按以下顺序收尾。

1. 停止受管理的写入者，清理附件并核对观察；暂存文件按 stage 合同同步和 seal。
2. 保存 Bundle，将收尾阶段已知的结果、观察和警告固定下来。
3. 将终态写入 `run.json` 并清除 `live_control`，随后依据已保存的 Bundle 提交 `completion.json`。
4. 更新在线 Execution 快照。对托管任务，运行时等待 Execution 结束，再更新关联 Session 的状态。

即使命令成功退出，写入回执失败也可能导致提交结果不明。检查 `ExecutionResult.completion_error`，取得原 Execution 的租约并核对记录后再操作。实时状态显示已结束或日志中出现完成信息，都不足以消除这种不确定性。

owner 退出且 Execution 不再被持有时，读取与恢复检查回执。回执有效则按其结果核对执行记录和仍指向该 Execution 的 Session；已经推进到后续 Execution 或撤销恢复权的 Session 不被旧结果覆盖。缺少回执时保留 stage 并显示 Unknown；`review` 不提供未确认的执行结果，`apply`、`drop` 和需要已停止状态的捕获拒绝执行。损坏、摘要不符或身份不匹配返回错误，不能改写记录来制造成功。

文件写回、快照发布、可选轨迹与外部服务各有独立的提交点。内存运行没有这份磁盘回执。读取时要求版本与[记录与版本矩阵](records-and-versions.md#execution-records)一致，不迁移旧格式。响应丢失后的处理见[失败语义](failure-semantics.md#reconciliation)。

源码入口：`pvisor/src/execution_context/lifecycle.rs`、`runtime/execution/mod.rs`、`runtime/completion.rs`、`runtime/registry.rs` 和 `runtime/session_service/views.rs`。`completion.rs` 的测试覆盖重复提交、身份与摘要校验、缺失回执和状态投影；平台与进程故障覆盖须单独验收。

## Effect：执行带来的后果

### 沿记录追踪一次执行 {#result-boundaries}

假设工具修改了代码和依赖锁文件，一起测试后退出。审查者只保留代码。每个决定都要核对相应的身份和证据：

| 要回答的问题 | 核对什么 | 什么会改变适用范围？ |
| --- | --- | --- |
| 这次执行确认结束了吗？ | 保留存储的原生 Execution 核对回执及匹配的 Bundle；镜像容器核对所有者为指定代次发布的结果。 | 重启会选择新的 Execution，单凭容器名无法识别原来那次执行。 |
| 审查了哪些文件？ | 指定工作区或挂载的暂存清单及审查 ID。 | 部分写回会改变清单，需重新审查剩余内容。 |
| 审查者选了哪些路径？ | 包含请求路径和必要路径的预览；分步审批时还要核对选区 ID。 | 扩大选区需要重新确认。预览不预留目标。 |
| 哪些内容进入了项目？ | 写回批次、阶段和目标的实际内容。 | 可能写入后才丢失响应；其他编辑器也可能随后修改目标。 |
| 通过测试的是哪个版本？ | 这次测试的命令、环境和文件视图。 | 只接纳代码的项目缺少参与测试的锁文件，需要单独复测。 |

各类证据由谁持有，见[记录与版本矩阵](records-and-versions.md#ownership)。[版本化执行提案](../community/roadmap.md#versioned-execution)希望为**写回前**构造的候选状态提供可复用的身份。

对暂存文件，当前支持的处理流程是：

```text
运行 → 确认完成 → 审查 → 写回选中文件 → 检查目标 → 审查剩余改动 → 应用或丢弃
```

确认命令非零退出后，暂存文件仍可能有用。调用方单独执行目标检查。[写回中断](../guides/review-apply.md#handoff)时，先核对批次再决定是否丢弃候选。drop 不会撤销已写回的文件。

网络请求和外部服务修改也是执行后果，但文件暂存不会把它们延迟到审批后，也不会回滚它们。

## Checkpoint：文件系统快照

默认 `fork --state workspace` 对已停止的暂存任务的 upper 层创建快照。检查点保留暂存文件、原像记录中的冲突基线和来源关系，不保存进程内存、外部服务状态，也不冻结所有 lower 层。快照内容同步落盘后才发布 manifest。嵌入式调用方通过 `restore_logical_checkpoint(checkpoint, destination_upper, destination_preimages)` 同时恢复文件和冲突基线。

原生 VM 的 `checkpoint --kind execution` 则封存 CPU、RAM、设备和文件系统的一致执行点。`suspend` 以原 VM 的终止回执确认暂停，`resume` 保留 Session ID、生成新 Execution；execution fork 创建新 Session 和独立写入层。暂停状态下 apply/drop 不可用，须先 kill 撤销恢复权。支持的 profile 与兼容性限制见 [CLI 参考](../reference/cli.md#full-vm-execution-checkpoints)。

操作步骤见[审查与应用](../guides/review-apply.md)，执行保证见[能力与证据](../concepts/capabilities-and-evidence.md)。
