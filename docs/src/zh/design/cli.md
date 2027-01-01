# pVisor 命令模型

`pvisor run [OPTIONS] IMAGE [COMMAND] [ARG...]` 沿用 Docker 的参数顺序。每个镜像容器使用独立 VM。在 Unix 上，同一个解析器也接受 `@host`、`@root` 和[文件输入](../reference/cli.md#run-task)。目标之后不再解析选项。查找容器失败不会触发宿主执行。身份与职责见[执行模型](execution-model.md)。

## 选择执行路径

`SessionConfig.task` 对应 TOML 的 `[run]` 表。配置文件必须显式传入。

在 Linux x86_64/KVM 上，无目标简写与 `run @root` 共用默认断网、暂存写入的 VM 路径。两者都使用实时宿主根目录，能读取其中可读的凭据，均不回退到宿主执行：

```bash
pvisor -- /bin/pwd
pvisor run @root /bin/pwd
```

原生任务可用 `pvisor run --config FILE -- COMMAND`。在根命令的 `--` 前加原生任务参数会被拒绝，不会从 VM 切换到宿主。

`--stage PATH` 将 changeset 保留在指定目录。普通 host Session 省略时直接写入工作区；
`--safe` 默认保留工作区暂存改动，生命周期见 [暂存与存储](../reference/cli.md#暂存与存储)。选中的 host 或 VM Provider 会在
Run Bundle 中分别记录实际 capability 与限制。

常用控制按目的分组：

| 目的 | 选项 | 结果 |
| --- | --- | --- |
| Filesystem | `--safe`、`--stage`、`--mount SOURCE[:TARGET]:read\|stage\|write`、`--access PATH-GLOB:deny\|warn` | 按需暂存改动并声明路径权限 |
| Runtime | `--vm`、`--rootfs` | 选择 VM 或在 TOML 中设置 `run.executor`；rootfs 不选择执行器 |
| Network | `--overlaynet-deny-all`、`--overlaynet-allow`、`--overlaynet-limit` | 请求 deny、allowlist 或限速策略 |
| Gateway | `--gateway-mode` | 用 `[[gateway.routes]]` 配置模型路由，不记录对话 |
| Limits | `--timeout`、`--memory`、`--max-processes`、`--max-open-files` | 在 Provider 支持时限制 Execution |
| Configuration | `--config`、`--spec`、`--name`、`--pass-env` | 提供 SessionConfig 或准备好的 SessionSpec、身份和显式环境变量 |

Provider 选择不会改变 Session 契约，只会改变各 capability 维度的 enforcement 机制；最终
Evidence 会分维度记录。

## 查看并决定

在 Linux 上选择尚无 `result.txt` 的项目，并在项目外指定一个新暂存目录。以下命令不会把文件写回项目。

```bash
task=$(mktemp)
printf '[run]\nexecutor = "host"\n' > "$task"
pvisor run --config "$task" --stage ../stage-demo -- /bin/sh -c 'printf "ready\n" > result.txt'
pvisor review ../stage-demo --diff
pvisor inspect --files ../stage-demo -- cat result.txt
pvisor apply ../stage-demo --path result.txt --dry-run --diff
```

`review`读取历史 Bundle 并重新检查当前暂存内容。`inspect --files` 在只读视图中执行命令。最后一条命令预览写回结果。

确认接受该文件后，去掉最后一条命令中的 `--dry-run --diff` 再执行。其他暂存改动会保留。要丢弃待处理的改动，可运行 `pvisor drop -i ../stage-demo`。写回和丢弃都要求任务已确认停止。丢弃改动后仍保留任务记录和检查点。

## Checkpoint 与 Fork

`fork` 默认先为已停止 Session 的文件系统创建逻辑检查点，再启动子 Session（检查点范围见[执行模型](../design/execution-model.md)）：

```bash
pvisor checkpoint create last --request-id before-refactor --json
pvisor checkpoint list last --json
pvisor fork last --state workspace --stage ../stage/branch -- codex
```

创建工作区检查点前，须先停止暂存任务。

## 配置优先级

`--config` 加载 TOML `SessionConfig`，替代个人 Agent 默认配置。`--` 后的命令替换
`run.command`。CLI 先确定实际程序、执行器和 Gateway 路由，再直接向 `SessionConfig`
应用安全预设。显式 CLI 选项优先于预设和文件默认值。文件规则默认追加，除非显式清空。
只有 `--vm` 可以覆盖 `run.executor`（默认 `host`）。
镜像、rootfs 和资源选项只配置已选定的执行器。

`--spec` 接受准备好的 JSON `SessionSpec`，不参与配置合并。必须指定 `--result-file`，
另可指定 `--stage`。

公共工作流保持简单：启动 Session，检查 Evidence，然后明确决定 staged effect 的去向。Provider
行为见[执行环境](../guides/executors/index.md)，完整选项见 [CLI 参考](../reference/cli.md)。

## 核心命令与服务边界

内置命令 `pvisor daemon` 使用同一个可执行文件为管理器、内存池、缓存 worker 和 VM supervisor 启动独立进程。普通任务不依赖常驻服务。`pvisor agent` 和 `pvisor replay` 分别将请求交给同目录下的 `pvisor-agent` 和 `pvisor-replay`。命令和参数见 [CLI 参考](../reference/cli.md)或 `pvisor help COMMAND`。

| 职责 | 入口 |
|---|---|
| 任务生命周期与分支 | `run --config`、`status`、`kill`、`suspend`、`resume`、`fork` |
| 查看、审查与接受文件变化 | `inspect --files`、`review`、`apply`、`drop` |
| Session 不可变检查点 | `checkpoint` |
| 轨迹回放 | `replay` |
| 本机 sandbox 生命周期 | `pvisor pull` / `daemon start --sandbox-server --sandbox-image` 与 OpenSandbox/E2B 部分协议 API |
| 不可变镜像缓存 | Rust CacheClient; `pvisor daemon start --cache-server` |
| 可选 daemon 自有共享页 | 本地运行用 `pvisor daemon start --memory-pool`，沙箱部署用 `pvisor daemon start --sandbox-server --memory-pool` |

用 `status` 查询生命周期，用 `review` 审查改动和证据。Session 操作直接使用顶层命令，没有 `session` 命令层。

原生执行状态捕获、恢复和存储管理使用 Session 命令，能力由实际 VM profile 决定。解析器会在创建 Session 或启动工作负载之前拒绝未知命令。

```bash
pvisor daemon --help
pvisor image publish --help
pvisor daemon start --help
```

Sandbox 生命周期及可选池所有权直接调用 `pvisor daemon`。缓存和 replay 仍独立于 Session 命令；replay 伴随程序查找会明确报告工具缺失。Daemon CLI 构造原生 VM 运行时并派发 supervisor，同步内部 VM 派发先于 Tokio。调用方持有的 VM 必须显式登记后才由独立压力服务管理，见[受管容器内存](../guides/infrastructure/lifecycle.md#container-memory)。打包不暴露 staging/checkpoint API，也不自动获取 node 资源。

工具来自静态表，只查可信安装目录，不搜索 PATH 或执行 discovery。安装目录与可执行文件归当前用户或 root 所有，不得 group/world 可写，拒绝符号链接。Unix `exec` 保留参数、stdio、信号和退出码；子命令自己的 `--help`/`--version` 原样转交，工具不能覆盖 Session 命令。Sandbox 部署与原生资源预算见 [daemon 架构](daemon/index.md)与[运维](daemon/operations.md)。

默认构建不包含 Gateway。使用 `--features gateway` 启用模型路由；wheel 构建启用该 feature。
未启用时，普通显式代理仍由 OverlayNet 授权与转发，CLI 拒绝 `--gateway-mode route`。

`spawn` 启动终端前端和一个 Session owner。活控制通过记录中的私有 socket 在 owner
内执行；已停止 Session 的操作在调用方持有 `session.lock` 时执行。普通命令从 Session
发现端点。`--vm-socket` 是调试覆盖，要求同时提供两个显式身份参数。
Live VM flags 仍是子命令局部选项；pause/offload 互斥，`--vm-ram-file`
要求 offload。活 resume 继续同一 Execution；已停止 Session 的 resume 恢复封存
检查点。见 [CLI 参考](../reference/cli.md#vm-instance-control)。

嵌入调用方通过 `ExecutionHandle::execution()` 查询或订阅状态、请求取消，通过 `ExecutionHandle::wait()` 等待完成。参见 [Session 控制](architecture.md#session-control)与[操作和结果](operations-events.md)。
具体执行与终态处理见[核心架构](architecture.md)，记录与失败语义见 [操作与结果](operations-events.md)。


工作区和原生 VM 执行状态的保存与恢复见 [Session 检查点支持范围](session-checkpoint-cli.md#10-当前实现与验收边界)。[完整环境快照](environment-snapshot.md)说明存储 SDK 的职责。

帮助、版本和 doctor 查询返回时不输出 startup 日志。执行命令仅在解析完成后、
派发 Session 请求前打出 `process.entry` 和 `cli.parsed`。标记名称不代表已测量
完整的进程入口或参数解析开销。

## 实现职责 {#implementation-ownership}

在 `apps/cli/src/` 下，`host/protocol.rs` 定义类型化启动消息，
`session/live_vm.rs` 校验 live VM 选项。`host/frontend.rs` 按记录路由请求，
并启动 `host/owner.rs` 中的 owner。`host/process.rs` 管理进程树与终端交接；
`host/executable.rs` 校验可执行文件身份，在 macOS 上由 `host/macho.rs`
核对已加载与磁盘上的 Mach-O UUID。`runtime/host_transport.rs` 共享私有路径、
有界换行 JSON 与 peer 校验。实例控制使用 `pvisor-instance-control-4`，
独立于调用方二进制摘要。`run` 的文件输入与兼容入口 `spawn` 复用同一份任务请求。
原生任务启动、`fork`、`resume` 用同一二进制启动 owner，其他 Session 命令直接执行或通过实例协议向 owner 发送命令。
Core 拥有共享 Host envelope 和 supervisor 定义。
参见 [owner 生命周期](architecture.md#host-session-service)及
[owner 控制](architecture.md#owner-internal-control)。

`session/args.rs` 和 `session/config.rs` 负责参数解析与配置合并。`session/spawn.rs` 启动配置好的 Session；`session/spec.rs` 执行已准备的 JSON 请求，不重新应用默认值。`session/layout.rs` 解析工作区与存储路径；`session/execution.rs` 组装驱动、报告执行器结果并等待完成。`session/fork.rs` 负责工作区分支与原生执行状态恢复；`runtime/session_execution.rs` 负责持久化 Session 状态、请求回执和原生终态确认，不会仅凭已保存的文件系统推断暂停成功。

Lazy 镜像所有权分开管理宿主 FUSE 挂载与 VM 直接后端附件。VM 准备路径返回直接附件，宿主卸载逻辑不会作用于该附件。模型路由见 [Gateway](gateway.md)。
