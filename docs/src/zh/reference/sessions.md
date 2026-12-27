# 容器与任务的查找和存储 {#session-storage}

用 `pvisor ps -a --no-trunc` 找到容器名和完整 ID，包括已退出但尚未删除的容器。`run IMAGE`、`run @host` 和 `run @root` 都使用这套命令。`@host` 和 `@root` 仅限 Linux。

| 你要做什么 | 使用哪个标识 |
| --- | --- |
| 查看容器元数据或日志 | 给 `inspect` 或 `logs` 传容器名或 ID |
| 审查、接受或丢弃暂存改动 | 给 `review`、`apply`、`drop` 传同一个容器名或完整 ID。镜像容器有多个暂存挂载时，加 [`--mount` 指定容器内路径](cli.md#container-staged-binds) |
| 清理已退出的容器 | 先处理待接受改动，再给 `rm` 传容器名或 ID |

审查命令优先识别已有本地路径和 `last`。如果容器名与它们冲突，改用完整容器 ID。

## 查找原生任务 {#selectors}

`spawn` 的 `--name` 是任务标签，不保证唯一。普通宿主任务不一定出现在 `ps` 里。请用任务 ID 或暂存目录定位。例如，在已配置 Codex 且支持 `--safe` 暂存的环境中，选择项目外的新目录：

```bash
pvisor spawn --safe --stage ../stage-001 -- codex
pvisor status ../stage-001
pvisor review ../stage-001 --diff
```

`status` 输出的 `id:` 是任务 ID，`stage:` 是暂存目录。脚本可从 `status --json` 读取 `run.run_id` 和 `run.stage`。运行时和旧版输出中的 Session 指这项工作的持久身份，不需要额外创建。

在暂存目录中，`last` 指向所属任务。在项目中，它选择最近一级已注册工作区里启动时间最新的任务，包括显式指定 `--stage` 后注册的任务。它不代表 `ps -a` 里的最后一个容器。

每条命令都会重新查找 `last`。如果你审查了 A，随后在同一工作区启动了 B，`apply last` 就可能选中 B。要继续处理 A，请沿用 A 的暂存目录或完整 ID：

```bash
pvisor status --review ../stage-001      # stage path
pvisor status --review run-20260102-abc  # or the task ID
```

找不到匹配的任务时，`last` 会报错。查看文件时能用的内部路径不一定能用于写回；可接受的来源见 [`apply` 参考](cli.md#apply)。

## 原生任务的存储位置 {#storage}

| 调用方式 | 存储 |
| --- | --- |
| 默认，包括 `--safe` | `~/.pvisor/runs/run-<uuid>/`；用 `PVISOR_RUN_HOME` 覆盖根目录 |
| 显式 `--stage PATH` | `PATH` 本身 |

默认根目录落在工作区下层时，pVisor 改用系统临时 Run 根，避免可写暂存出现在自己的下层里。目录结构见[项目发现](../reference/cli.md#run-项目发现)。

## 保留与清理 {#cleanup}

- 记录与暂存改动在执行后保留，直到全部合入或丢弃。
- 合入全部剩余改动或丢弃是终态：一次性的 `upper`／`work` 数据被删除，而紧凑的 Run／Overlay 元数据、`apply-ledger.json` 与 capture 产物保留。
- Linux Host `--safe` 在执行后丢弃 HOME 和 XDG 私有视图中的状态改动，不计入工作区 Run Bundle。
