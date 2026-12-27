# pVisor 命令模型

在 Unix 上，`pvisor run IMAGE` 创建使用独立 VM 的容器型 Session，`pvisor spawn` 创建任务型 Session。`status`、`kill --session`、`inspect --files`、`fork`、`apply`、`drop` 直接操作 Session，`replay` 从已有轨迹创建 Session。Docker 资源查找失败不回退到任务。Session、Run 与 Execution 的关系见[执行模型](../design/execution-model.md)。
内部仍用 Run 记录保存 Session，配置类型仍是 `RunConfig`；配置文件必须显式传入，
不会被当作隐式项目策略。

## 使用 `spawn` 启动

在 Linux x86_64/KVM 上，无目标简写与 `run @root` 共用默认断网、暂存写入的 VM 路径。两者都使用实时宿主根目录，能读取其中可读的凭据，均不回退到宿主执行：

```bash
pvisor -- /bin/pwd
pvisor run @root /bin/pwd
```

原生任务请用 `pvisor spawn -- COMMAND`。兼容入口中，`--` 前带有原生任务参数时仍选择 `spawn`，仅指定全局 `--feature` 不会切换到原生任务。

`--stage PATH` 将 changeset 保留在指定目录。普通 host Session 省略时直接写入工作区；
`--safe` 默认保留工作区暂存改动，生命周期见 [暂存与存储](../reference/cli.md#暂存与存储)。选中的 host、container 或 VM Provider 会在
Run Bundle 中分别记录实际 capability 与限制。

常用控制按目的分组：

| 目的 | 选项 | 结果 |
| --- | --- | --- |
| Filesystem | `--safe`、`--stage`、`--mount SOURCE[:TARGET]:read\|stage\|write`、`--access PATH-GLOB:deny\|warn` | 按需暂存改动并声明路径权限 |
| Runtime | `--executor host\|container\|vm`、`--rootfs`、`--container-image` | 选择执行 Provider 与 rootfs |
| Network | `--overlaynet-deny-all`、`--overlaynet-allow`、`--overlaynet-limit` | 请求 deny、allowlist 或限速策略 |
| Gateway | `--gateway-mode`、`--gateway-route`、`--gateway-level` | 配置路由，并按需捕获模型流量 |
| Limits | `--timeout`、`--memory`、`--max-processes`、`--max-open-files` | 在 Provider 支持时限制 Execution |
| Configuration | `--config`、`--spec`、`--name`、`--pass-env` | 提供 RunConfig 或准备好的 RunSpec、身份和显式环境变量 |

Provider 选择不会改变 Run 契约，只会改变各 capability 维度的 enforcement 机制；最终
Evidence 会分维度记录。

## 查看并决定

完成后的 Session 仍然是一个记录，staged effect 必须显式接受或丢弃：

```bash
pvisor review last
# Compatibility entry: pvisor status --review last
pvisor inspect --files last -- git status --short
pvisor apply last --path src
pvisor apply last --include 'tests/**' --exclude 'tests/generated/**'
pvisor apply last --all
# 或：pvisor drop last
```

`review` 和 `status --review` 解释历史 Run Bundle 的执行证据，并重新读取选定工作区的 staged change；`inspect --files` 在 Session 只读视图中执行命令；`apply`
提交选定路径并保留其余内容；`drop` 丢弃剩余文件变更，保留 Session 和 checkpoint。两者要求显式 Session 和已确认的停止终态。重置会
创建新的 stage generation，避免旧 metadata 覆盖新的决定。

## Checkpoint 与 Fork

`fork` 默认先为已停止 Session 的文件系统创建逻辑检查点，再启动子 Session（检查点范围见[执行模型](../design/execution-model.md)）：

```bash
pvisor checkpoint create last --request-id before-refactor --json
pvisor checkpoint list last --json
pvisor fork last --state workspace --stage ./stage/branch -- codex
```

嵌入式调用方可使用协作式 AgentCtl 协议，让参与的 session
先进入 quiesce，再保存检查点。

## 配置优先级

`--config` 加载 TOML `RunConfig`，替代个人 Agent 默认配置。`--` 后的命令替换
`run.command`。CLI 先确定实际程序、执行器和 Gateway 路由，再直接向 `RunConfig`
应用安全预设。显式 CLI 选项优先于预设和文件默认值。文件规则默认追加，除非显式清空。
只有 `--executor` 或其 VM 简写 `--vm` 可以覆盖 `run.executor`（默认 `host`）。
镜像、rootfs 和资源选项只配置已选定的执行器。

`--spec` 接受准备好的 JSON `RunSpec`，不参与配置合并。必须指定 `--result-file`，
另可指定 `--stage` 和 `--executor host`。

公共工作流保持简单：启动 Session，检查 Evidence，然后明确决定 staged effect 的去向。Provider
行为见[执行环境](../guides/executors/index.md)，完整选项见 [CLI 参考](../reference/cli.md)。

## 核心命令与服务边界

根帮助分为 Docker 兼容命令和 Agent Commands 两组。后者包括 Session 操作、内置的 `pvisor daemon` 命令和已安装的 `replay` 伴随程序。管理器、内存池、缓存 worker 和 VM supervisor 使用同一个 `pvisor` 可执行文件，分别在独立进程中运行。普通 Session 不依赖常驻服务。完整命令见 [CLI 参考](../reference/cli.md)，参数用 `pvisor help COMMAND` 查看。

| 职责 | 入口 |
|---|---|
| Session 生命周期与分支 | `spawn`、`status`、`kill --session`、`suspend`、`resume`、`fork` |
| 查看、审查与接受文件变化 | `inspect --files`、`review`、`apply`、`drop` |
| Session 不可变检查点 | `checkpoint` |
| 轨迹回放 | `replay` |
| 本机 sandbox 生命周期 | `pvisor pull` / `daemon start --sandbox-server --sandbox-image` 与 OpenSandbox/E2B 部分协议 API |
| 不可变镜像缓存 | Rust CacheClient; `pvisor daemon start --cache-server` |
| 可选 daemon 自有共享页 | 本地运行用 `pvisor daemon start --memory-pool`，沙箱部署用 `pvisor daemon start --sandbox-server --memory-pool` |

`status --review` 是快捷形式；`review` 是详细审查入口。Session 操作直接使用顶层命令，没有 `session` 命令层。

原生执行状态捕获、恢复和存储管理使用 Session 命令，能力由实际 VM profile 决定。未知命令名在解析阶段失败。CLI 拒绝 `pvisor ctrl`、`pvisor ctrl --help` 和 `pvisor help ctrl`。要运行名为 `ctrl` 的工作负载，请使用 `pvisor spawn -- ctrl`。

```bash
pvisor daemon --help
pvisor image publish --help
pvisor daemon start --help
```

Sandbox 生命周期及可选池所有权直接调用 `pvisor daemon`。缓存和 replay 仍独立于 Session 命令；replay 伴随程序查找会明确报告工具缺失。Daemon CLI 构造原生 VM 运行时并派发 supervisor，同步内部 VM 派发先于 Tokio。调用方持有的 VM 必须显式登记后才由独立压力服务管理，见[受管容器内存](../guides/infrastructure/lifecycle.md#container-memory)。打包不暴露 staging/checkpoint API，也不自动获取 node 资源。

工具来自静态表，只查可信安装目录，不搜索 PATH 或执行 discovery。安装目录与可执行文件归当前用户或 root 所有，不得 group/world 可写，拒绝符号链接。Unix `exec` 保留参数、stdio、信号和退出码；子命令自己的 `--help`/`--version` 原样转交，工具不能覆盖 Session 命令。Sandbox 部署与原生资源预算见 [daemon 架构](daemon/index.md)与[运维](daemon/operations.md)。

核心默认构建不包含 Gateway。启用捕获使用 `--features gateway`；wheel 构建启用该 feature。
无捕获时，普通显式代理仍由 OverlayNet 授权与转发。请求未编译的捕获或 Gateway debug 能力会报错。

`spawn` 启动终端前端和一个 Session owner。活控制通过记录中的私有 socket 在 owner
内执行；已停止 Session 的操作在调用方持有 `session.lock` 时执行。普通命令从 Session
发现端点。`--vm-socket` 是调试覆盖，要求同时提供两个显式身份参数。
Live VM flags 仍是子命令局部选项；pause/offload 互斥，`--vm-ram-file`
要求 offload。活 resume 继续同一 Execution；已停止 Session 的 resume 恢复封存
检查点。见 [CLI 参考](../reference/cli.md#vm-instance-control)。

嵌入调用方通过 `RunHandle::execution()` 查询状态和请求取消，通过 `RunHandle` 创建 checkpoint 和订阅 Event。
Execution 生命周期由 Session 管理；Guest AgentCtl 保留工作负载协作职责，
与 Host 权限隔离。协议兼容、取消与升级限制见
[Host 与 Guest AgentCtl](architecture.md#host-agentctl)。
具体执行与终态处理见[核心架构](architecture.md)，记录与失败语义见 [Operation 与 Event](operations-events.md)。


工作区和原生 VM 执行状态的保存与恢复见 [Session 检查点支持范围](session-checkpoint-cli.md#10-当前实现与验收边界)。[完整环境快照](environment-snapshot.md)说明存储 SDK 的职责。

帮助、版本和 feature 查询返回时不输出 startup 日志。执行命令仅在解析完成后、
派发 Session 请求前打出 `process.entry` 和 `cli.parsed`。标记名称不代表已测量
完整的进程入口或参数解析开销。

## 实现职责 {#implementation-ownership}

在 `apps/cli/src/` 下，`host/protocol.rs` 定义类型化启动消息，
`session/live_vm.rs` 校验 live VM 选项。`host/frontend.rs` 按记录路由请求，
并启动 `host/owner.rs` 中的 owner。`host/process.rs` 管理进程树与终端交接；
`host/executable.rs` 校验可执行文件身份，在 macOS 上由 `host/macho.rs`
核对已加载与磁盘上的 Mach-O UUID。`runtime/host_transport.rs` 共享私有路径、
有界换行 JSON 与 peer 校验。实例控制使用 `pvisor-instance-control-3`，
独立于调用方二进制摘要。只有 `spawn`、`fork`、`resume` 用于启动同一二进制的 owner；
其他命令直接执行或向 owner
发送实例协议命令。
Core 拥有共享 Host envelope 和 supervisor 定义。
参见 [owner 生命周期](architecture.md#host-session-service)及
[owner 控制](architecture.md#owner-internal-control)。

`session/args.rs` 和 `session/config.rs` 负责参数解析与配置合并。`session/spawn.rs` 启动配置好的 Session；`session/spec.rs` 执行已准备的 JSON 请求，不重新应用默认值。`session/layout.rs` 解析工作区与存储路径；`session/execution.rs` 组装驱动、报告执行器结果并等待完成。`session/fork.rs` 负责工作区分支与原生执行状态恢复；`runtime/session_execution.rs` 负责持久化 Session 状态、请求回执和原生终态确认，不会仅凭已保存的文件系统推断暂停成功。

Lazy 镜像所有权分开管理宿主 FUSE 挂载与 VM 直接后端附件。VM 准备路径返回直接附件，宿主卸载逻辑不会作用于该附件。Gateway 保存规范事件，在 actor 分发前排除 draft。
