# 机器可读输出

先读取指定执行的结果，再决定接纳哪些文件。对镜像容器，[检查该代次的退出与挂载状态](#container-changes)。对原生任务，保留任务 ID 或暂存路径，避免误选最近启动的另一个任务。

对原生任务，`status --json` 报告任务状态，`review --json` 包含供审查的 Run Bundle。请核对[证据字段](run-bundle.md)。写回中断时，用 `execution.apply_id` 对照[写回历史](../guides/review-apply.md#handoff)。脚本不能将缺失的结果当作成功、将缺失的计数当作零。

下载的 JSON 样例来自历史 Linux 实测，早于 Session 控制协议 v3 与 Operation v2。可以用它们验证下方筛选条件。当前输出已移除访客协作快照，启动操作使用 `session.execute`。

## 选择合适的输出

| 命令 | 输出对象 | 适合 |
| --- | --- | --- |
| `pvisor --capabilities` | schema 1，operation 为 `capabilities` | 查询 CLI 支持的参数和组合，不探测宿主环境 |
| `version --format json` | `Client.Version`、`Client.Os`、`Client.Arch`、`Server: null` | 识别 Unix 客户端；没有 Docker Engine 服务端 |
| `info --format json` | `Containers`、`ContainersRunning`、`ContainersPaused`、`ContainersStopped`、`Images` | 查看本地清单；`Pvisor.ContainersOther` 统计未归类状态 |
| `status --json` | 状态与可选文件系统/网络摘要 | 查看存活与暂存概况；不是完整控制证据 |
| `review --json` | schema-6 Bundle 加 `review_context` | 同一审查入口；`--checkpoint ID` 选择保存的工作区 |
| `kill ./stage --json` | schema 1，operation 为 `kill` | 区分终止请求与已经停止的 Session |
| `checkpoint create/list/show/delete/gc --json` | schema 1，operation 为 `checkpoint.*` | Session 内的 workspace 与 execution checkpoint 管理 |

`review --json` 与 `--diff` 互斥。机器处理时不要解析人读审查文本。

## 容器变更 {#container-changes}

分别检查进程结果和暂存文件。以已有容器 `edit` 为例：

```bash
pvisor inspect edit | jq '.[0] | {status: .State.Status, exit: .State.ExitCode, changes: .Pvisor.Changes}'
pvisor ps -a --format '{{.Names}} {{.Status}} {{.Changes}}'
```

实验性对象 `Pvisor.Changes` 包含 `State` 和 `StageCount`。
`StageCount` 统计配置的暂存区数量：`@host` 或 `@root` 各有一个，镜像容器的每个
`:stage` 绑定挂载各有一个。`ps --format` 的 `Changes` 字段提供状态字符串，默认列不变。
命令失败也可能留下编辑，成功退出也不会自动接受变更。

如果镜像容器配置了暂存绑定挂载，`Pvisor.Changes.Mounts` 按配置顺序列出这些挂载。
每项只包含 `Destination`（传给 `review --mount` 的完整客户机路径）和 `State`。
确认退出前，各挂载状态均为 `unknown`。`@host`、`@root` 和没有暂存绑定挂载的镜像容器
不返回这个数组。例如，查找需要恢复的挂载：

```bash
pvisor inspect edit | jq -r '.[0].Pvisor.Changes.Mounts[]? | select(.State == "recovery_required") | .Destination'
```

| `State` | 含义 |
| --- | --- |
| `not_staged` | 没有暂存绑定挂载。直接写入和镜像 rootfs 变更不在摘要范围内。 |
| `staged` | 暂存区已保留，可能为空。用 `review` 列出变更。 |
| `partial` | 最近一次已提交的 apply 记录了剩余变更。 |
| `applied` | 暂存区记录显示已完成应用。 |
| `dropped` | 已丢弃剩余暂存内容，先前应用的写入仍然保留。 |
| `mixed` | 各暂存绑定挂载的已知状态不同。用 `review --mount` 指定完整的客户机目标路径。 |
| `unknown` | 暂存区状态无法确认，例如尚未启动、正在运行或缺少证据。 |
| `recovery_required` | 存在未完成的 apply 意图。保留暂存区，核对并处理后再重试。 |

摘要仅读取元数据，不扫描文件树，也不尝试恢复。汇总多个挂载时，`recovery_required`
优先于 `unknown`，其次是 `mixed`。单独操作时参见[暂存绑定挂载选择](cli.md#container-staged-binds)。
完整的 inspect 输出可能包含环境变量值和命令参数，避免将其写入日志。

## 常用查询

```bash
pvisor status --json ../stage-001
pvisor review --json ../stage-001 > ../review-001.json
jq '.safety.network_non_bypassable' ../review-001.json
jq '.filesystem.changes // [] | map({path, kind})' ../review-001.json
jq '.network.intercepted // null' ../review-001.json
jq '[.filesystem.changes[]? | select(.path != "src" and (.path | startswith("src/") | not))]' ../review-001.json
```

最后一条列出 `src` 之外的改动；空数组只证明保留的改动清单在所选范围内，不证明命令没有外部副作用。

网络计数的字段包括 `requests_seen`、`policy_allowed`、`policy_denied`、`failures`、`tcp_flows_opened`、`tcp_flows_denied` 与 `targets`。没有 `intercepted` 是未提供计数，不是“零流量”。文件访问拒绝需看 `run_observation.filesystem`；净改动需看 `filesystem.changes`，两者不能混用。

安全判定需要同时检查 schema、必需字段、执行状态、能力观察与警告；不要用 `// false` 或空数组把未知状态变成通过。

## 一个可用于脚本的判断 {#gate}

如果任务要求成功结束、文件访问与网络都受到强制控制，并且只修改 `src/`，可以用下面的检查。示例依赖 `jq`，返回零表示匹配要求，非零表示检查未通过。

```bash
jq -e '
  .schema_version == 6
  and .run.state == "completed"
  and .run.exit_code == 0
  and .safety.filesystem_read_non_bypassable == true
  and .safety.filesystem_write_non_bypassable == true
  and .safety.network_non_bypassable == true
  and (.filesystem.changes | type == "array")
  and all(.filesystem.changes[];
    .path_bytes == null
    and (.path | type == "string")
    and (.path == "src" or (.path | startswith("src/"))))
' ../review-001.json
```

按任务实际要求选择条件。比如协作代理任务不会满足强制网络这一项；需要这项边界时选择对应执行路径。检查通过后仍要运行项目测试和选择 apply 的文件，这个查询只处理上述记录字段。

`schema_version` 未识别时停止读取该版本；必需字段缺失时停止判断。网络统计 `null` 表示没有提供观察值，`0` 表示记录到的计数为零。展示改动列表可以把缺失值显示为空，但准入检查应像示例一样先验证字段类型。

## JSON schema 与命令响应结构 {#envelopes}

schema 数字属于输出格式，而非整个 CLI。`status --json` 使用 `schema_version = 3`，返回大小有界的展示摘要。其字段如下：

| 字段 | 含义 |
| --- | --- |
| `schema_version` | status 摘要契约版本，当前为 3 |
| `state` | 有效执行阶段：在线 `paused`/`cancelling`、已确认的 `hibernated`/终态，或 `unknown`；不从存活推断运行 |
| `run` | 展示身份、已存储生命周期、stage 与工作区路径；有效阶段以顶层 `state` 为准；command 最多 32 个参数，每个最多 512 UTF-8 字节，以 `command_truncated` 标记截断 |
| `live` | 布尔值，存活观察 |
| `live_execution` | owner 提供的当前 Execution 身份、状态与更新时间；只读磁盘状态时为 null |
| `execution_progress` | 排队数 `queued`、执行中计数 `in_flight` 与 `outcome_unknown`，与 `live_execution` 原子采样；没有 owner 观察时为 null |
| `checkpoint_capability` | `workspace`、`workspace_capture_requires`、`execution`、`execution_blocker` |
| `workspace_checkpoint_count` | workspace checkpoint 数量 |
| `execution` | 持久化 Session 状态、suspended head、当前 Execution，以及 checkpoint/capture/resume/fork 请求计数；没有原生交接时为 null |
| `workspace_generation` | 整数；没有 overlay 时为 null |
| `apply_batch_count` | 全部已记录批次，包括未完成的批次 |
| `apply_summary` | `committed`、`pending`、`batch_id` 和 `phase`。后两项优先显示最近的未完成批次，否则显示最近提交。旧 owner 缺少该摘要表示未知。 |
| `observations.filesystem/network` | 汇总计数、`source`（`live` 或 `durable`）、溢出计数与最多五条有界拒绝样本；不可用时为 null |
| `filesystem` | `changed_files`、`whiteouts`、`sample_paths`、`samples_truncated`；没有暂存时为 null |

基础摘要限制为 256 KiB。每条路径/目标样本最多 512 UTF-8 字节，缩短的样本带有截断标记。缺失观察表示不可用，不是零流量。详细检查点和 apply 数据见 checkpoint list/show、review 与归属记录。

审查输出在 Bundle 上增加 `review_context`：`session_id`、`execution_id`、可为 null 的 `checkpoint_id`、`workspace_generation`、`file_view`、`execution_evidence`。执行证据保留历史结果；所选文件视图会在审查时刷新，包括 apply/drop 之后。审查 checkpoint 选择它保存的文件，不会重跑任务。

`review_context.review_id` 是可选字段。把它传给 [`apply --reviewed`](cli.md#apply) 或 `drop --reviewed`
可校验暂存内容是否仍与审查时一致。检查点、已进入终态的暂存区和无法确认的改动清单
（例如有待恢复的 apply）不返回该字段。

部分接受后，应从剩余清单取得新 ID。`drop --reviewed ID --json` 成功时返回
`schema_version: 1`、`operation: "drop"`、`session_id` 和 `status`（`dropped` 或
`already_dropped`）。后者表示已有丢弃决定，不是新的批准。失败时检查非零退出码和
标准错误，不要去掉 ID 重试。

组合预览要求 `pvisor --capabilities` 返回 `apply_diff_json: true`。
不要从两个独立参数推断组合支持。使用 `apply SOURCE --path PATH --dry-run --diff --json`
在同一次持锁期间获取计划和选中路径的差异。状态为 `ready` 的预览会在版本 1 的响应中
增加 `diff` 字符串。差异正文共用 256 KiB 配额；算上跳过和截断提示，
整个字符串最多 512 KiB。空字符串不代表文件没有变化。普通 `--json` 响应、
受阻或失败的预览均不含 `diff`。预览在审批前释放锁。
`plan` 标识清单，不绑定选集。非空且就绪的预览还返回 `approval_id`。
批准后，使用相同来源和路径选择，将该 ID 传给 `--approved`。如果复核失败，请重新审查。

若缺少 `review_context.review_id`，停止操作并检查同一对象中的 `unavailable_reason`
和 `apply_summary`。若为 `pending_apply` 或 `ledger_unreadable`，保留原暂存区和目标。
`review SOURCE --history --json` 返回历史格式版本 1，含 `summary` 和 `batches`
（ID、代次、阶段及相对 `target` 的改动）。账本不可读是错误，不代表批次数量为零。

checkpoint 的成功响应都包含 `schema_version = 1`、`operation`、`session_id`：

| Operation | 额外字段 |
| --- | --- |
| `checkpoint.create` | `request_id`（可为 null）、`checkpoint_id`、`kind`、`reused`（仅 workspace）、`checkpoint` |
| `checkpoint.list` | `kind_filter`（可为 null）、`execution_blocker`、`checkpoints` |
| `checkpoint.show` | `kind`、`branch_references`、`checkpoint` |
| `checkpoint.delete` | `checkpoint_id`、`deleted = true` |
| `checkpoint.gc` | `scope`、`root`、`removed_transactions`、`execution_removed_transactions`, `published_checkpoints_deleted = 0` |

`kill ./stage --json` 对已经停止的 Session 返回 `already_stopped = true` 与已记录的 state；其他情况下返回 `state = "stopping"`、`termination_requested = true`，只确认终止请求，不表示已经退出。轮询 status 获取后续状态。

replay 等伴随命令拥有各自的输出格式。使用 [`apply --json`](cli.md#apply-results) 读取 apply 结果和恢复证据。普通 `run`、`resume`、`fork`、`drop` 不输出 JSON 成功响应。请读取 status 或 Bundle 并保留退出码。`suspend --json` 仅在检查点发布并确认原生退出后成功，返回 `schema_version = 1`、`operation = "suspend"`、`session_id`、`state = "suspended"`、`request_id`、`checkpoint_id`、`kind = "execution"` 和 `checkpoint`。不支持的 profile 向 stderr 报错，不会生成 checkpoint 成功对象。`pvisor --help` 列出当前安装中可用的命令。
