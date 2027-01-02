# 暂存与审查文件改动 {#apply}

<span id="staging-and-apply-semantics"></span>

镜像容器有独立内核，但使用 `:rw` 挂载时，Agent 仍能直接修改你的文件。在 Linux 上，若需要 Agent 先编辑和测试，再由你决定是否写回，请使用 [`:stage` 挂载](../start/first-run.md#docker-stage)。只需读取时用 `:ro`。

## 限定访问与修改范围 {#access-scope}

OverlayCore 提供受管理的文件视图，文件策略定义只读输入、可写路径和禁止访问的内容；执行器负责限制进程绕过该视图访问宿主文件。具体隔离范围取决于所用执行器，见[执行器边界](../security/executor-boundaries.md)。

暂存用于隔离候选改动，不能单独替代访问控制。按任务配置访问范围，见[文件策略](../guides/policies/files.md)。

## 从暂存到接受改动 {#candidate-changes}

文件改动按 **Stage → Review → Apply／Drop** 的流程处理。Linux 上的 `run @host` 不启动 VM，自动暂存工作区写入。
旧入口 `spawn` 需用 `--safe` 或 `--stage` 开启工作区暂存。在 Linux 上，[`pvisor run @root`](../reference/cli.md#run-host-tools)
保留整个 guest 文件系统的改动，普通 `apply` 仍只写回记录的项目范围。

| 操作 | 作用 |
| --- | --- |
| **Stage：暂存改动** | Agent 读取基础文件，将修改保存在私有写层；后续工具调用能读到这些修改，写入不会直接改动目标工作区。执行成功、失败或被终止，都不会自动接受候选改动。 |
| **Review：审查改动** | 查看新增、修改和删除，以及执行结果、实际生效的控制与警告，决定接受哪些文件。审查本身不改变目标工作区。 |
| **Apply：接受改动** | 检查冲突后，将全部或指定路径的候选改动写入目标工作区；未选中的改动继续保留，可以分批接受。 |
| **Drop：丢弃候选** | 丢弃剩余的未接受改动；已丢弃的候选不能再 Apply，已接受的改动也不会因此撤销。 |

工具测试的是**暂存视图**。审查者从中选择改动。**写回后的项目**包含接纳的批次（包括必要路径）和宿主上的其他文件。两者可能不同。丢弃剩余候选前，先[检查实际保留的内容](../guides/review-apply.md#check-selection)。

对于支持分叉的原生任务，如需尝试其他方案，请在接纳或丢弃候选之前[保存工作区检查点并分叉](resource-reuse.md#state-scope)。

<a id="staging-semantics"></a>
<a id="_1"></a>

## 文件改动的处理规则 {#file-change-rules}

| 规则 | 说明 |
| --- | --- |
| 净变化展示 | 审查呈现最终的净新增、修改和删除；创建后又删除的临时文件不出现，重命名显示为删除加新增。 |
| 文件属性保留 | 合入不仅处理文件内容，也保留可执行位与符号链接目标，不将符号链接展开成目标内容；平台例外见下方限制。 |
| 分批与重复应用 | 选择性 Apply 接受所选路径及其子树；分批接受全部改动与一次全部 Apply 的结果一致，重复 Apply 已接受路径不产生额外改动。路径依赖见[选择性应用规则](../guides/review-apply.md)。 |
| 冲突与路径边界 | 所选范围内发现冲突时，在写入前拒绝该批次；未触碰路径的外部修改不阻止合入。目录删除会检查外部新增，路径被替换为指向工作区外的链接时拒绝越界写入。 |

<a id="_2"></a>
<a id="不可逆的部分"></a>

## 适用范围与限制 {#scope-and-limitations}

- 工作区暂存不覆盖远程 API 调用、数据库写入或已发出的消息等外部影响，也不保护通过 `--mount SOURCE:write` 显式共享写入的宿主路径。
- Apply 是对目标工作区的实际写入，不能通过 Drop 回滚。
- 多文件 Apply 对外部编辑器不是原子操作，应用期间应停止其他写入者；中断后的恢复与冲突处理见[审查并应用改动](../guides/review-apply.md)。

HOME、VM 根目录等其他位置的写入见[暂存与存储](../reference/cli.md#暂存与存储)；macOS 符号链接等平台行为见[已知限制](../security/known-limitations.md)。

完整的 Stage／Apply／Drop 行为，包括全部 Apply 与直接运行的结果对照，见[语义规格（未审核草稿）](../cases/06-stage-apply.md)；用例验证与人工审核的区别见[测试与 Scrut](../community/testing.md)。
