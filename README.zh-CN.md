<div align="center">

<img src="docs/overrides/assets/logos/pvisor-logo.png" alt="PolicyVisor" width="420" />

# PolicyVisor

**面向 Agent 工作负载优化的容器运行时**

[English](README.md) · [简体中文](README.zh-CN.md)

[试用文件暂存](https://deeplinknext.github.io/pVisor/zh/start/first-run/#agent-style) · [安装](https://deeplinknext.github.io/pVisor/zh/start/installation/) · [文档](https://deeplinknext.github.io/pVisor/zh/) · [示例](examples/pvisor/README.md) · [英文文档](https://deeplinknext.github.io/pVisor/)

[![CI](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml/badge.svg?branch=main)](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml)
[![文档](https://img.shields.io/badge/docs-latest-blue)](https://deeplinknext.github.io/pVisor/zh/)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

</div>

pVisor 让你先运行工具或 Agent，再决定保留哪些文件改动。Linux 本地脚本用 `run @host`，
镜像容器用 `:stage` 挂载项目。暂存只控制写回，不会阻止读取或撤销外部操作。

- **更好的隔离性**：每个从镜像启动的容器使用[独立的 Linux 内核](docs/src/zh/security/executor-boundaries.md)，减少 Agent 运行工具时对宿主和其他任务的影响。
- **更节约资源**：启用[内存页共享](docs/src/zh/benchmarks/vm-memory/index.md)后，多个 Agent 使用相同的工具和库时，宿主只需为共享页保留一份副本。
- **提速智能体应用**：[惰性镜像](docs/src/zh/benchmarks/lazy-image-startup.md)按需加载内容，Agent 不必等整个镜像下载完就能开始运行工具。

## 快速开始

**已经会用 Docker？** 先[运行熟悉的镜像命令](#运行容器)。在 Linux 上，再试试
[`-v ./project:/work:stage`](docs/src/zh/start/first-run.md#docker-stage)：
镜像和脚本不用改，容器退出后再决定把哪些文件写回项目。

已安装 CLI？直接[运行本地脚本](#在-linux-上审查本机工具的改动)或[运行容器](#运行容器)。
还没安装？先看[安装指南](docs/src/zh/start/installation.md)。使用本仓库的默认
[源码构建](docs/src/zh/start/installation.md#nightly-source)时，在仓库根目录执行
`export PATH="$PWD/target/debug:$PATH"`，后续步骤都在同一终端完成。

<details>
<summary>只有源码和已构建的 CLI？不用 FUSE 或 VM 也能体验审查</summary>

准备好当前 Unix CLI、Python 3.10+ 和 `diff`，在源码仓库根目录运行（按需替换二进制路径）：

```bash
python3 examples/pvisor/02-changeset-management/approval.py target/debug/pvisor
```

预期看到一项删除提案，以及扩大选择被拒绝。无需 VM、FUSE、账号或真实任务。
可以在临时项目中[继续体验接受改动](examples/pvisor/02-changeset-management/README.md)。

</details>

### 在 Linux 上审查本机工具的改动

让 Shell 写两个文件，最后只保留问候文件。请在具备 [FUSE 和用户命名空间](docs/src/zh/start/installation.md#linux-setup)
的 Linux x86_64 上使用交互式终端。无需 VM 镜像或模型账号。Apple Silicon 用户可以[运行容器](#运行容器)。

先在实际运行任务的终端检查 Host 条件：

```bash
pvisor doctor
```

看到 `Host checks passed` 就可以尝试下面的演示，无需 VM 固件。否则先处理未通过的检查。
没有 `doctor`？请[核对安装路径和构建能力](docs/src/zh/start/installation.md#verify-installation)。
`v0.4.0` 标签没有 `@host`，不能只看版本号。

使用未占用的容器名（这里用 `edit-demo`）和新目录。在同一终端分段执行，遇到错误或结果不符就停止。

```bash
mkdir pvisor-demo && cd pvisor-demo && pwd
```

记下项目路径。`@host` 暂存当前工作区的写入；跨目录任务请从共同父目录启动：

```bash
pvisor run --name edit-demo --network none @host sh -c '
  echo "Hello from pVisor" > hello.txt
  echo "Temporary notes" > scratch.txt
'
```

停止其他写入进程。确认两个文件都没进入项目，再审查两项新增改动：

```bash
test ! -e hello.txt && test ! -e scratch.txt && echo 'Workspace unchanged'
pvisor review edit-demo --diff
```

预期看到 `Workspace unchanged`，且只有上面两个文件和对应内容。
打开只预选了 `hello.txt` 的选择器：

```bash
pvisor apply edit-demo --interactive --path hello.txt
```

按 `d` 查看差异。**仅在预览中**，确认目标与 `pwd` 一致，且唯一改动是新增内容为
`Hello from pVisor` 的 `hello.txt` 后才按 `y`。否则按 `q` 退出并停止。
选择器中的 `a` 表示全选。

写回成功后，检查项目并审查剩余改动：

```bash
cat hello.txt
test ! -e scratch.txt && echo 'scratch.txt: absent'
pvisor review edit-demo --diff
```

预期输出 `Hello from pVisor` 和 `scratch.txt: absent`，差异里只剩 `scratch.txt`。
以下命令会先列出本次要丢弃的全部路径，**保留 `-i`**：

```bash
pvisor drop -i edit-demo
```

确认目录正确、只列出 `scratch.txt`，且显示 `0 environment; 0 unclassified`，才输入 `y` 回车。
直接回车取消。若有变化或命令失败，保留现场，不要去掉 `-i` 重试。丢弃成功后再释放名称：

```bash
pvisor rm edit-demo
```

问候文件会留在项目中。故障处理和[可选的 `--reviewed` 自动化流程](docs/src/zh/start/first-run.md#automation)
见[文件暂存教程](docs/src/zh/start/first-run.md#agent-style)。

### 运行容器

如需为镜像示例安装发行版 CLI，使用 Python 3.10 或更新版本：

```bash
python3 -m venv ~/.venvs/pvisor
source ~/.venvs/pvisor/bin/activate
python -m pip install pvisor-sandbox
command -v pvisor
pvisor --version
```

[安装指南](https://deeplinknext.github.io/pVisor/zh/start/installation/)还包含 Homebrew、
原生安装包，以及运行各示例所需的平台检查步骤。

Linux x86_64 上准备 KVM，Apple Silicon macOS 上准备 Hypervisor.framework，然后运行：

```bash
pvisor run --rm alpine:3.20 echo hello
```

预期输出 `hello`。命令在独立 Linux VM 中执行，退出后删除该容器。首次使用会下载镜像。
[Docker 上手教程](https://deeplinknext.github.io/pVisor/zh/start/first-run/#docker-style)
包含保持沙箱运行、执行后续命令、检查状态和清理的步骤。

| 想做什么 | 挂载方式 | 写入何时进入宿主项目 |
| --- | --- | --- |
| 只读源码 | `:ro` | 不能通过该挂载写入 |
| 直接生成文件 | `:rw` | 立即写入 |
| 先检查再接收 | `:stage`（Linux） | 仅在 `apply` 后；用 `--name`，不加 `--rm` |

当前提供实验性的 Docker 兼容命令子集，包括基于镜像的
[`pvisor compose`](apps/cli/README.md#compose-command-profile-experimental)；
不提供 Docker Engine API，也不支持完整的 Compose 规范。

### 按任务选择运行环境

| 目的 | 选择 | 注意事项 |
| --- | --- | --- |
| 在 Linux 上离线运行本地脚本，审查改动 | [`run @host`](docs/src/zh/start/first-run.md#agent-style) | 使用宿主内核，暂存工作区改动。只支持 `--network none`，无法落实所需控制时拒绝启动。 |
| 使用独立内核，限制工具可见的宿主文件 | `run IMAGE` | 把工具装进镜像，只挂载必要目录。Linux 上需审查时用 [`:stage`](docs/src/zh/reference/cli.md#container-staged-binds)，不用 `:rw`。要让 guest 离线执行，指定 `--network none`。 |
| 在 VM 内复用宿主工具，无需镜像 | [`run @root`](docs/src/zh/reference/cli.md#run-host-tools)（Linux x86_64/KVM） | guest 默认断网。写入会暂存，但 VM 能读取实时宿主文件，包括可读的凭据。 |

暂存只控制写回，不限制读取或联网。需要远程模型时，启动前先[选择凭据和网络策略](docs/src/zh/guides/agents/index.md#controls)。
`drop` 无法撤销 API 调用、数据库写入、费用或已合入的文件。

### 当前源码中的命令简写

在支持的 Unix 命令范围内，`alias docker=pvisor` 可以沿用熟悉的容器命令：
`inspect` 查询容器或镜像元数据，`kill` 只向容器发送信号，`export` 导出已停止容器的
rootfs tar。未知命令直接报错，不会作为主机任务执行。原生任务使用显式的 `spawn`，
也保留仅含选项的 `--config` / `--spec`
文件执行入口。使用 `inspect --files` 查看任务文件，`kill --session` 终止任务。
Docker 资源查找失败时不会回退到原生任务。
Shell alias 不会重定向 Docker SDK 的 socket，也不会替换子进程查找的可执行文件。

使用简写前先看 `pvisor --help`，旧构建可能直接在宿主上执行命令。
当前源码在 Linux x86_64/KVM 上将 **`pvisor -- COMMAND` 解释为 `pvisor run @root COMMAND`**。
启动失败不会回退到宿主执行。在 `--` 前加 `--timeout` 等原生任务选项会改走 `spawn`。
普通宿主 `spawn` 默认直写；`spawn --safe` 暂存工作区改动，但可能按程序名放行模型 API。

### 用 Agent 完成一个任务

跑通暂存演示后，[接入你已经在用的 Agent 或脚本](https://deeplinknext.github.io/pVisor/zh/guides/agents/)。
先在自己的项目里试一个小任务，检查 diff，再写回选中的文件或丢弃提案。
如果想先用练习项目，跟着 [Claude Code 修复任务教程](https://deeplinknext.github.io/pVisor/zh/guides/agents/claude-code/#repair-task)做一遍。

> 开发者预览：Agent 免审批运行仍需验证云模型和审批行为，
> 已有的受控客户端测试见 Agent 指南。pVisor 不会自动关闭 Agent 或 IDE 的审批。

<a id="linux-预览宿主工具与容器暂存挂载"></a>

## 审查容器中的文件改动（Linux 预览）

选择一个新目录和未占用的容器名，用 `:stage` 挂载项目：

```bash
mkdir project
pvisor run --name edit -v ./project:/workspace:stage alpine:3.20 \
  sh -c 'echo "Hello from a VM" > /workspace/hello.txt'
pvisor review edit --diff
```

运行和审查均成功，且只新增了内容为 `Hello from a VM` 的 `hello.txt` 时，打开选择器：

```bash
pvisor apply edit --interactive --path hello.txt
```

按 `d` 预览所选文件。进入预览后，仅在写回目标和差异与审查结果一致时按 `y`。
写回成功后先验证文件，再清理容器：

```bash
cat project/hello.txt && pvisor rm edit
```

`:stage` 是 pVisor 扩展；普通 `:ro` 和 `:rw` 挂载行为保持不变。只有暂存挂载可以向
记录的宿主来源写回，不能接收 instance rootfs 的改动。退出后再审查；多个暂存挂载需用
`--mount` 选择。暂存挂载不能使用 `--rm` 或混合直接可写挂载。有剩余候选时，先按需
丢弃再删除实例。挂载选择和生命周期见[容器暂存挂载](docs/src/zh/reference/cli.md#container-staged-binds)。

## 执行与集成

pVisor 也为 Agent 推理、评测和 RL 后训练提供执行环境。资源共享和空闲内存回收用于管理机器容量，
执行记录和暂存改动用于检查结果。具体能力取决于接口、执行器和平台。

- 现有实验：`pvisor spawn` **计划退役**，尚未设定移除日期。已有脚本可继续使用；新工作负载优先用 `pvisor run`，迁移前请核对[参数兼容范围](docs/src/zh/reference/cli.md#spawn-migration)。
- Agent 插件：[Pi、DSH 和 Codex 任务适配器](docs/src/zh/guides/agents/plugins.md)沿用原生 `spawn → review → apply/drop`；不接管 Agent 内置工具。
- 嵌入式运行时：集成 [Rust runtime](crates/pvisor/README.md)。
- 平台 API：使用[本地 daemon](apps/cli/DAEMON.md)接入 Linux/KVM 上部分 OpenSandbox/E2B SDK profile，或使用 [containerd shim](apps/shim/README.md)。
- 容器工作流：实验性的 [Docker 风格 CLI](apps/cli/README.md#docker-command-profile-experimental)为每个从镜像启动的容器运行一个 VM。

这些接口分别定义生命周期和能力范围。Daemon 不提供暂存文件的审查和写回；容器暂存挂载有独立的 review/apply/drop 契约。
需要调用脚本示例时，从 [VM 工具执行教程](https://deeplinknext.github.io/pVisor/zh/start/infrastructure/)开始；
各接口的区别见[接入矩阵](https://deeplinknext.github.io/pVisor/zh/guides/infrastructure/integration/)。

### 试用实验性的 Rust guest kernel

在具备 KVM 的 Linux x86_64 主机上，使用内嵌 Rust guest kernel 的 `pvisor`。
从当前源码执行 `mise run build` 即可构建。下面只为这次运行切换固件：

```bash
PVISOR_GUEST_KERNEL=rust-native pvisor run --rm --cpus 2 --memory 16m alpine:3.20 echo hello
```

预期输出 `hello`。Linux 固件仍是默认值；如果之前用 `export` 设置了变量，
执行 `unset PVISOR_GUEST_KERNEL` 切回 Linux。x86_64 上的 Rust 固件支持
1–64 个 vCPU，内存下限为 16 MiB 与每个 vCPU 1.5 MiB（总量向上取整）中的较大值。
实际负载可能需要更多内存。目前不支持快照和恢复。详见
[Rust guest kernel README](pvisor-kernel/README.md#experimental-selection)。

## 文档

- [pVisor 0.4.0 发布说明](docs/src/zh/community/changelog.md#v040)
- [安装指南](https://deeplinknext.github.io/pVisor/zh/start/installation/)：准备并检查环境
- [首次运行](https://deeplinknext.github.io/pVisor/zh/start/first-run/)：运行容器或审查暂存任务，并清理环境
- [Agent 接入](https://deeplinknext.github.io/pVisor/zh/guides/agents/)：配置命令、凭据和网络访问
- [CLI 参考](https://deeplinknext.github.io/pVisor/zh/reference/cli/)：命令与配置
- [基准测试](https://deeplinknext.github.io/pVisor/zh/benchmarks/)：测量结果与实验条件
- [架构](https://deeplinknext.github.io/pVisor/zh/design/architecture/)：执行机制与职责划分

## 参与开发

按 [CONTRIBUTING.md](CONTRIBUTING.md)配置工具链并运行相应检查。
使用 [Discussions](https://github.com/DeepLinkNext/pVisor/discussions)讨论问题，
通过 [SECURITY.md](SECURITY.md)报告安全漏洞。

## 许可证

[Apache-2.0](LICENSE)。随附第三方组件见 [NOTICE](NOTICE)。
