# 核心架构

执行节点用 `pvisor run` 启动 OCI 镜像时，客户机内核执行工具，宿主提供镜像数据、内存和虚拟设备。不同容器可以复用只读内容，不必共用内核。使用暂存挂载后，还能单独决定哪些文件改动写回项目。

运行时用 Session 管理执行状态，Operation 描述准入后的请求。保留存储的原生任务将 Run Bundle 与完成回执绑定。镜像容器按执行代次记录完成结果。原生宿主任务不需要客户机内核，也能使用同一套文件审查机制。

Core 定义合同。运行时负责准入，并提供查询状态、控制执行和等待完成的句柄。

总体框图与一次任务的端到端走读见[设计与底层原理](index.md)。下列合同覆盖 crate 所有权、API 边界与宿主权限路径。

## 从执行要求到后端选择 {#backend-selection}

原生执行器在准入时声明准备安装的控制。能力计划不能证明安装成功，启动后要核对[观察证据](../concepts/capabilities-and-evidence.md)。镜像内核选择和工作区存储还有各自的检查：

| 决定什么 | 当前实现 | 约束 |
| --- | --- | --- |
| 镜像用哪个内核？ | `pvisor/src/docker.rs` → `select_image_kernel` | Linux x86-64 上，兼容构建可以优先使用 Rust 客户机内核（RNGK）。存在实时绑定挂载或托管卷时，自动选择保留 Linux，以便协商远端文件锁。显式指定的内核有各自的限制。 |
| 暂存时客户机看到什么？ | `pvisor/src/executor/vm/workspace_wal.rs` → `attach` | 符合条件的 RNGK 工作区使用固定的 LSM 基线和私有预写日志（WAL）。导入期间应暂停宿主修改。`PVISOR_STAGE_BACKEND=native` 选择实时读取基础目录的原生暂存路径。 |
| 所有者能否发布私有修改？ | `workspace_wal.rs` → `finish`，再进入调用方的暂存完成流程 | 只有检查点还不够。需要核对启动基线、最新获确认的版本和客户机退出报告。将改动投影到私有写层不会写入宿主项目。 |

挂载限制见[暂存挂载合同](../reference/cli.md#container-staged-binds)。现有后端检查与统一计划提案的区别见[路线图](../community/roadmap.md#versioned-execution)。

## 定义与实现

| 所有者 | 职责 |
| --- | --- |
| `pvisor-core` | Operation、策略决定、Placement、Outcome、校验、文件发布与轨迹格式 |
| `pvisor` | Session 准入、执行器选择、在线控制、完成确认和 Unix 镜像容器 |
| `pvisor-containers` | 跨平台目录和基于 WHP 的 Windows 原生容器执行 |
| `pvisor-overlay-core` | 文件授权接入、写时复制、preimage、review/apply/recovery/drop |
| `pvisor-overlayfs` | 宿主 FUSE 挂载与文件操作接入 |
| `pvisor-overlaynet` | 网络解析、代理转发和 VM 网络接入；落实 core 定义的策略 |
| `pvisor-init` | VM 内 PID 1 与命令启动契约 |
| `pvisor-gateway` | 可选的模型协议路由、转换和调用观察 |
| `pvisor daemon` | 单节点 sandbox API、持久归属、原生 VM supervisor 与 guest 协议适配 |
| `pvisor-cli` | 主 CLI、缓存前端、Host Session 适配与伴随程序分派 |
| `pvisor-shim` | containerd Runtime v2 shim（`io.containerd.pvisor.v2`）；OCI container 与可选 VM 两种执行层的生命周期、exec 与 FIFO/PTY IO |
| `pvisor-vm` | VM、设备、冻结、snapshot 与 RAM 映射；统一 api、私有平台实现 |
| `pvisor-agent` | 通过同目录的 `pvisor` 启动原生 Agent 或委托宿主 Agent 执行暂存任务 |
| `pvisor-replay` | 独立 CLI 与回放引擎；检查工具回执，通过同目录 `pvisor` 启动托管 Session |

[Daemon](daemon/index.md) 的 VM-only `NativeRuntime` 在独立 supervisor 中通过 `PVisor::start_session` 启动执行，并复用进程内 `Execution` 控制同一 live Execution。它保留 ExecutionHandle，可跨 API 重启继续持有 VM；daemon 自行负责 SDK 鉴权、准入和确认清理。原生 Session 的 stage/apply、checkpoint/fork 和 Gateway 接口仍有独立归属，不因复用 runtime 自动暴露给 SDK。

Core 定义 Session 生命周期和控制消息。运行时负责准入和宿主控制端点。驱动执行文件、网络和隔离策略。模型路由由 `gateway` feature 启用。

## 技术分层与资源归属 {#technical-layers}

![CLI、嵌入式调用方和独立 supervisor 经由运行时连接执行器、数据服务和持久化记录](assets/system-map.svg)

CLI 和嵌入式调用方直接向运行时提交任务。Daemon 为每台 VM 启动独立的 supervisor，因此 API 服务重启时工作负载可以继续运行。运行时选择 Host、OCI 或 VM 执行器，并为本次执行准备文件和网络服务。Guest 如何使用宿主资源见 [VM 架构图](index.md)。

### 宿主数据服务 {#host-services}

文件路径在 `FilesystemService` 汇合。Linux Host 的 FUSE 适配器与 VM 的 virtio-fs 入口共享 OverlayCore 的授权、分层查找、copy-up 和 preimage 语义；inode、handle、协议权限与队列仍由各入口持有。VM 直接调用文件服务，不建立中间宿主 FUSE 挂载。暂存的候选文件与目标工作区分别发布，具体写入和恢复顺序见[文件系统设计](overlayfs.md#filesystem-service)。

OverlayNet 拥有连接授权与转发，VM 的 virtio-net 将 Ethernet frame 交给宿主用户态数据面。显式代理与 VM 网卡接入具有不同的覆盖范围。Gateway 负责模型请求路由、协议转换和凭据委托。普通网络转发不解析模型消息。接入关系见[网络设计](overlaynet.md)和[Gateway](gateway.md)。

镜像缓存为文件服务提供固定 revision 的元数据和校验后的内容读取。VM 持有运行中的映射与设备状态，宿主存储层持有镜像对象、RAM backing、快照目录和发布事务。缓存命中、文件内容共享与 RAM 物理页共享发生在不同层次，各自的引用和回收规则见[共享镜像缓存](../reference/shared-image-cache.md#local-image-store)与[内存机制](memory-optimization/index.md)。

### VM 内部状态 {#vm-ownership}

`pvisor_vm::api` 接收配置和资源所有权，`VmRuntime::run` 在独立 runner 内启动 VM，并通过 ready 回调交出 `VmmHandle`。handle 提供控制，不延长 VM 生命周期；调用方仍负责监管 runner、绑定文件和网络资源，以及快照兼容性与持久化。

| 状态 | 所有者与协作边界 |
| --- | --- |
| Guest 进程 | `pvisor-init` 作为 Linux PID 1 启动工作负载、回收后代，并在报告退出前同步可见的 virtio-fs 挂载 |
| vCPU 与执行控制 | `pvisor-vm` 持有 CPU 线程、寄存器、中断和事件循环；KVM / HVF 适配留在 crate 内 |
| RAM 与映射 | `pvisor-vm` 管理 GPA 与 HVA、backing 和映射生命周期；宿主存储适配器管理被引用的文件或块 |
| 虚拟设备 | 队列 owner 发布 used ring；worker 与 RAM lease 保持请求缓冲区在处理期间有效 |
| 冻结与恢复 | VM 协调 CPU 停驻、设备排空和 RAM gate；调用方在冻结窗口内保存并发布匹配的机器与文件状态 |

普通 pause 只确认 CPU 停驻，设备仍可能访问 RAM。完整冻结需要同时处理 CPU、队列和内存引用；恢复先校验兼容性，在暂停状态安装映射与设备状态，再显式 resume。物理共享、冷页和 offload 按平台、backing 与 profile 选择，不能假定同时可用。调用与失败后状态由 [VM 设计](vm-runtime.md#freeze)和[环境快照](environment-snapshot.md)维护。

源码入口：`pvisor/src/execution_context/lifecycle.rs`、`pvisor-overlay-core/src/service.rs`、`pvisor/src/image/cache/backend.rs`、`pvisor-vm/src/api.rs`、`handle.rs` 和 `devices/virtio/`。

## API 边界 {#api-boundaries}

| crate | 当前公开边界 | 实现与资源归属 |
| --- | --- | --- |
| `pvisor-vm` | `pvisor_vm::api`；`VmBuilder`、`VmmHandle` 通过 trait 使用 | backend、VMM、设备、RAM 和平台分派私有 |
| `pvisor-overlayfs` | `pvisor_overlayfs::api`；配置、mount、session 与 metrics 契约 | `fs`、`mount`、`observation` 私有；不拥有 apply 或 Session 生命周期 |
| `pvisor-init` | `pvisor_init::api`；纯校验、帧读写、信号解析和退出编码 | 命令构造与 Linux supervisor 私有；消息解码不授予权限 |
| `pvisor-core` | 领域模块与根级 re-export | 共享身份、协议、纯校验与策略定义；不拥有执行资源 |
| `pvisor-overlay-core` | 公开模块与根级接口 | 文件语义与双入口文件服务 |
| `pvisor-overlaynet` | `pvisor_overlaynet::api`；代理、出口、VM 传输和观测 trait | connector、peer 成员、计数器和 worker 生命周期私有；策略记录归 Core 所有 |
| `pvisor-agent` | `pvisor_agent::api`；`Application` 和 `CommandLine` | 内部负责原生镜像启动和宿主适配 |
| `pvisor-replay` | `pvisor_replay::api`；拥有请求、统一加载/执行 trait 与结果/错误记录 | 内部负责适配、校验、进程监管和回放轨迹写入 |
| `pvisor-containers` | `pvisor_containers::api`；目录和生命周期 trait | store、镜像和原生传输实现私有 |
| `pvisor-shim` | `pvisor_shim::api`；`Shim` 与 `ShimRuntime` | containerd 注册、任务与 VM 适配器私有 |
| `pvisor-cli` | `pvisor_cli::api`；`Application` 与 `CommandLine` | 解析、分派、终端处理与伴随程序定位私有 |
| `pvisor` | crate 根与领域模块 | 执行、Session 生命周期与驱动协调 |
| `pvisor-gateway` | crate 根的 `serve` 与领域模块 | 协议转换、转发与交付协调 |

从所属 crate 导入契约。`api` 模块声明公开数据和 trait 方法，也可以重新导出不透明 owner。状态、方法体、校验、平台分派和资源管理留在私有实现中。不同平台和 feature 使用统一声明，实际能力通过能力查询和明确的不支持错误表达。

磁盘记录和控制 envelope 检查各自的所有权绑定。见[记录矩阵](records-and-versions.md)。

## Session 控制 {#session-control}

CLI 把在线请求交给 Session 的持有进程。该进程验证调用方身份，核对目标 Session 和 Execution，再将请求交给当前 Execution。工作负载不会收到控制凭据。工作区快照要求暂存任务已停止，在线 VM 捕获使用执行检查点。

### Session owner 与请求所有权 {#host-session-service}

在 Unix 上，`pvisor run --config FILE` 保留终端前端和一个 self-exec owner。两者直接继承 stdio，
通过私有 socketpair 传递取消与退出信息。owner 留在原 session，使用独立
进程组。交互执行沿用原控制终端，退出后恢复前台进程组；终端 Ctrl-C 可以
直接到达工作负载。Linux 将 owner 设为 subreaper，保留 pidfd 后代回收。

进入执行器前，owner 绑定私有 socket，并将 `live_control` 写入宿主的
`run.json`（`ExecutionRecord`）。socket 使用以下路径。

```text
/tmp/pvisor-host-<UID>/sessions/<session-id>/<execution-id>/control.sock
```

各级目录属于同 UID、不是符号链接、权限为 `0700`；socket 为 `0600`。
记录固定路径、device/inode、协议、owner PID 和启动二进制身份。客户端核对
对端 UID，并在连接前后核对 socket 身份。执行器将整个权限根目录排除在
Guest 视图之外。公布终态时清除发现记录；owner 只删除自己持有的 socket
inode。保留存储的嵌入式运行也发布相同记录。

活 status、kill、原生 VM 状态转换、执行捕获及运行中 inspect 由启动时的
owner 二进制执行。已停止 Session 的 status、review、apply、drop 和 inspect
直接在调用方执行。封存检查点的恢复和 fork 直接启动新 owner。有效 owner
仍持有 stage 时，apply/drop 拒绝执行。持久操作在 Session 根目录的 `session.lock`
上获取独占 `flock`，检查其属于当前用户、权限 `0600`、硬链接数为 1。
诊断记录包含锁协议、PID 和操作名。未知 Session schema 拒绝修改。只有原持有
进程已死且没有有效控制端点时，才能清除残留持有者信息。只读 inspect 使用
stage 声明的 lower 可变性；声明缺失或 lower 已重绑定时使用 Mutable，读取
不保证时效性。

### owner 控制 {#owner-internal-control}

启用实例控制的 Execution 只有一个宿主监听端点。本地调用按精确 Session／Execution 与 stage
身份选择 owner，无需连接该监听。Execution 任务持有注册；即使调用方仍保留
owner 引用，退出清理也会移除发现记录。

| 路径 | 实现与所有权 |
| --- | --- |
| 工作区控制 | `instance_control.rs` 持有观察数据与唯一的有界 inspect 挂载表；`registry.rs` 对本地直接调用，对外经记录中的实例 socket 调用。 |
| 原生执行捕获 | `session_execution.rs` 持有持久回执与 Session 锁；本地请求直接调用执行 owner，已接受任务在前端超时后继续运行。外部请求使用同一个实例 socket。 |
| 显式 VM 调试 | `--vm-socket` 与嵌入式 `host_vm_exchange` 继续提供面向同一宿主实例监听的异步适配，复用 Host envelope 与有界 codec。 |

### 线上契约 {#host-wire}

实例契约名为 `pvisor-instance-control-4`。Core 的 version-3 Host envelope
携带关联信息、精确 Session/Execution 目标及类型化结果/错误。
`runtime/host_transport.rs` 保留换行 JSON framing，单帧上限 1 MiB。
同一 owner 最多接纳八个连接，修改复用已有操作锁。公共 socket 不接收终端
描述符。内部 CLI DTO 只用于 self-exec owner 的启动。

CLI 通过记录的 socket 身份定位运行中的 owner。daemon supervisor 的独立权限见
[记录矩阵](records-and-versions.md#control-protocols)。

### 取消与验证边界 {#host-limits}

owner 安装信号处理后才解除 SIGINT/SIGTERM/SIGHUP 屏蔽。前端回收自己的
owner 子进程；owner 负责取消、断线和后代清理。Linux 使用 subreaper 收养、
`/proc` 发现和 pidfd。macOS 保留出生身份校验与轮询限制：不能保证回收遗漏的
已重挂父进程孤儿，数字 PID 信号也不是原子的 pidfd 操作。已加载 Mach-O UUID
校验不等于逐字节内存认证。

响应丢失、超时或取消之后，副作用仍可能已经发生。记录发现路径报告不确定，
不自动重试。在 `--vm-socket` 调试路径上，Ctrl-C 不会中断
响应等待，底层断线错误也可能缺少不确定性提示。
任一路径断线后都应先核对状态。检查点的局部回执不提供通用 exactly-once 交付。
传输和进程测试不能证明 Guest 正确性或真实 VM 终端已得到验证。

## 一条生产执行路径

1. **准入。** `PVisor::session(spec)` 校验 `SessionSpec`，确定执行器，生成一份生效的 [Operation](operations-events.md)。例如，工作区的拒绝规则可以收窄请求的网络权限。网络驱动和执行器使用同一份解析结果。`PVisor::resolve_operation` 可以预览准入结果，既不启动工作负载，也不为下次调用锁定计划。
2. **启动。** 调用 `start()` 会消耗已准入的 Session。运行时分配 Execution ID，按需绑定 Unix 控制端点，然后准备驱动。准备失败时，运行时清理挂载和 socket 等资源。如果派发前已经收到取消请求，就跳过 `Executor::execute`。
3. **收尾。** 执行器返回 `ExecutorOutput`。`ExecutionContext` 协调清理、校验观察并确定结果。保留存储时遵循[完成协议](execution-model.md#execution-completion)。文件写回需要单独操作。

准入与派发见 `crates/pvisor/src/runtime/admission.rs`。资源清理见 `execution_context/lifecycle.rs`，托管执行的完成流程见 `runtime/session_service/managed.rs`。

## 一个生命周期所有者

| 入口 | 谁等待执行结束并发布状态 |
| --- | --- |
| `PVisor::start_session(spec)` | 等价于依次准入和启动任务。调用方持有 `ExecutionHandle`，负责等待完成和外部注册。 |
| `SessionService::prepare_managed` | 根据已准入的执行器校验后续恢复配置。启动后返回 `RunningSession`。运行时任务等待 Execution 结束，并完成关联 Session 的状态更新。 |
| 托管入口 `start_registered` | 返回前还会发布发现记录。若执行已获接纳而注册失败，运行时会请求取消并等待清理。此时工作负载可能已产生副作用。 |

执行器监管工作负载。进程和 VM 执行器清理受管理的进程组，OCI 执行使用容器运行时的终止接口。进程组之外的后代与平台差异见[隔离设计](isolation.md)。

## 观察执行

通过 `ExecutionHandle::execution()` 获取当前 Execution，读取快照、订阅状态变化或请求取消。相邻的状态更新可能合并。调用方需要等待执行结束才能取得结果。参见[操作与结果](operations-events.md)。

## 策略、控制与证据

策略、准入计划与执行后观察是三个独立层次，不能互相替代；`ExecutorPlan`／`ExecutorObservations` 的等级与证据口径见[能力与证据](../concepts/capabilities-and-evidence.md)。

core 共享文件／网络策略求值。user、workspace、session 和执行器基础策略共同约束权限，后面的 allow 不能覆盖前面的显式拒绝。实际授权、拦截和控制安装由 pvisor 与驱动落实。

## 记录与文件应用

| 记录 | 回答的问题 |
| --- | --- |
| `session.json` | Session 当前指向哪次执行，使用哪个 profile？ |
| `run.json` | 这次执行使用哪个执行器、哪些资源和在线控制端点？ |
| `completion.json` | 当前 Execution 的哪个结果与哪一份 Bundle 字节已经绑定提交？ |
| Run Bundle | 结果、控制观察、产物及文件／网络摘要是什么？ |
| Gateway 状态 | 当前有多少活跃请求，代理观察到哪些流量？ |
| Overlay diff／preimage | 哪些文件仍待审查，应用时应检查什么原始状态？ |

持久 Execution 的完成回执绑定结果与 Bundle。提交顺序与缺失回执时的核对见[Execution 完成协议](execution-model.md#execution-completion)。Agent 原生轨迹的恢复范围见 [Replay 设计](replay.md)。

暂存文件先审查再应用。OverlayCore 负责目标校验、持久化应用意图、更新及恢复；一个批次不是原子文件系统事务。`apply`、`drop` 与文件检查点的恢复范围及不能撤销的外部副作用见[能力与证据](../concepts/capabilities-and-evidence.md)，操作流程见[审查与应用](../guides/review-apply.md)。
