# 排查一次 Run

排查镜像容器时，先确认容器是否启动，再查看主进程日志。把 `worker` 换成容器名或 ID：

```bash
pvisor ps -a
pvisor logs worker
pvisor inspect worker
```

若容器未创建，先检查 [VM 支持](../start/installation.md#docker-prerequisites)和镜像访问权限。`--rm` 会在退出后删除容器；需要排障时请去掉它。使用[暂存挂载](../reference/cli.md#container-staged-binds)时，退出后用 `pvisor review worker --files` 查看改动。容器成功退出不表示已写回文件。

排查原生任务时，先查看 Run Bundle，核对请求的边界、实际安装的机制和警告，再决定是否调整参数重试。

## 先做三个只读检查

在运行命令的项目目录中执行。若使用了显式 stage，将示例中的 `last` 替换为该路径；[容器与任务的查找和存储](../reference/sessions.md)说明如何重新定位任务：

```bash
pvisor status last
pvisor inspect --files last -- git status --short
pvisor status --review last
```

`status` 显示任务是否还在运行。`inspect --files` 在任务的只读文件视图里运行命令。把输出和原项目里的 Git 状态对照，就能看出哪些改动还在暂存区。写回或丢弃之前，用 `status --review` 查看 Run Bundle 里的执行记录和证据。

## Agent 直接修改了项目

先检查启动命令是否使用 stage：

```bash
pvisor spawn --stage ../stage-task-001 -- AGENT_COMMAND
```

宿主执行器默认能看到宿主文件系统。没加 `--stage` 时，改动直接写进项目，事后无法再挑选哪些文件写回。要限制可访问的文件，用 `--filesystem sandbox`；要在写回前审查改动，加上 `--stage`。如果已经启用暂存，先核对记录里的暂存路径和执行器警告，再重新运行。

## 请求的 capability 没有被强制执行

命令行参数只说明你请求了哪些限制。打开 Run Bundle，按[能力与证据](../concepts/capabilities-and-evidence.md)核对执行器实际启用了哪些机制。例如，程序可以绕过协作式网络代理直接建立连接，不能靠代理阻断所有出站流量。

## stage 为空或出现了错误文件

先检查命令工作目录和 stage 路径：

```bash
pvisor inspect --files last -- pwd
pvisor inspect --files last -- git status --short
```

Agent 看到的文件树可能和项目目录不同。写到这棵文件树之外的改动可能被记为外部操作，也可能超出执行器的支持范围。把暂存区放在项目目录外，按完整的暂存路径查找任务。只比对文件名容易选错目录。

## capture 输出缺失

有执行记录，不代表录下了模型请求。先确认任务已经结束、Run Bundle 可以读取，再检查是否开启了流量捕获，以及 `--record-destination` 指向哪个目录。

目标目录为空时，按[模型流量捕获步骤](capture.md)检查代理或 base URL 配置，再启动新任务。Run Bundle 用于核对执行结果；启用 capture 后，模型请求和响应记录在 Gateway Journal 中，查找时使用捕获目录。

## 提交 issue 前

请说明你希望限制什么、Run Bundle 记录了哪些机制，以及实际发生了什么。附上 pVisor 版本、操作系统、执行器、完整命令和相关的 `status`、`status --review` 输出。提交前，删掉命令和输出里的凭据及私有工作区内容。
