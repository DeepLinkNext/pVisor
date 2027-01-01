<div align="center">

<img src="docs/overrides/assets/logos/pvisor-logo.png" alt="pVisor" width="360" />

# pVisor

**面向 AI Agent 和云工作负载的轻量级容器运行时，兼具 Docker 的易用性与虚拟机的隔离能力。**

[快速开始](#快速开始) · [Agent 工作流](#agent-工作流) · [基准测试](#基准测试) · [使用文档](https://deeplinknext.github.io/pVisor/zh/) · [English](README.md)

[![CI](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml/badge.svg?branch=main)](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml)
[![文档](https://img.shields.io/badge/docs-latest-blue)](https://deeplinknext.github.io/pVisor/zh/)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

</div>

用 `run` 启动 OCI 镜像，用 `exec` 在同一个容器里执行下一条命令。要看输出，用 `logs`；用完后，执行 `rm` 删除容器。每个镜像容器都在独立的虚拟机中运行，有自己的内核，无需 Docker 守护进程。

## 为 AI Agent 运行工具

Agent 只跑一条测试时，可能用不到镜像里的大部分工具。如果镜像已经[发布为 Image Pack](docs/src/zh/reference/shared-image-cache.md)，新的 CI 节点就不必等整个镜像下载完。工具读到哪部分，节点再下载哪部分。

并行评测时，[每个镜像容器都有独立内核](docs/src/zh/security/executor-boundaries.md)。如果多台虚拟机加载相同的库或数据，可以用 `-M` 开启[内存页共享](docs/src/zh/benchmarks/vm-memory/index.md)，减少内存中的重复副本。

你可以只挂载任务需要的项目目录。在 Linux 上，用 `:stage` 让 Agent 在容器里修改文件、运行测试，等它退出后再决定哪些改动写回原目录。

## 快速开始

### 运行容器

请使用支持 **KVM 的 Linux x86_64** 或支持 **Hypervisor.framework 的 Apple Silicon macOS**。
[安装指南](docs/src/zh/start/installation.md)包含平台检查、Homebrew 和原生包安装步骤。
如果已有 Python 3.10+，可以在虚拟环境中安装发行版 CLI：

```bash
python3 -m venv ~/.venvs/pvisor
source ~/.venvs/pvisor/bin/activate
python -m pip install pvisor-sandbox
pvisor --version
pvisor --help
```

pip 安装的是发行版，不是当前仓库的源码。新开终端后需再次运行
`source ~/.venvs/pvisor/bin/activate`，用 `command -v pvisor` 确认当前使用的安装路径。

如果帮助中列出了 `doctor`，先运行 `pvisor doctor`。如果 `pvisor doctor --help` 列出了
`--check-vm`，可用 `pvisor doctor --check-vm` 让脚本在无法创建空 VM 或找不到固件时停止。
旧版请检查 `pvisor doctor --json` 中的 `vm.can_create_vm` 和 `vm.firmware`。
[解决前置条件问题](docs/src/zh/start/installation.md#docker-prerequisites)后，用 Alpine 验证客户机能否启动：

```bash
pvisor run --rm --network none alpine:3.20 echo hello
```

你应该能看到 `hello`。`--network none` 只关闭客户机的网络，首次运行时宿主仍要下载 Alpine。命令退出后，`--rm` 删除容器，保留镜像缓存。

### 从 Docker 迁移

熟悉的 `run`、`ps -a`、`exec`、`logs`、`stop` 和 `rm` 仍然可用。
pVisor 管理自己的容器和镜像，不连接 Docker 守护进程。替换脚本中的 `docker` 前，先用
`pvisor run --help` 核对支持的参数。

对于 Compose，先在可信项目中选择一个文件，运行 `pvisor compose -f compose.yaml config -q`，
检查配置是否符合支持的子集，避免打印解析后的环境变量。如果 `pvisor compose config --help`
列出了 `--check-binds`，启动前还可以核对宿主路径：

```bash
pvisor compose -f compose.yaml config --check-binds
```

确认每条路径都属于当前项目。可写挂载会立即修改宿主文件，输入目录建议加 `:ro`。
这一步不拉取镜像、不检查命名卷，也不启动虚拟机。准备好后再运行 `pvisor compose -f compose.yaml up -d`。

### 试用当前源码版

如果帮助中没有 `onboard`，请先[从源码构建](docs/src/zh/start/installation.md#nightly-source)，再在同一终端核对 `pvisor --help`。
运行 `pvisor doctor --verbose` 查看平台详情，再用 `pvisor onboard --demo`
在临时 Alpine 项目中验证隔离和单次写回。在可信项目中，`pvisor onboard` 还可能下载并缓存工具链镜像。

**需要 VM 内的原生 Codex？** 先用 `pvisor agent --help` 检查安装。两种工作流都需要与 `pvisor` 同目录的 `pvisor-agent`。在可信项目中使用 `pvisor agent codex`，它会直接写入当前目录，使用独立的登录卷。首次使用可运行 `pvisor agent codex -- login --device-auth`。

**已登录宿主 Codex，想先审查再写回？** 用当前源码[让 Codex 委派 VM 任务来修复失败测试](docs/src/zh/guides/agents/codex.md#codex-vm)。审查代码和更新说明，只把代码写回。

```bash
pvisor agent delegate codex "修复失败的测试"
```

**没有模型账号？** 用 Alpine 里的 Shell 生成一份结果和一份临时文件，预览后只接收结果。

- [Apple Silicon Mac 上用 VM 工作区挑选文件](docs/src/zh/start/first-run.md#macos-stage)
- [Linux KVM 上用容器暂存挂载挑选文件](#审查容器中的文件改动linux-预览)

### 在同一台虚拟机中继续执行命令

选择一个未占用的容器名，在同一个终端执行：

```bash
pvisor run -d --name worker --network none alpine:3.20 sleep 600
pvisor ps
pvisor exec worker sh -c 'echo "tests passed" > /tmp/result.txt'
pvisor exec worker cat /tmp/result.txt
pvisor stop worker
pvisor rm worker
```

第二次 `exec` 会输出 `tests passed`。这个文件位于虚拟机内，不在你的项目中。删除容器时，它也会随容器写层一起删除。

pVisor 支持[一部分 Docker CLI 命令](apps/cli/README.md#docker-command-profile-experimental)和[实验性 Compose 工作流](apps/cli/README.md#compose-command-profile-experimental)，不提供 Docker Engine API，也不支持完整的 Compose 规范。

## Agent 工作流

编程 Agent 修复一个测试时，可能还会重写依赖锁文件，或留下一批构建产物。你可以通过挂载方式决定这些写入如何影响项目：

| 挂载方式 | 写入行为 |
| --- | --- |
| `./project:/work:ro` | 容器不能通过该挂载写入。 |
| `./project:/work:rw` | 改动立即写入宿主目录。 |
| `./project:/work:stage` | 改动先暂存，确认接收后才写回。仅限 Linux。 |

在 Apple Silicon Mac 上，[用断网的镜像 VM 暂存当前目录](docs/src/zh/start/first-run.md#macos-stage)。用 `--workspace-stage` 指定项目外的暂存区，再用同一路径执行 `review`、`apply -i` 和 `drop -i`。

<a id="linux-预览宿主工具与容器暂存挂载"></a>
<a id="审查容器中的文件改动linux-预览"></a>

### 从容器里选一个文件写回项目

在支持 KVM 的 Linux 上，[确认 CLI 支持暂存挂载](https://deeplinknext.github.io/pVisor/zh/start/installation/#verify-installation)。用 Shell 代替 Agent 写一个结果文件和一个临时文件，不需要模型账号。选一个新目录和未占用的容器名。不要加 `--rm`，否则无法在退出后审查这两个文件。

```bash
mkdir project && pvisor run --name edit --network none \
  -v ./project:/work:stage alpine:3.20 \
  sh -ec 'echo useful > /work/result.txt; echo temporary > /work/scratch.txt'
```

运行成功后，`ls` 应显示空目录，`review` 则会列出两个新增文件：

```bash
ls -A project
pvisor review edit --diff
```

停止其他写入进程。打开选择器，只预选 `result.txt`：

```bash
pvisor apply edit --interactive --path result.txt
```

按 `d` 预览。确认目标是刚创建的项目目录，且唯一改动是新增内容为 `useful` 的 `result.txt`，再按 `y`。否则按 `q` 退出并停止。

```bash
cat project/result.txt
pvisor review edit --files
```

第一条命令应输出 `useful`，第二条应只列出 `scratch.txt`。要丢弃它，先核对确认界面上的清单。只有这一项时，才输入 `y` 并回车。直接回车会取消操作。

```bash
pvisor drop -i edit && pvisor rm edit
```

项目中会留下 `result.txt`。如果有多个暂存挂载，请[按容器内的路径分别选择](https://deeplinknext.github.io/pVisor/zh/reference/cli/#container-staged-binds)。

### 在 Linux 上审查本机工具的改动

工具已经装在 Linux 本机时，可以用 `run @host` 暂存当前工作区的改动。这个模式使用宿主内核，不启动虚拟机，需要 [FUSE 和用户命名空间](https://deeplinknext.github.io/pVisor/zh/start/installation/#linux-setup)，只支持离线运行。

`v0.4.0` 发行版没有 `run @host`。请使用[当前源码构建](https://deeplinknext.github.io/pVisor/zh/start/installation/#nightly-source)，或[核对已安装的命令](https://deeplinknext.github.io/pVisor/zh/start/installation/#verify-installation)。不同构建可能显示相同版本号。

<details>
<summary>不用虚拟机，试跑一个本地脚本</summary>

在终端运行 `pvisor doctor`，看到 `Host checks passed` 后再继续。
选择未占用的名称和新目录。分段执行，遇到错误或结果不符就停止。

```bash
mkdir pvisor-demo && cd pvisor-demo && pwd
```

```bash
pvisor run --name edit-demo --network none @host sh -c '
  echo "Hello from pVisor" > hello.txt
  echo "Temporary notes" > scratch.txt
'
```

```bash
test ! -e hello.txt && test ! -e scratch.txt && echo 'Workspace unchanged'
pvisor review edit-demo --diff
```

预期看到 `Workspace unchanged`，且只有上面两项新增改动。停止其他写入进程，然后选择问候文件：

```bash
pvisor apply edit-demo --interactive --path hello.txt
```

按 `d` 预览。确认写回目录与 `pwd` 一致、只选中了 `hello.txt` 且内容正确，才按 `y`。否则按 `q` 退出并停止。

```bash
cat hello.txt
test ! -e scratch.txt && echo 'scratch.txt: absent'
pvisor review edit-demo --diff
```

预期看到 `Hello from pVisor`、`scratch.txt: absent`，差异里只剩 `scratch.txt`。
确认丢弃清单与预期一致，且显示 `0 environment; 0 unclassified`，才输入 `y` 回车。

```bash
pvisor drop -i edit-demo && pvisor rm edit-demo
```

故障处理和分步审批见[首次运行教程](https://deeplinknext.github.io/pVisor/zh/start/first-run/#agent-style)。

</details>

<details>
<summary>没有虚拟机或 FUSE？不启动任务也能预览审批流程</summary>

准备好已构建的 Unix CLI、Cargo、已缓存的 Rust 依赖、Python 3.10+ 和 `diff`，在源码仓库根目录执行：

```bash
python3 examples/pvisor/02-changeset-management/approval.py target/debug/pvisor
```

[离线示例](examples/pvisor/02-changeset-management/README.md)会预览一次删除，并演示扩大选择范围后，原来的批准为什么不能复用。

</details>

**暂存控制的是写回，不限制读取，也不能撤销外部操作。** 只挂载 Agent 需要的目录。
`drop` 无法撤销已接受的修改、API 调用或费用。如果要在虚拟机里使用宿主工具，
[`run @root`](https://deeplinknext.github.io/pVisor/zh/reference/cli/#run-host-tools) 会暂存写入，但客户机能看到宿主上可读的文件，包括凭据。
连接模型前请检查[凭据和网络权限](https://deeplinknext.github.io/pVisor/zh/guides/agents/#controls)。pVisor 不会关闭 Agent 或 IDE 的审批机制。

## 基准测试

在[一组 Linux/KVM 实验](docs/src/zh/benchmarks/lazy-image-startup.md)中，Docker 完整拉取 OCI 镜像，pVisor 使用默认的 Linux 客户机，按需读取 Image Pack。两者都从空缓存开始，访问同一台本地 HTTPS 服务器。计时前已完成 Image Pack 的发布。

| Python 3.12 slim 中的任务 | Docker：传输量 / 首次输出 | pVisor：传输量 / 首次输出 |
| --- | ---: | ---: |
| 用 Shell 读取系统版本 | 41.31 MiB / 1,437 ms | 1.26 MiB / 253 ms |
| 用 Python 执行 SQLite 查询 | 41.31 MiB / 1,474 ms | 4.77 MiB / 519 ms |

两列都取 30 轮的中位数。传输量只计响应正文，统计到任务退出为止。耗时从开始拉取算到首次正确输出。复用缓存后，Docker 更早返回 SQLite 结果（132 ms，pVisor 为 333 ms）。普通镜像拉取不会自动使用 Image Pack。

在[另一组内存实验](docs/src/zh/benchmarks/vm-memory/index.md)中，四台 Linux 虚拟机各自加载了相同的 64 MiB 数据。空闲 10 秒后，整组 PSS 在关闭页共享时为 475 MiB，开启后为 281 MiB。代价是完整读回数据的时间从 244 ms 增至 471 ms。每种配置只测了一次。各虚拟机加载不同数据时，节省的内存较少。

## 执行与集成

| 想做什么 | 从这里开始 |
| --- | --- |
| 运行编程 Agent | [Claude Code](docs/src/zh/guides/agents/claude-code.md) · [Codex](docs/src/zh/guides/agents/codex.md) · [Agent 插件](docs/src/zh/guides/agents/plugins.md) |
| 在 CI 中审批修改 | [CI 指南](docs/src/zh/guides/ci.md) · [审查与写回](docs/src/zh/guides/review-apply.md) |
| 并行评测或运行强化学习任务 | [VM 工具执行](docs/src/zh/start/infrastructure.md) · [接入矩阵](docs/src/zh/guides/infrastructure/integration.md) |
| 集成运行时 | [Rust](crates/pvisor/README.md) · [containerd shim](apps/shim/README.md) · [本地 Daemon](apps/cli/DAEMON.md) |
| 试用实验性 Rust 客户机内核 | [构建、选择与限制](guest/kernel/README.md#experimental-selection) |

Linux/KVM 上的 Daemon 支持部分 OpenSandbox 和 E2B SDK 接口，不提供暂存文件的审批与写回。
[原生任务](https://deeplinknext.github.io/pVisor/zh/reference/cli/#run-task)请用 `pvisor run --config FILE`。普通宿主任务默认直接写入工作区。

## 文档

[安装指南](docs/src/zh/start/installation.md) · [首次运行](docs/src/zh/start/first-run.md) · [CLI 参考](docs/src/zh/reference/cli.md) · [示例](examples/pvisor/README.md) · [架构](docs/src/zh/design/architecture.md) · [全部基准测试](docs/src/zh/benchmarks/index.md) · [发布说明](docs/src/zh/community/changelog.md)

## 参与开发

按 [CONTRIBUTING.md](CONTRIBUTING.md) 配置开发和测试环境。欢迎在 [Discussions](https://github.com/DeepLinkNext/pVisor/discussions) 讨论问题，安全漏洞请通过 [SECURITY.md](SECURITY.md) 报告。

## 许可证

[Apache-2.0](LICENSE)。随附第三方组件见 [NOTICE](NOTICE)。
