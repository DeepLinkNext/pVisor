# 工程说明


从仓库根目录运行命令。`mise tasks ls` 展示常用入口，`mise tasks ls --hidden --extended` 列出所有任务、别名和定义文件。`mise run ci` 执行默认本地检查序列，`mise run ci -- check "test pvisor-core"` 顺序执行指定任务，失败即停止。

安装 [mise](https://mise.jdx.dev/installing-mise.html) 2026.8.5 或更新版本后，准备开发环境：

```bash
mise trust
mise install --locked
mise run setup
mise run doctor
```

开发宿主 CLI 时使用 `mise run dev`。首次使用新的 Rust 工具链构建产品前，先运行 `mise run setup -- kernel`，安装 Rust 源码、编译器开发库、LLVM 工具和对应 Guest 架构的裸机编译目标。原生构建复用校验过的内核输入，不重复安装这些组件。

`mise.toml` 固定 Rust（含 rustfmt、Clippy）、Python 3.12、uv、Ruff、actionlint、jq、Zig、nextest 和 cargo-zigbuild 的版本。`setup` 安装当前架构的 Linux musl guest target，并通过 `uv.lock` 同步 `.venv` 的开发依赖；不安装 pVisor 本身，也不触发固件构建。Python 产品仍支持 3.10+，开发工具使用 3.12。

CI 和 wheel 构建使用 mise 2026.10.18、已提交的工具版本和锁文件。复用 `PATH` 中已有的兼容本地工具时，在被忽略的 `mise.local.toml` 的 `[settings]` 表中设置 `disable_tools = ["python", "uv", "jq"]`；这些工具由调用者自行提供。Python 开发任务要求 3.12 或更新版本，禁用 Python 管理后 `UV_PYTHON` 回退到 `python3`。其他 mise 托管版本可在该文件的 `[tools]` 表中选择，通过 `mise ls --current` 检查。正式发布和记录 benchmark 对比时，使用没有个人覆盖或禁用工具的干净 checkout。

`mise run` 自动使用项目工具和环境，不需要先激活 shell。直接运行 Cargo 或 Python 时，使用 `mise exec -- cargo …` / `mise exec -- python3 …`，或按 mise 的 shell 配置说明激活当前 shell。带任务参数时，先用一个 `--` 分隔 mise 与任务；Rust 测试中的第二个 `--` 分隔包名与 nextest 参数，例如 `mise run test -- core -- --offline`。

系统依赖仍由平台包管理器提供：Linux 的编译库、FUSE、KVM 和 cgroup 权限，以及 macOS 的 Xcode Command Line Tools 和 LLVM/GNU 工具。参见下方构建环境与执行器指南。机器私有覆盖写在被忽略的 `mise.local.toml`；不在共享配置中提交个人路径或凭据。更新工具版本修改 `mise.toml`，使用 CI 的 mise 2026.10.18 运行 `mise lock --platform linux-x64,macos-arm64` 并提交 `mise.lock`；更新 Python 依赖后运行 `mise exec -- uv lock` 并提交 `uv.lock`。

## 仓库结构与代码归属

Cargo workspace 按产品职责划分，默认成员是 `pvisor-cli`。Python `python/pvisor/` 是可安装的版本标记，不是启动器或运行时实现。
wheel 将原生可执行脚本直接安装到环境的 bin 目录；旧 Python 启动器及其二进制覆盖方式已废弃。

| 目录 | 职责 |
|---|---|
| `crates/pvisor/` | 可嵌入运行时、Session/Execution 编排、执行器、持久化 Session 服务、镜像准备和缓存机制 |
| `apps/cli/` | `pvisor` 命令、终端适配和伴随程序分派 |
| `apps/agent/` | `pvisor-agent` 命令、原生 Agent 镜像及暂存任务委托 |
| `apps/replay/` | `pvisor-replay` 命令、托管启动、回放引擎、原生 Agent 适配器和续跑协议桥 |
| `crates/pvisor-vm/` | 原生 VM 运行时、跨平台 API、私有 VMM／平台实现、内嵌 guest 和内核／固件接入 |
| `apps/cli/src/daemon/` | Linux x86_64 sandbox API、原生 guest 协议适配，以及跨平台缓存/池组件 |
| `crates/pvisor-core/` | Operation、Placement、策略、对外交互、文件发布和轨迹格式 |
| `crates/pvisor-gateway/` | 模型请求授权、转发、协议转换与交付协调 |
| `crates/pvisor-overlay-core/` | 不依赖 FUSE 的 OverlayFS 操作和文件访问控制 |
| `crates/pvisor-overlayfs/` | FUSE 适配及挂载 |
| `crates/pvisor-overlaynet/` | 出站策略、HTTP 代理和 VM virtio-net 数据通路 |
| `crates/pvisor-containers/` | Windows 原生容器运行时与跨平台目录 |
| `crates/pvisor-linux-compat/` | 对照内核、Linux 固件与 Rust 客户机内核的 Linux 兼容性探针 |
| `guest/pvisor-init/` | Linux PID 1、启动契约与原生进程/文件控制引擎 |
| `apps/shim/` | containerd Runtime v2 shim，可选 VM 执行 |
| `tasks/` | `mise.toml` 加载的构建、测试、打包和 CI 任务 |
| `python/pvisor/`、`setup.py`、`scripts/packaging/` | Python 版本标记和原生脚本 wheel 打包 |
| `apps/*/tests/`、`crates/*/tests/`、`guest/pvisor-init/tests/` | Rust 集成测试；单元测试跟随所属模块 |
| `tests/unit/`、`tests/regression/`、`tests/hardware/` | Python 单元、真实进程回归和显式硬件测试；共享 driver 与资源留在 `tests/` |
| `examples/`、`benchmark/` | 可运行的产品场景和性能测量 |
| `scripts/ci/` | CI 检查及冒烟测试入口 |
| `docs/src/zh/`、`docs/src/en/` | 文档源；`docs/site/` 是生成产物 |
| `vendor/` | 有补丁的第三方依赖；产品编排逻辑放在 `apps/` 和 `crates/` |

workspace 内的直接普通依赖关系（包含目标平台限定的边；以下名称省略 `pvisor-` 前缀）：

```text
cli ──> pvisor, core, init, containers, overlaynet, overlay-core, vm
cli --features gateway ──> gateway, pvisor/gateway
pvisor ──> core, overlaynet, overlayfs, overlay-core, init, vm
pvisor --features gateway ──> gateway
replay ──> core
replay --features cli ──> pvisor
shim ──> core, init, overlay-core
shim --features vm ──> vm, overlaynet
containers ──> core, init, vm, overlaynet
vm ──> core, overlay-core, init
gateway ──> core, overlaynet
overlaynet ──> core
overlayfs ──> core, overlay-core
overlay-core ──> core
core, init, linux-compat ──> 不依赖其他 workspace crate
```

daemon 属于 `apps/cli`。Replay 是独立应用，默认的 `cli` feature 启用托管启动。`pvisor` 没有 CLI 或 Clap 普通依赖；Clap 仅作为示例使用的开发依赖。
用 `cargo build --locked -p pvisor-cli -p pvisor-agent -p pvisor-replay` 同时构建三个 Unix 程序。用 `cargo build --locked -p pvisor-replay --lib --no-default-features` 单独构建不依赖 `pvisor` 或 Clap 的回放库。

### pVisor 源码模块

| 实现入口 | 所有权 |
| --- | --- |
| `apps/cli/src/cli.rs`、`windows.rs` | 根命令解析、帮助和分派 |
| `apps/cli/src/session/`、`docker/` | Session 和 Docker 命令适配 |
| `apps/cli/src/host/`、`terminal/` | 前端和 owner 启动、信号、终端处理和输出 |
| `crates/pvisor/src/runtime/session_service/` | 持久 Session 生命周期、workspace、fork、capture、视图与策略 |
| `crates/pvisor/src/runtime/execution/mod.rs` | 同一进程内 live Execution 的 status/pause/resume/termination，供 Session 与 daemon 复用 |
| `crates/pvisor/src/execution_context/lifecycle.rs` | 一次 Execution 的驱动准备、执行与收尾 |
| `crates/pvisor/src/runtime/completion.rs` | Bundle 字节与终态结果绑定的完成提交及读取验证 |
| `crates/pvisor/src/docker.rs`、`image/` | 逐容器 VM、镜像目录与共享压缩镜像池；普通 OCI 执行器仍是独立路径 |
| `apps/cli/src/daemon/sandbox/`、`runtime.rs` | API、准入、记录、supervisor 与 cgroup/VM 归属 |
| `apps/cli/src/daemon/native/` | OpenSandbox/E2B guest 协议适配 |
| `apps/replay/src/adapter/`、`bridge/` | 轨迹规划、Agent 选择与原生续跑协议桥 |

CLI 拥有参数和展示；runtime 拥有执行与持久 Session；VM、文件系统和网络实现分别留在所属 crate。共享策略与 wire DTO 由 Core 定义，普通 Session 与 daemon 复用进程内控制，但保留各自鉴权、准入、存储与确认清理。

公开接口和资源归属见[核心架构](../design/architecture.md#api-boundaries)。

### 核心实现边界

Core 定义共享的生命周期转移、策略记录、文件发布和轨迹格式。Session 管理准入、暂存改动与检查点选择。Execution 管理运行中的工作负载、在线控制与完成证据。完整职责见[核心架构](../design/architecture.md)，字段见[操作与结果](../design/operations-events.md)。

## 核心规模统计与依赖边界 {#core-reduction-budget}

运行 `mise run check-application-boundaries` 检查默认运行时和应用的依赖边界。CI 另传入 `target/product/release/pvisor` 来报告二进制大小。
`scripts/ci/check_application_boundaries.py` 拒绝应用和终端界面依赖进入 `pvisor` 的普通依赖闭包，并拒绝 Replay、Gateway 和终端界面依赖进入默认 `pvisor-cli` 闭包。
脚本记录工具链、运行时／应用依赖数、运行时闭包源码行数、Core 公开声明数和应用二进制字节数。
这些指标只用于报告：增长不会导致 CI 失败，不再维护已提交的预算基线或规模、数量上限参数。
禁止的依赖关系仍会导致架构检查失败。统计结果保存在 CI 报告中，比较时使用相同平台和工具链。

## 贡献者命令

| 命令 | 作用 |
|---|---|
| `mise run dev` | 构建宿主 CLI、Agent 和 Replay，不开启 Gateway，不嵌入产品内核 |
| `mise run build:product` / `mise run build:product -- release` | 构建这三个命令，开启 Gateway 并嵌入两个 Guest 内核 |
| `mise run build` / `mise run build -- release` | 构建当前平台支持的全部 workspace 可执行文件；macOS 签署 Hypervisor entitlement |
| `mise run install-cli` | 将已签名的 release CLI 安装到 `CARGO_INSTALL_ROOT` 或 `~/.cargo` |
| `mise run wheel` / `mise run wheel -- debug` | 构建全新 wheel，通过安装验证后再放入 `dist/` |
| `mise run fw -- build` / `mise run fw -- test` | 构建固件或运行 bundle/ABI 回归 |
| `mise run fw -- extract LIBRARY DIRECTORY` | 加载可信的本地 libkrunfw，将 `kernel.bin` 和 `kernel.json` 导出到新目录或空目录，供 `PVISOR_KRUNFW_KERNEL_BUNDLE` 使用 |
| `mise run doctor` / `mise run doctor -- test` | 工具与系统能力诊断；mise 会先安装缺失工具 |
| `mise run check` | 检查产品及其依赖能否通过编译检查 |
| `mise run fmt` / `mise run ci -- "fmt-rust --check" "fmt-py --check"` | 格式化 Rust/Python 源码，或仅检查格式 |
| `mise run lint` | 运行 Clippy、Python 和 workflow lint 检查 |
| `mise run test` | 通过 nextest 跑工作区 Rust 测试，再跑 Python 测试 |
| `mise run test -- core pvisor cli` | 测试指定 Rust 包：共享契约、运行时和应用 |
| `mise run test -- cli` / `mise run test -- pvisor-cli` | 可执行文件／前端测试；`mise run test -- pvisor` 选择运行时测试 |
| `mise run test -- pvisor-vm` | VM 所有者测试；macOS 在 nextest 前签署 Hypervisor entitlement |
| `mise run test-py -- -k packaging` | 在两个 Python 测试目录中筛选 unittest 检查 |
| `mise run test-py-unit` / `mise run test-py-regression` | 分别选择隔离逻辑/mock 操作或真实进程/工具链回归 |
| `mise run test-benchmark-tools` | benchmark 工具的 unittest 检查；无参数 `test` 和 CI 均包含 |
| `PVISOR_TEST_VM_BIN=target/release/pvisor mise run test-py -- tests.regression.test_vm_terminal` | 启用真实 VM 的普通终端交互回归 |
| `mise run test-isolation` | 运行严格的 Linux rootless/FUSE 回归，不跳过缺失的用户命名空间能力 |
| `mise run smoke` | 构建 debug CLI 并检查主要命令入口 |
| `mise run examples` | 构建 release CLI 并运行全部示例；追加场景名可选择子集 |
| `mise run cases -- --case S-DOC-001,S-DOC-002` | 运行选定的文档场景 |
| `mise run benchmark` / `mise run benchmark -- nightly` | 运行进程与 Run Bundle 基准 |
| `mise run docs-build` | 构建双语文档并检查链接 |
| `mise run docs-serve` / `mise run docs-serve -- en` | Zensical 原生预览与自动刷新；中文端口 3000，英文端口 3001 |
| `mise run ci` | 检查格式、lint、测试并构建，不改写源码 |
| `mise run clean` | 清理构建产物，保留开发环境和本地 Run 记录 |

`mise run test` 和 `mise run test-rust` 支持 Cargo 包名，以及 `pvisor`、`cli`（`pvisor-cli`）、`core`、
`control`／`agentctl`（Core 的兼容别名）、`capture`（Gateway）、`shim`（`pvisor-shim`）这些简称。
带参数的 `mise run test` 只运行指定 Rust 包的测试。CI 分片使用 `mise run test-rust`，
不会额外触发 Python 测试。

仅使用运行时的 Rust 测试留在 `crates/pvisor/tests/`。
可执行文件／前端集成测试（包括混合运行时与命令测试）归 `apps/cli/tests/`；
混合文件中的纯运行时用例仍保留在 `pvisor`。
原生 VM 和依赖环境的测试保留原有前置条件及跳过／ignore 门槛；编译检查不代表真实 guest 验证。

默认 `test-py` 收集 `tests/unit/` 和 `tests/regression/`；CI 分别执行这两个互不重叠的子集。benchmark 工具用 `test-benchmark-tools`，不在 `test-py` 中另开一条发现路径。共享 Operation 和 Overlay 契约由 `pvisor-core` 的 Rust 测试验证。
benchmark 中依赖 `/proc` 和 Linux rootfs 工具的测试仅在 Linux 上运行。
VM 文件系统检查在 Linux guest 内运行，需要 root、Python 和 tar；
在仓库目录执行 `PVISOR_TEST_GUEST_FS_DIRS=/var/tmp:. mise run test-py -- tests.regression.test_vm_filesystem`，
分别检查 guest 根文件系统与挂载工作区。未配置目录时跳过，显式启用后检查失败会报错。

需要指定 Rust 集成测试或过滤条件时，在 `--` 后传给 nextest，例如：
`mise run test-rust -- pvisor-gateway -- --test llm_fixtures`。
nextest 不运行 doctest。请用 `mise run test-doc -- <package>` 单独验证文档示例。

## CI 分工

| 工作流 | 触发条件与职责 |
|---|---|
| [pVisor Benchmark](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml) | 面向 `main`、`develop` 和 `next` 的 PR 与推送：按变更选择检查，包括 PR 文档构建。手动运行包含性能对比。 |
| CI | 手动触发或由其他工作流调用，执行完整正确性检查，不做性能对比 |
| Documentation | 相关推送与手动运行构建双语站点；仅上游仓库的 `main` 部署 Pages |
| Nightly Build | 每日或在 `main` 手动运行，验证发行包并执行 KVM 回归 |
| Publish Release | 稳定版 `v*` 标签触发验证和发布。手动运行可构建候选版本，或从已验证的标签运行恢复指定渠道的发布。 |

用 `mise run ci-plan -- --base "$(git merge-base origin/main HEAD)"` 预览已提交变更的检查计划。
推送前先运行 `mise run ci-fast`。快速检查通过后，CI 并行执行计划选中的
Rust、Python 和 Node 检查、产品测试、macOS 任务及性能检查。
Linux 隔离任务要求用户命名空间与 FUSE，文件系统、网络和 Gateway 示例共用一次 release 构建。

将最终的 `CI` 设为必需检查。只有计划明确排除或复用已验证结果的任务才能跳过，
选中执行的任务必须成功。选择与重试规则见
[CI 执行计划](https://github.com/DeepLinkNext/pVisor/blob/main/CONTRIBUTING.md#ci-execution-plan)。

共享 action 用 mise 安装与本地相同的工具和 Python 开发依赖。`native-firmware` 输入启用 macOS 原生固件工具准备，`static-musl` 启用 Linux 系统编译库；工具版本统一来自 `mise.toml`。双平台 wheel 矩阵集中在一个可复用工作流中，manylinux 容器也安装 mise 并读取同一配置。PR 文档构建不会取消 Pages 部署。

## VM guest 启动

`pvisor-init` 同时提供共享的 `GuestConfig` 库和 `pvisor-init` 可执行文件。
`mise run guest:init` 使用 `rust-lld`，按 VM 架构构建 release Linux musl ELF，即使宿主使用 debug 配置也一样。产品 CLI 和 VM shim 共用这份输入。`mise run dev` 只准备 supervisor，不编译两个内核。

启用 `init-blob` 时，`crates/pvisor-vm/build.rs` 校验选定的 ELF，将它内嵌为 `/init.pvisor`，由它担任 guest PID 1。显式输入无效时构建失败。直接使用 Cargo 且未指定输入时，仍在独立的 `target/pvisor-init/` 目录编译 supervisor，避免与外层 Cargo 构建争抢产物锁。
调用方如果提供自定义 init，也必须放在同一路径。

CLI 和 shim 注入 `/.pvisor-guest.json`，传递 argv、环境变量、cwd、工作区挂载、
资源限制、可选网络配置和 shim agent 参数。supervisor 初始化 guest 文件系统和
控制台 I/O，挂载工作区、配置网络、直接启动工作负载并回收子进程。
退出时先通过 libkrun 私有的根文件系统 ioctl `0x7602` 上报工作负载退出码，
再 sync/reboot。非零退出码使 Execution 失败；VM 正常关机但未上报退出码时按 125 失败。

启动性能实测及测量范围见
[Guest init comparison](https://github.com/DeepLinkNext/pVisor/blob/555e750105e8072e0b85030dfb36226c66dae206/benchmark/pvisor/README.md#guest-init-comparison-apple-silicon)。

## 打包与命名

PyPI 分发名使用 `pvisor-sandbox`，Python 导入包、安装后的 CLI 和运行时 Rust crate 使用 `pvisor`；应用 crate 为 `pvisor-cli`，伴随 crate 使用 `pvisor-*`，
环境变量使用 `PVISOR_*`。wheel 文件名形如 `pvisor_sandbox-<version>-py3-none-<platform>.whl`。

## 构建环境

运行 `mise tasks deps build:product` 查看 Guest 前置任务。产品可执行文件、`libkrunfw.SOURCE` 和 `manifest.json` 默认位于 `target/product/PROFILE`。验证 VM 时使用这个目录，因为宿主 Cargo 构建可能覆盖 `target/PROFILE` 中的兼容副本。`mise run wheel` 根据清单中的摘要校验暂存文件。单独通过 PEP 517 构建 wheel 时从源码编译，无需安装 mise。

仓库使用 `mise.toml` 固定的 Rust 工具链、默认 LLVM backend 和平台 linker。`mise run setup` 安装当前架构的 guest target；guest supervisor 使用 Rust 自带 linker 构建成静态 Linux musl ELF。macOS VM 构建不需要 Zig。

| 产物 | Linux | Apple Silicon macOS |
|---|---|---|
| 宿主 CLI | 静态 Linux musl ELF | 原生 Darwin 可执行文件，签署 HVF entitlement |
| 内嵌 guest | 静态 Linux musl ELF | 静态 Linux musl ELF |
| `pvisor-vm` | 单一 Rust 运行时 crate | 单一 Rust 运行时 crate |
| guest 内核 | 构建时压缩并内嵌 | 构建时压缩并内嵌 |

`CARGO_TARGET_DIR` 指定原生构建目录，构建、安装、smoke、示例和场景任务共用此位置。
wheel 使用全新的暂存目录进行验证，避免误把 `dist/` 中的旧包当作本次产物。
Linux CLI 全静态链接 musl 并内嵌 VM 内核。构建所需的 Zig、cargo-zigbuild 和 Linux musl target 由 mise 安装及 `setup` 准备。Linux wheel 保留 manylinux_2_28
标签以支持 glibc Python 安装器。

文档任务通过 uv 隔离环境使用与 CI 相同的锁定版 Zensical，无需单独维护文档虚拟环境。

发布流程见[发布 pVisor](releasing.md)，运行时要求见[可复现示例](examples.md)。

私有运行时模块在 libkrun 1.19.3 基线上选择性回移植上游改进。来源提交、本地适配与验收限制见[上游同步记录](https://github.com/DeepLinkNext/pVisor/blob/main/crates/pvisor-vm/provenance/libkrun/UPSTREAM.md)；版本号不代表已完整升级到 1.19.6 或 2.0。

## VM API 边界

`pvisor_vm::api` 是运行时唯一的外部接口。它声明跨平台 struct 和 trait 方法签名，不包含条件编译或方法体。私有模块实现契约；调用方导入需要的 `VmConfiguration`、`VmRuntime`、`VmControl` 以及快照/RAM trait。平台服务由 `VmPlatform` 的 `RuntimeSupport` 提供。

CLI、shim、示例和 init 基准使用这套接口。寄存器/设备测试及硬件探针归属 `pvisor-vm` 内部。静态内核提取与打包由以下文件负责： `crates/pvisor-vm/build_kernel.rs`；既有构建环境变量兼容。固件数据 ABI 和操作系统 FFI 保持私有。历史 trace/receipt 标识和基准证据保留原名。

运行 `mise run test -- pvisor-vm`；macOS 使用既有 Hypervisor entitlement 签署其测试程序。真实 VM 测试需要宿主 HVF/KVM 权限；Linux 创建 VM 的测试需要 `/dev/kvm`。
