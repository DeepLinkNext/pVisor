---
description: 审查暂存任务的文件改动，按路径选择性应用，并通过恢复记录处理 preimage 冲突。
---

# 审查并应用改动

在 Linux 上，用[项目暂存挂载](../reference/cli.md#container-staged-binds)或 `@host` 运行容器，退出后用 `pvisor ps -a --no-trunc` 查找完整 ID。示例用 `edit` 代指容器。若有多个暂存挂载，每一步都用 `--mount` 指定同一个容器内路径。

先停止其他写入进程，审查清单和差异，接受一批改动，再复查剩余内容，决定保留还是丢弃。每个审查 ID 覆盖**整个暂存区**，不只包含显示的文本或打算接受的路径。

```bash
pvisor review edit --diff
```

人工选择可以用 `pvisor apply edit`，确认前核对最终预览和必要依赖。分多条命令操作时，按下文传递审查 ID。不要在已有批准下自动刷新 ID。

如果使用原生任务，请在项目目录中启动 Agent：

```bash
task=$(mktemp)
printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
pvisor run --config "$task" --stage ../stage-001 -- codex
pvisor review ../stage-001 --diff
pvisor inspect --files ../stage-001 -- git status --short
```

不传 `--stage` 时，`--safe` 把工作区改动保留在任务存储中；需要指定位置时，用 `--stage PATH`，放在项目外，且每次 Run 使用新目录。

`last` 解析当前工作区最新的任务。使用了 `--stage` 时，用该路径代替 `last`。`review --details` 展示证据和改动，`inspect --files` 在只读视图中执行检查命令。见 [容器与任务的查找和存储](../reference/sessions.md)。

## 分批应用

分步审批时先用 `pvisor review edit --details --diff` 核对差异，再在 Bash 中粘贴该次 `apply` 建议命令中的 ID。自动化程序应从已审查的同一份 `review --json` 输出中保留 `review_context.review_id`，缺失时停止。

```bash
read -r -p 'Review ID: ' REVIEW_ID
pvisor apply edit --reviewed "${REVIEW_ID:?}" --path src --dry-run --diff
```

核对写回目标、选中改动和必要依赖。复制预览中的 **Selection ID**（不是清单 ID）。
若缺失则停止。批准后，使用该 ID 和相同选择条件执行：

```bash
read -r -p 'Selection ID: ' APPROVAL_ID
pvisor apply edit --approved "${APPROVAL_ID:?}" --path src --json
```

检查退出码、`status`、`execution` 和 `remaining`。部分接受后旧 ID 失效。下一批操作需要重新审查。计划过期时不要去掉校验重试。

每个成功批次写入原工作区，只消费本次选中的改动。其余改动继续保留，之后可以再次应用。不透明目录和硬链接组存在依赖时，必须一起选择。

应用前，pVisor 将目标与记录的原始状态比较；递归删除和目录替换还会检查已记录的子路径。覆盖范围内的文件被其他进程改动后，apply 报冲突，避免覆盖新内容。

应用期间应停止其他写入者：这些检查不能让多文件更新相对于外部编辑器成为原子操作。每条保证对应的语义规格见[暂存与 apply 语义](../concepts/staging.md)。

`apply-ledger.json` 持久记录批次进度，用于中断后的恢复。恢复只接受与预期结果一致的已应用内容；目标出现其他变化时仍然报错。重试前先检查冲突并保留外部改动。

`apply --json` 返回 `execution.recovery_required` 时，保留暂存区与 ledger，用 `apply_id` 关联该次操作。已应用数量缺失或 ledger 未确认，表示响应中缺少经验证的写入结果。重试或丢弃暂存区前先核对原批次。

## 接手中断的批次 {#handoff}

先停止其他写入进程，保留目标、暂存区和原始响应，再检查：

```bash
pvisor status edit --json
pvisor review edit --history
pvisor review edit --json
```

`completed` 指工作负载结束。用回执的 `execution.apply_id` 找到批次，按路径核对原始基线、
提案与当前目标。路径相对输出中的 overlay 目标目录。账本不能证明文件当前内容。

| 阶段 | 接班人可以确认什么 |
| --- | --- |
| `prepared` | 意图已记录，可能有部分路径已写入，不能推断为零。 |
| `target_applied` | 目标写入已记录，清理或收尾尚未完成，不要重复执行。 |
| `committed` | 该批次已提交。继续前核对实际文件和单独的清理警告。 |

如有未完成的批次、账本不可读或此前返回 `recovery_required=true`，不要手改账本、重试、
丢弃或删除。将批次 ID、历史、原始响应和妥善保护的证据副本移交维护者。
核对不代表可以自动修复。审批交接见 [CI 指南](ci.md#approval)。

## 丢弃剩余改动

部分接受后，核对宿主文件并用 `pvisor review edit --files` 复查**全部**剩余路径。
在终端用 `pvisor drop -i edit` 确认完整清单；直接回车取消，输入 `y` 再回车丢弃。已全部接受时跳过丢弃。

如果要分步审批，请在审查中显示带校验的命令：

```bash
pvisor review edit --details --diff
```

只有确定要丢弃所有剩余内容时，才使用 `drop` 建议命令中的**新 ID**：

```bash
read -r -p 'Remaining review ID: ' REMAINING_ID
pvisor drop edit --reviewed "${REMAINING_ID:?}" --json
```

确认命令成功退出，且 `status` 为 `dropped` 或 `already_dropped` 后再删除容器。ID 不匹配或存在未完成的写回时，拒绝新的丢弃决定。若已持久化丢弃决定，可用同一 ID 重试以继续清理。普通 `drop` 仅在输入和输出都是终端时询问；重定向输入或输出或指定 `--json` 时必须提供 `--reviewed ID`。

丢弃只移除尚未应用的暂存改动，不能撤销已应用批次、网络调用或其他外部影响。想在丢弃前保留当前状态、换个思路继续，见[逻辑检查点与分叉](fork-checkpoint.md)。

## 审查顺序与预期结果

先确认任务已停止，再按以下顺序读记录：结果与退出码 → 实际文件/网络边界和警告 → 拒绝或失败的访问 → 净文件改动。允许规则和捕获记录不能代替强制力证据。

```bash
pvisor review --details --diff ../stage-001
pvisor inspect --files ../stage-001 -- git diff -- src
pvisor apply ../stage-001 --interactive --path src
pvisor review --details ../stage-001
```

成功的选择性 apply 后，宿主 `src` 应出现所选改动，审查清单里其他未应用路径仍保留。只看 `changed_files` 不能判断改动质量；文本 diff 有总字节数和单文件大小限制，二进制文件或被截断的内容需另行检查。

## 冲突后怎么处理

遇到冲突时先保留当前工作区和 stage，不删除原像或手改 ledger。比较宿主当前文件、暂存文件与原任务要求，决定保留哪一份。要把两边的改动合在一起，应在新的任务或常规 Git 工作流里明确解决，再重试；pVisor 不会自动做三方合并。

drop 前记录最终决定。已 apply 的批次不能被 drop 回滚；全部 apply 或 drop 会清理一次性暂存数据，所以需要 fork 时应先 fork。
