<h1 align="center" id="pvisor"><img src="docs/overrides/assets/logos/pvisor-logo.png" alt="pVisor" width="280" /></h1>

<div align="center">

**Beyond Containers. Built for Agents.**

一款对 AI Agent 友好的沙箱与容器运行时，在兼容 Docker 工作流的基础上，提供虚拟机级隔离、可追溯的执行历史、可审阅的变更以及更高效的资源管理。

[快速开始](#快速开始) · [交互演示](https://deeplinknext.github.io/pVisor/zh/#staged-task-demo) · [审阅改动](#审阅暂存改动) · [基准测试](#基准测试) · [文档](https://deeplinknext.github.io/pVisor/zh/) · [English](README.md)

[![CI](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml/badge.svg?branch=main)](https://github.com/DeepLinkNext/pVisor/actions/workflows/pvisor-benchmark.yml)
[![文档](https://img.shields.io/badge/docs-latest-blue)](https://deeplinknext.github.io/pVisor/zh/)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

</div>

<a id="为-ai-agent-运行工具"></a>

## 为什么选择 pVisor？

**用独立虚拟机运行现有镜像，由你决定哪些改动写回项目。**
编程 Agent 在暂存工作区里构建和测试补丁时，你可以继续编辑原项目。
审阅差异后，只写回需要的文件，再复测实际保留的改动。
如果运行的是需要实时保存数据的数据库，直接挂载持久卷即可。

| | 如何评估 |
| --- | --- |
| **兼容** | 沿用 OCI 镜像和[熟悉的 Docker 命令](#从-docker-迁移)，无需 Docker 守护进程。 |
| **隔离** | 每个镜像容器[独享一台 VM 和客户机内核](docs/src/zh/security/executor-boundaries.md)。挂载和网络权限由你指定。 |
| **可控** | [审阅暂存区的差异](#审阅暂存改动)后再写回。普通可写挂载则直接修改宿主文件。 |
| **高效** | 按需读取[已发布的 Image Pack](docs/src/zh/reference/shared-image-cache.md)，或让多台 VM 共享相同的内存页。[对比收益与代价](#基准测试)。 |

## 快速开始

<a id="运行容器"></a>

### 用发行版运行容器

使用支持 **KVM 的 Linux x86_64** 或支持 **Hypervisor.framework 的 Apple Silicon Mac**。
宿主需要访问 GitHub 和 Docker Hub，无需 Docker 守护进程、模型账号或 API 密钥。
[检查运行环境](docs/src/zh/start/container-quickstart.md) · [改用 pip 或 Homebrew](docs/src/zh/start/installation.md)

以普通用户身份运行项目的 [Shell 安装脚本](scripts/install.sh)：

```sh
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install.sh | sh
```

看到 `Installed pVisor` 后，在当前终端选用稳定版 CLI。安装脚本不会修改 Shell 启动文件。

```sh
export PATH="$HOME/.local/share/pvisor/cli/current/bin:$PATH"
command -v pvisor
pvisor --version
```

确认路径以 `cli/current/bin/pvisor` 结尾，再运行 Alpine：

```sh
pvisor run --rm --network none alpine:3.20 echo hello
```

```text
hello
```

`hello` 来自客户机。首次运行时，宿主下载 Alpine，客户机按 `--network none` 离线运行。
退出后，`--rm` 删除容器，保留镜像缓存。如果下载成功但 VM 启动失败，请[检查虚拟化权限](https://deeplinknext.github.io/pVisor/zh/start/installation/#docker-prerequisites)。

### 从 Docker 迁移

pVisor 管理自己的镜像和容器，支持[部分 Docker CLI 命令](apps/cli/README.md#docker-command-profile-experimental)
和[实验性 Compose 工作流](apps/cli/README.md#compose-command-profile-experimental)。
依赖 Docker Socket 或 Docker Engine API 的客户端仍需 Docker Engine。

### 在同一台虚拟机中继续执行命令

用 `run -d` 返回的 ID 操作新容器，避免启动失败后误操作同名容器。在同一终端执行：

```sh
cid=$(pvisor run -d --network none alpine:3.20 sleep 600) &&
test -n "$cid" &&
pvisor exec "$cid" sh -c 'echo "inside the VM" > /tmp/result.txt' &&
pvisor exec "$cid" cat /tmp/result.txt
```

第二次 `exec` 应输出 `inside the VM`。这个文件在虚拟机里，不在你的项目中。确认结果后，删除本次容器及其可写层：

```sh
test -n "$cid" && pvisor stop "$cid" && pvisor rm "$cid"
```

任一步失败都请先停止，重试前[检查容器状态](https://deeplinknext.github.io/pVisor/zh/start/first-run/#docker-cleanup)。

### 试用当前源码版

稳定版 `0.4.0` 可以运行上面的示例，但没有 `doctor`、`review --files`、`drop -i` 和 `--workspace-stage`。
要走完下面的审阅流程，请[从源码构建](https://deeplinknext.github.io/pVisor/zh/start/installation/#nightly-source)，
确认 `command -v pvisor` 输出的路径以 `target/debug/pvisor` 结尾，再执行：

```bash
pvisor doctor --check-vm && pvisor onboard --demo
```

预检确认能创建 VM 且能找到固件。演示在临时 Alpine 项目中验证隔离和单次写回，无需模型账号。

## 选择文件写入方式

镜像容器有自己的可写层。挂载目录中的改动何时进入项目，取决于挂载方式：

| 挂载方式 | 写入行为 |
| --- | --- |
| `./project:/work:ro` | 容器不能通过该挂载写入。 |
| `./project:/work:rw` | 改动立即写入宿主目录。 |
| `./project:/work:stage` | 改动先暂存，确认接收后才写回。仅限 Linux。 |

持久化服务数据请用托管卷。`:stage` 仅适用于宿主目录的绑定挂载，不能与 `--rm`、直写挂载或可写卷一起使用。导入期间请暂停宿主侧修改。详见[暂存挂载规则与存储后端](apps/cli/README.md#staged-container-binds-linux-only)。

在 Apple Silicon Mac 上，[用离线 VM 暂存当前目录](https://deeplinknext.github.io/pVisor/zh/start/first-run/#macos-stage)。
用 `--workspace-stage` 指定项目外的暂存区，再用这个路径执行 `review`、`apply -i` 和 `drop -i`。

### 在 Agent 继续工作时审阅已保存的版本

**当前源码版 · Linux x86_64/KVM 与 RNGK。** [工作区版本](https://deeplinknext.github.io/pVisor/zh/reference/cli/#workspace-versions)
已合入 `main`（[#365](https://github.com/DeepLinkNext/pVisor/pull/365)），稳定版 `0.4.0` 尚未提供。
版本记录已确认的文件状态，不记录每次编辑，也不保存运行中的进程。

<details>
<summary>固定版本、在新 VM 里复测并预览写回</summary>

先用 `pvisor doctor --workspace .` 检查项目。独立 OCI 容器只有一个符合条件的 `:stage` 挂载时，
可用 `run --versioned` 禁止回退到普通暂存。接纳或丢弃改动前，用 `pvisor history NAME` 查看版本。

1. 暂停写入，在宿主用 `pvisor history pin NAME tested` 同步并固定当前文件。
   如果要固定已有版本，用 `pvisor history pin NAME@3 tested`。
2. 恢复工作后，用 `pvisor review NAME@tested --diff` 查看差异，或用 `pvisor exec NAME@tested COMMAND`
   在新的离线 VM 里执行命令。`tested` 只是标签，不证明测试已通过。
3. 确认来源已退出后，用 `pvisor apply NAME@tested --all --dry-run --diff` 预览写回。
   要核对写回记录，另用 `pvisor history NAME --applied`。

全部写回或丢弃后，宿主固定的版本仍会保留。用 `pvisor history NAME --pinned` 核对。
重启或删除容器前，确认不再需要这些版本，再用 `pvisor history unpin NAME@tested` 逐一解除固定。

</details>

<a id="linux-预览宿主工具与容器暂存挂载"></a>
<a id="审查容器中的文件改动linux-预览"></a>
<a id="从容器里选一个文件写回项目"></a>

### 审阅暂存改动

**Linux/KVM · 请先[核对 CLI 支持的选项](https://deeplinknext.github.io/pVisor/zh/start/installation/#verify-installation)。**
让 Shell 代替 Agent 写两个文件，你只保留一个。在新目录里用 `pvisor ps -a` 确认 `edit` 未被占用。
分段执行，遇到错误或结果不符就停止。

```bash
mkdir stage-demo &&
pvisor run --name edit --network none \
  -v ./stage-demo:/work:stage alpine:3.20 \
  sh -ec 'echo useful > /work/result.txt; echo temporary > /work/scratch.txt' &&
ls -A stage-demo &&
pvisor review edit --diff
```

`ls` 应没有输出，差异中应有**两个新增文件**：`result.txt` 和 `scratch.txt`。
停止其他写入进程，再打开选择器：

```bash
pvisor apply edit --interactive --path result.txt
```

按 `d` 预览。确认目标是 `stage-demo`，且只新增内容为 `useful` 的 `result.txt`，再按 `y`。否则按 `q` 退出并停止。

```bash
cat stage-demo/result.txt &&
pvisor review edit --files
```

应看到 `useful`，待处理清单里只剩 `scratch.txt`。如果无法确认写回结果，重试或丢弃前先[核对写回历史](https://deeplinknext.github.io/pVisor/zh/guides/review-apply/#handoff)。
要丢弃临时文件，请核对提示中的清单。只有 `scratch.txt` 这一项时才输入 `y` 并回车。直接回车可取消。

```bash
pvisor drop -i edit
```

丢弃成功后，删除容器，确认项目里只剩 `result.txt`：

```bash
pvisor rm edit && ls -A stage-demo
```

## Agent 工作流

**在 VM 中运行，不等于禁止直接写项目。** 先选择 Codex 如何访问项目。
两种模式都需要[当前源码构建](#试用当前源码版)，`pvisor-agent` 和 `pvisor` 放在同一目录。
先用 `pvisor agent --help` 核对。

| 工作流 | Codex 在哪里运行 | 文件如何写入 |
| --- | --- | --- |
| [委派命令](https://deeplinknext.github.io/pVisor/zh/guides/agents/codex/#codex-vm) | Codex 在宿主运行，只有委派的命令进入离线 VM。 | 先暂存，审阅后再写回。 |
| [在 VM 里运行 Codex](https://deeplinknext.github.io/pVisor/zh/guides/agents/codex/#native-codex) | Codex 在联网的 VM 里运行，登录状态保存在独立卷中。 | 可写挂载会直接修改项目。 |

要委派命令，请在可信 Git 项目中使用 Node.js 22.19+ 和已登录的宿主 Codex CLI。调用会消耗模型额度：

```bash
pvisor agent delegate codex "Fix the failing tests"
```

**复测实际保留的改动。** 如果只接纳代码，没接纳一起修改的依赖锁文件，项目就与 VM 里通过测试的版本不同。
交互式委派可以在写回后用新 VM 复测。复测失败不会撤销写回。

### 在 Linux 上审查本机工具的改动

在当前源码版中，[`run @host`](https://deeplinknext.github.io/pVisor/zh/start/first-run/#agent-style) 用宿主内核离线运行工具并暂存改动，
需要 [FUSE 和用户命名空间](https://deeplinknext.github.io/pVisor/zh/start/installation/#linux-setup)。
[`run @root`](https://deeplinknext.github.io/pVisor/zh/reference/cli/#run-host-tools) 使用 VM，但能读取宿主上可读的文件，包括凭据。
这两种用法都不适用于稳定版 `0.4.0`。

执行前请限制[凭据和网络权限](https://deeplinknext.github.io/pVisor/zh/guides/agents/#controls)。
`drop` 不能撤销已写回的文件、API 调用或费用。Agent 与 IDE 的审批机制仍然有效。
[没有 VM 或 FUSE 时预览审批](examples/pvisor/02-changeset-management/README.md)。

## 基准测试

**冷启动 · pVisor 0.4.0，Linux/KVM。** [30 轮实验的中位数](docs/src/zh/benchmarks/lazy-image-startup.md)。
双方从空缓存开始，访问同一台本地 HTTPS 服务器。Docker 完整拉取镜像；
pVisor 使用 Linux 客户机，按需读取计时前发布的 Image Pack。

| Python 3.12 slim 中的任务 | Docker：传输量 / 首次输出 | pVisor：传输量 / 首次输出 |
| --- | ---: | ---: |
| 用 Shell 读取系统版本 | 41.31 MiB / 1,437 ms | 1.26 MiB / 253 ms |
| 用 Python 执行 SQLite 查询 | 41.31 MiB / 1,474 ms | 4.77 MiB / 519 ms |

传输量只计响应正文，统计到任务退出为止。耗时从开始拉取算到首次正确输出。
**复用缓存后**，Docker 更早返回 SQLite 结果（132 ms，pVisor 为 333 ms）。普通镜像拉取不会自动使用 Image Pack。

**内存 · [四台 Linux VM](docs/src/zh/benchmarks/vm-memory/index.md)。** 每台加载相同的 64 MiB 数据，空闲 10 秒后，
开启页共享让整组 PSS 从 475 MiB 降至 281 MiB，但完整读回耗时从 244 ms 增至 471 ms。每种配置只测了一次。
做容量规划时，请比较[固定预算下完成的任务数](docs/src/zh/benchmarks/density.md)，并计入[审查、写回](docs/src/zh/benchmarks/supervision-cost.md)与复测时间。

## 执行与集成

[执行模型](docs/src/zh/design/execution-model.md)将命令结果与文件接纳分开记录。要尝试另一种方案，可以[从受支持的工作区检查点分叉](docs/src/zh/concepts/resource-reuse.md)。工作区分支保留文件进度，不恢复运行中的进程或外部服务。

| 想做什么 | 从这里开始 |
| --- | --- |
| 运行编程 Agent | [Claude Code](docs/src/zh/guides/agents/claude-code.md) · [Codex](docs/src/zh/guides/agents/codex.md) · [Agent 插件](docs/src/zh/guides/agents/plugins.md) |
| 在 CI 中审批修改 | [CI 指南](docs/src/zh/guides/ci.md) · [审查与写回](docs/src/zh/guides/review-apply.md) |
| 并行评测或运行强化学习任务 | [VM 工具执行](docs/src/zh/start/infrastructure.md) · [接入矩阵](docs/src/zh/guides/infrastructure/integration.md) |
| 集成运行时 | [Rust](crates/pvisor/README.md) · [containerd shim](apps/shim/README.md) · [本地 Daemon](apps/cli/DAEMON.md) |
| 选择客户机内核和存储后端 | [Linux 与实验性 Rust 客户机内核](guest/kernel/README.md#experimental-selection) · [工作区 WAL 与原生存储](crates/pvisor/README.md#rngk-workspace-storage) |

Linux/KVM 上的 Daemon 支持部分 OpenSandbox 和 E2B SDK 接口，不提供暂存文件的审批与写回。
[原生任务](https://deeplinknext.github.io/pVisor/zh/reference/cli/#run-task)请用 `pvisor run --config FILE`。普通宿主任务默认直接写入工作区。

## 文档

- **评估：** [为什么选择 pVisor](docs/src/zh/why/index.md) · [平台支持](docs/src/zh/reference/platforms.md) · [基准测试](docs/src/zh/benchmarks/index.md)
- **使用：** [安装](docs/src/zh/start/installation.md) · [首次运行](docs/src/zh/start/first-run.md) · [用户指南](docs/src/zh/guides/index.md) · [CLI](docs/src/zh/reference/cli.md) · [示例](examples/pvisor/README.md)
- **跟进开发：** [架构](docs/src/zh/design/architecture.md) · [发布说明](docs/src/zh/community/changelog.md) · [路线图](docs/src/zh/community/roadmap.md)

## 参与开发

[参与贡献](CONTRIBUTING.md) · [提问与讨论](https://github.com/DeepLinkNext/pVisor/discussions) · [提交问题](https://github.com/DeepLinkNext/pVisor/issues/new/choose) · [行为准则](CODE_OF_CONDUCT.md)

想分享 pVisor？[宣传素材与录制脚本](https://deeplinknext.github.io/pVisor/zh/community/media-kit/) · [分享图](docs/overrides/assets/logos/pvisor-social-zh.png) · [11 秒 π 矩阵动图](docs/overrides/assets/logos/pvisor-review-zh.gif)

如发现疑似漏洞，请按 [SECURITY.md](SECURITY.md) 私下报告，不要在公开 Issue 中披露细节。

## 许可证

[Apache-2.0](LICENSE)。随附第三方组件见 [NOTICE](NOTICE)。
