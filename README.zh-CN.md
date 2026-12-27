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

pVisor 兼容一组常用 Docker CLI 命令，并提供审查和接收 Agent 改动的命令。

- **更好的隔离性**：每个从镜像启动的容器使用[独立的 Linux 内核](docs/src/zh/security/executor-boundaries.md)，减少 Agent 运行工具时对宿主和其他任务的影响。
- **更节约资源**：启用[内存页共享](docs/src/zh/benchmarks/vm-memory/index.md)后，多个 Agent 使用相同的工具和库时，宿主只需为共享页保留一份副本。
- **提速智能体应用**：[惰性镜像](docs/src/zh/benchmarks/lazy-image-startup.md)按需加载内容，Agent 不必等整个镜像下载完就能开始运行工具。

在 Linux 上，用 `:stage` 挂载项目，Agent 的文件改动就不会直接写回工作区。容器退出后，用 `review` 查看差异、`apply` 接收选中的路径、`drop` 丢弃其余改动。

## 快速开始

### 在 Linux 上审查本机工具的改动

让 Shell 写两个文件，最后只保留问候文件。请在具备 [FUSE 和用户命名空间](docs/src/zh/start/installation.md#linux-setup)
的 Linux x86_64 上使用交互式终端。无需 VM 镜像或模型账号。Apple Silicon 用户可以[运行容器](#运行容器)。

使用[源码构建](docs/src/zh/start/installation.md#nightly-source)，或先检查现有 CLI。
`v0.4.0` 发布源码没有 `@host`，仅凭 pip 安装成功无法确定是否支持。

```bash
pvisor run --help
pvisor apply --help
pvisor drop --help
```

完整演示要求 `run` 帮助中有 `@host`、`apply` 中有 `--interactive`、`drop` 中有 `--reviewed`。
使用未占用的容器名（这里用 `edit-demo`）和新目录。在同一终端分段执行，遇到错误或结果不符就停止。

```bash
mkdir pvisor-demo && cd pvisor-demo && pwd
```

记下项目路径。`@host` 使用本机工具并暂存工作区写入：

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
`Hello from pVisor` 的 `hello.txt` 后才按 `a`。否则按 `q` 退出并停止。
选择器中的 `a` 表示全选。

写回成功后，检查项目并审查剩余改动：

```bash
cat hello.txt
test ! -e scratch.txt && echo 'scratch.txt: absent'
pvisor review edit-demo --diff
```

预期输出 `Hello from pVisor` 和 `scratch.txt: absent`。核对全部审查结果，包括项目差异之外的改动。
仅当剩余改动只有 `scratch.txt`
且确定不需要它时，执行**本次审查建议的整条带 `--reviewed` 的 `pvisor drop` 命令**。
写回前的 ID 已失效。没有建议命令或执行失败就停下并保留暂存区。丢弃成功后才释放容器名：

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
当前提供实验性的 Docker 兼容命令子集，包括基于镜像的
[`pvisor compose`](apps/cli/README.md#compose-command-profile-experimental)；
不提供 Docker Engine API，也不支持完整的 Compose 规范。

### 当前源码中的命令简写

在支持的 Unix 命令范围内，`alias docker=pvisor` 可以沿用熟悉的容器命令：
`inspect` 查询容器或镜像元数据，`kill` 只向容器发送信号，`export` 导出已停止容器的
rootfs tar。未知命令直接报错，不会作为主机任务执行。原生任务使用显式的 `spawn`，
也保留仅含选项的 `--config` / `--spec`
文件执行入口。使用 `inspect --files` 查看任务文件，`kill --session` 终止任务。
Docker 资源查找失败时不会回退到原生任务。
Shell alias 不会重定向 Docker SDK 的 socket，也不会替换子进程查找的可执行文件。

使用简写前先看 `pvisor --help`，旧构建可能直接在宿主上执行命令。
当前 `devel` 源码在 Linux x86_64/KVM 上将 **`pvisor -- COMMAND` 解释为 `pvisor run @root COMMAND`**。
命令在 VM 中执行，默认断网，写入暂存待审查。VM 可以读取宿主上可读的文件，包括凭据。
启动失败不会回退到宿主执行。需要交互式 Shell 时用 `run -it @root`。
要沿用原来的宿主直写行为，请显式使用 `pvisor spawn -- COMMAND`。

### 用 Agent 完成一个任务

跑通暂存演示后，[接入你已经在用的 Agent 或脚本](https://deeplinknext.github.io/pVisor/zh/guides/agents/)。
先在自己的项目里试一个小任务，检查 diff，再写回选中的文件或丢弃提案。
如果想先用练习项目，跟着 [Claude Code 修复任务教程](https://deeplinknext.github.io/pVisor/zh/guides/agents/claude-code/#repair-task)做一遍。

> 开发者预览：Agent 免审批运行仍需验证云模型和审批行为，
> 已有的受控客户端测试见 Agent 指南。pVisor 不会自动关闭 Agent 或 IDE 的审批。

`@host` 使用 `spawn --safe` 预设，无法落实所需控制时会拒绝启动。普通 `spawn` 任务默认在宿主上直接写入工作区。
接收或丢弃文件不会撤销远端 API 调用、数据库写入、费用，也不会撤销已经合入的文件。
详见[安全边界](https://deeplinknext.github.io/pVisor/zh/security/)。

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

按 `d` 预览所选文件。进入预览后，仅在写回目标和差异与审查结果一致时按 `a`。
写回成功后先验证文件，再清理容器：

```bash
cat project/hello.txt && pvisor rm edit
```

`:stage` 是 pVisor 扩展；普通 `:ro` 和 `:rw` 挂载行为保持不变。只有暂存挂载可以向
记录的宿主来源写回，不能接收 instance rootfs 的改动。退出后再审查；多个暂存挂载需用
`--mount` 选择。暂存挂载不能使用 `--rm` 或混合直接可写挂载。有剩余候选时，先按需
丢弃再删除实例。挂载选择和生命周期见[容器暂存挂载](docs/src/zh/reference/cli.md#container-staged-binds)。

在 Linux x86_64/KVM 上，`main` 构建还可以用 [`pvisor run @root` 运行宿主已安装的工具](docs/src/zh/reference/cli.md#run-host-tools)，
无需拉取镜像。它可以读取实时宿主文件系统，包括可读的凭据。用 `-v ../experiment:/:stage`
选择暂存改动的位置。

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
