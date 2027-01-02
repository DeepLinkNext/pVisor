---
description: 审阅暂存区的文件差异，只写回选中的文件，并在操作中断后核对哪些改动已进入项目。
---

# 审查并应用改动

只写回你需要的文件，其余改动留在暂存区。如果上次写回中断，请先[核对原批次](#handoff)。
在确认哪些文件已进入项目之前，不要重新写回或丢弃暂存区。

## 找到要审阅的改动 {#review-source}

以下示例使用[当前构建](../start/installation.md#verify-installation)和已停止的 Linux 容器 `edit`。
如果还没有待审阅的改动，可以[用 Alpine 创建两个候选文件](../start/first-run.md#docker-stage)。

- **Linux 暂存挂载或 `@host`：** 用 `pvisor ps -a --no-trunc` 找到容器。
  将下文的 `edit` 换成同一容器名或完整 ID。如果有多个[暂存挂载](../reference/cli.md#container-staged-binds)，
  每条命令都要用 `--mount` 指定同一个容器内路径。
- **Mac VM 工作区或原生任务：** 把容器名换成暂存目录路径，例如 [`../stage-vm`](../start/first-run.md#macos-stage)。
  不要对这个路径执行 `pvisor rm`。

先停止其他写入进程。检查文件清单里有没有删除文件或替换目录的操作，再阅读差异。
即使差异显示不全，每个审查 ID 仍覆盖**整个暂存区**。

```bash
pvisor review edit --files &&
pvisor review edit --diff
```

交互式审阅用 `pvisor apply edit --interactive`。选择文件后，按 `d` 预览目标和必要路径，
按 `y` 确认或 `q` 取消。确认写回后，[复测实际保留的文件](#check-selection)。
如果审批分多条命令完成，请[分别传递两个 ID](#batch-approval)。

??? note "可选：为 Linux 原生任务指定暂存目录"

    在可信 Git 项目中，先准备 [Host 暂存环境](../start/installation.md#local-prerequisites)
    并[配置 Codex](agents/codex.md#run-codex)，再选择一个项目外的新目录。调用可能消耗模型额度。

    ```bash
    task=$(mktemp) &&
    printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task" &&
    pvisor run --config "$task" --stage ../stage-001 -- codex
    ```

    确认任务停止后，用 `../stage-001` 替换下文的 `edit`。
    不指定 `--stage` 时，`--safe` 把改动保留在任务存储中。`last` 指向当前工作区最新的任务，
    新任务会改变它的指向。详见[查找指定任务](../reference/sessions.md)。

<span id="分批应用"></span>

## 分批应用 {#batch-approval}

**审查 ID** 标识完整清单，**选区 ID** 标识你准备批准的那次写回。不要在已有批准下自动刷新这两个 ID。

用 `pvisor review edit --details --diff` 核对差异，再在 Bash 中粘贴该次 `apply` 建议命令中的 ID。
示例选择 `src`，请在两条命令中使用相同的实际路径。自动化程序应从已审查的同一份 `review --json`
输出中保留 `review_context.review_id`，缺失时停止。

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

## 复测实际接纳的改动 {#check-selection}

假设工具改了 `src/main.py`、`requirements.txt` 和一个测试，三项一起跑时测试通过。若只接纳 `src/main.py`，项目仍使用原来的依赖和测试。先前通过测试的是另一组文件。

| 时点 | 检查什么 | 检查不通过怎么办 |
| --- | --- | --- |
| 确认前 | 核对预览和必要路径。检查代码是否还依赖选区外的依赖清单或数据结构变更。 | 取消并重新选择。文件系统预览无法判断应用依赖。 |
| 批次确认写回后 | 将实际文件与选区对照。在可信的执行环境中针对目标项目复测，不要挂载剩余暂存内容。 | 保留已写回的文件和剩余候选供排查。`drop` 无法撤销这次写回。 |
| 清理前 | 核对剩余清单和测试结果，包括跳过的检查。 | 如果还需要其他文件或无法确认写入结果，保留暂存区。 |

`apply` 不会运行测试套件。[交互式 Codex 委派](agents/codex.md#codex-vm)可在**写回后**提供全新 VM 复测。只要副本时，可以[导出](../reference/cli.md#export)选中的产物；单独导出不会重建整个项目，也不代表批准写回。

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
