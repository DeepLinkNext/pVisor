---
description: 逐步运行离线命令、检查暂存文件、选择性合入并丢弃剩余改动。
---

<a id="_1"></a>
<a id="1"></a>
<a id="2-agent"></a>
<a id="demo-script"></a>
<a id="3"></a>
<a id="4"></a>
<a id="5"></a>
<a id="6"></a>
<a id="7"></a>

# 审查暂存改动或运行容器 {#local-workflow}

先选要验证的任务。两个示例彼此独立，都不需要模型账号。

- [离线审查暂存改动](#agent-style)：用本机 Shell 生成两个文件，审查后只写回一个。
- [容器命令](#docker-style)：拉取镜像、启动独立 VM、执行命令，再停止并删除容器。

## Agent 任务 {#agent-style}

用本机 Shell 创建两个候选文件。最终原目录只留下 `hello.txt`，`scratch.txt` 被丢弃。不需要模型账号、VM 镜像或运行中的 Daemon。以下步骤在同一个终端、同一个目录依次执行。

### 开始前 {#before-you-start}

本演示需要 Linux x86_64、FUSE 和 user namespace。请先完成 [Host 暂存准备](installation.md#local-prerequisites)。Apple Silicon macOS 上请改用 [VM 工作区](../guides/executors/vm.md)。

使用交互式终端（标准输入和输出均连接终端），全程使用同一个 CLI。
`v0.4.0` 发布源码没有 `@host`。开始前先检查所用构建：

```bash
pvisor run --help
pvisor apply --help
pvisor drop --help
```

确认 `run` 帮助中有 `@host`、`apply` 中有 `--interactive`、`drop` 中有 `--reviewed`。
若有缺失，先[选择匹配的构建](installation.md#verify-installation)。
分段执行，遇到错误或结果不符就停止。

<a id="prepare-demo"></a>

### 1. 创建演示目录 {#prepare-workspace}

在你希望存放演示文件的位置打开终端，创建一个空目录：

```bash
mkdir pvisor-demo && cd pvisor-demo && pwd
```

记下项目路径以便预览时核对，后续命令都在这里运行。若目录已存在，换个新名称。无需 Git 仓库。

### 2. 在暂存工作区中创建文件 {#run-and-stage}

使用未占用的容器名（这里用 `edit-demo`）。不确定时先用 `pvisor ps -a` 检查。

```bash
pvisor run --name edit-demo --network none @host sh -c '
  echo "Hello from pVisor" > hello.txt
  echo "Temporary notes" > scratch.txt
'
```

`@host` 直接使用 Linux 宿主内核和本机工具，自动暂存工作区改动，不启动 VM。`--network none` 拒绝出站网络并关闭 Gateway 捕获。若名称已占用，请换一个新名字，后续命令也用新名字。

命令将内容写入文件，没有终端输出。两个文件应留在暂存区。检查它们是否都没有出现在原目录：

```bash
test ! -e hello.txt && test ! -e scratch.txt && echo 'Workspace unchanged'
```

预期输出：

```text
Workspace unchanged
```

如果没有这行输出，请先停止后续合入操作，确认容器成功启动，并检查当前目录。启动失败时见下方[常见问题](#troubleshooting)。

### 3. 审查暂存改动 {#review-changes}

停止其他写入进程，清理完成前不要恢复。按名称查看文件差异：

```bash
pvisor review edit-demo --diff
```

应只有 `hello.txt` 和 `scratch.txt` 两项新增，内容分别为 `Hello from pVisor`
和 `Temporary notes`。若差异缺失、不完整或有其他改动，立即停止。

### 4. 只合入一个文件 {#apply-changes}

打开选择器。保留 `--interactive`，单独使用 `--path` 可能不经确认就写回。

```bash
pvisor apply edit-demo --interactive --path hello.txt
```

应只选中 `hello.txt`。按 `d` 预览所选差异。选择器中的 `a` 表示全选。
**仅在预览中**，确认项目目标与 `pwd` 一致，且唯一改动是新增内容完全相符的问候文件
`hello.txt` 后才按 `a`。若内容不符、操作受阻或预览刷新，按 `q` 退出并停止，重新审查后再决定。

写回失败时保留暂存区。若有冲突或恢复提示，请先按[失败处理](../reference/cli.md#apply-results)
核对，再决定是否重试或丢弃。写回成功后，检查原目录：

```bash
cat hello.txt
test ! -e scratch.txt && echo 'scratch.txt: absent'
```

预期输出包含：

```text
Hello from pVisor
scratch.txt: absent
```

现在 `hello.txt` 已进入原目录，`scratch.txt` 仍留在暂存区。本次写回后，首次审查的 ID 已失效。

### 5. 丢弃剩余改动 {#discard-changes}

重新审查剩余改动：

```bash
pvisor review edit-demo --diff
```

`drop` 会丢弃这个暂存区内的**所有**剩余改动。也要检查项目差异之外的环境改动和未分类改动。
仅当本次审查只剩内容为 `Temporary notes`
的 `scratch.txt` 且确定不需要它时，执行**本次审查建议的整条带 `--reviewed` 的
`pvisor drop` 命令**。不要复用写回前的 ID。没有建议命令或执行失败时，保留暂存区并停止。
不要去掉保护参数重试。

丢弃成功后才释放容器名并检查项目：

```bash
pvisor rm edit-demo
cat hello.txt
test ! -e scratch.txt && echo 'scratch.txt: absent'
```

应再次看到相同的两行结果。`drop` 丢弃剩余改动，`rm` 释放容器名。两者都不会删除已经合入的 `hello.txt`。

### 刚才发生了什么？ {#what-happened}

| 操作 | 暂存区中的文件 | 原目录中的文件 |
| --- | --- | --- |
| `run @host` 完成 | 两个文件均为候选改动 | 两个文件均不存在 |
| `apply --interactive --path hello.txt` 完成 | 临时笔记仍待处理 | 只有 `hello.txt` |
| `drop` 完成 | 剩余候选改动已丢弃 | 仍只有 `hello.txt` |

文件暂存控制的是文件改动的接受过程。`drop` 不会撤销已合入的文件或外部 API 调用；网络和读取限制取决于执行器与实际安装的控制，详见[安全边界](../security/index.md)。

### 遇到问题时 {#troubleshooting}

| 现象 | 检查与下一步 |
| --- | --- |
| `frontend foreground process group` | 在前台终端运行选择器，仅有 PTY 还不够。无需输入的 CI 命令可去掉 `-it` 并从 `/dev/null` 重定向标准输入。 |
| `unsafe owner executable ancestor` | 核对报错中的程序路径、所有者 UID 和权限。检查受管 runner 的 UID 映射或改用可信安装目录。不要放宽共享目录权限。此时还没有启动新任务或生成日志。 |
| `recovery_required` 或缺少审查 ID | 停止写入，保留暂存区和目标，运行 `pvisor review edit-demo --history`。预览成功不保证实际写入权限。 |
| `pvisor: command not found` | 激活安装环境，或检查原生包的 `bin` 是否在 `PATH`；见[安装检查](installation.md#verify-installation)。 |
| FUSE 或挂载失败 | 按[平台准备](installation.md#local-prerequisites)检查 Linux 设备与挂载工具。 |
| `setgroups`、`uid_map` 或 user namespace 权限错误 | 检查系统的 user namespace 与 AppArmor 策略；见 [Host 执行器](../guides/executors/host.md)。 |
| 容器名与本地路径冲突 | 用 `pvisor ps -a --no-trunc` 查找[完整容器 ID](../reference/sessions.md)，用它代替名称。 |
| `apply` 拒绝执行 | 确认容器已停止，并检查冲突或未完成的记录；见[审查与合入](../guides/review-apply.md)。 |

`@host` 无法落实所需控制时会拒绝启动。不要改用普通 `spawn`：它默认在宿主上直接写入原工作区。

### 可选：自动写回已审查的文件 {#automation}

**另起一次演示**，仅当 `pvisor apply --help` 列出 `--reviewed` 和 `--approved` 时才可用以下 Bash
命令替代第 4 步的交互写回。核对第 3 步的完整差异后，将 `apply` 建议命令中 `--reviewed` 后的 ID
赋给 `REVIEW_ID`。没有 ID 就停止。先预览，不写回：

```bash
pvisor apply edit-demo --reviewed "${REVIEW_ID:?}" --path hello.txt --dry-run --diff
```

仅当预览成功且项目、路径和问候内容都与上文一致时，复制预览中的 **Selection ID**，使用相同选择执行：

```bash
read -r -p 'Selection ID: ' APPROVAL_ID
pvisor apply edit-demo --approved "${APPROVAL_ID:?}" --path hello.txt
```

若被拒绝或执行失败，立即停止并保留暂存区。不要去掉 `--approved` 或自动刷新 ID。
先[处理恢复提示](../reference/cli.md#apply-results)，重新审查后再决定是否重试。
成功后按[第 4 步](#apply-changes)检查项目，再单独[审查剩余改动](#discard-changes)。

## 容器命令 {#docker-style}

在 Apple Silicon 上第一次用 pVisor？先[运行第一个容器](container-quickstart.md)，再继续本节的演练。

在本机终端[安装 CLI](installation.md#install-cli)，并完成 [VM 平台准备](installation.md#docker-prerequisites)。Linux x86_64 需要可读写的 `/dev/kvm`；Apple Silicon macOS 需要具备 Hypervisor entitlement 的发布包。无需 Docker Daemon 或模型账号，这里也不挂载宿主目录。

### 1. 准备镜像 {#docker-image}

```bash
pvisor pull alpine:3.20
```

等待下载完成。首次运行需要访问镜像仓库和足够缓存空间；后续可复用缓存。镜像拉取失败时先检查网络和磁盘空间，不继续启动步骤。

### 2. 执行一次命令 {#docker-run}

```bash
pvisor run --rm --network none alpine:3.20 echo hello
```

预期输出包含 `hello`。`--network none` 关闭 guest 网络；镜像下载在宿主完成。命令退出后 `--rm` 删除这次容器，镜像缓存保留。

### 3. 保持运行并执行工具 {#docker-exec}

使用一个尚未占用的名字；若 `pvisor-demo` 已存在，换名并同步替换后续命令：

```bash
pvisor run -d --name pvisor-demo --network none alpine:3.20 sleep 600
pvisor ps
pvisor exec pvisor-demo sh -c 'echo "inside the VM" > /tmp/result.txt'
pvisor exec pvisor-demo cat /tmp/result.txt
```

`ps` 应列出运行中的 `pvisor-demo`；最后一条命令应输出 `inside the VM`。两次 `exec` 使用同一容器，文件位于 VM 内的 `/tmp`，不会创建到宿主当前目录。`sleep 600` 让它最多运行十分钟，请在到期前完成后续步骤。

### 4. 停止并清理 {#docker-cleanup}

```bash
pvisor stop pvisor-demo
pvisor rm pvisor-demo
pvisor ps -a
```

最后的列表不应再包含 `pvisor-demo`。若十分钟已过、容器已停止，跳过 `stop`，直接 `rm`。删除容器会清理该容器写层及其中的 `/tmp/result.txt`；镜像缓存保留供重用。

| 问题 | 下一步 |
| --- | --- |
| KVM 权限或虚拟化不可用 | 检查[VM 前置条件](installation.md#docker-prerequisites)，虚拟化服务器还需开放嵌套虚拟化。 |
| 镜像架构不匹配 | 使用宿主原生架构镜像；当前不提供 CPU 模拟。 |
| 名称已存在 | 用 `pvisor ps -a` 检查，选新名称；只清理确认属于本次演示的容器。 |
| `exec` 找不到运行实例 | 用 `pvisor ps -a` 核对状态和名称，确认没有超过 `sleep` 时限。 |

这些命令管理由 VM 隔离的镜像容器；参数与卷的持久化规则见[容器参考](../reference/cli.md#container-commands)。这里没有暂存挂载，无需处理文件改动。

需要一起运行多个服务时，可使用[实验性 Compose](../reference/cli.md#compose)。

## 下一步 {#next-steps}

离线演示跑通后，[接入你已经在用的 Agent 或脚本](../guides/agents/index.md)。在自己的项目里试一个小任务：先检查 diff，再写回选中的文件或丢弃提案。遇到冲突时，参照[审查与应用指南](../guides/review-apply.md)。

如果先试了镜像容器，可以继续做 [VM 工具执行示例](infrastructure.md)，用调用脚本收集结构化结果。命令参数、容器查找和存储规则见 [CLI 参考](../reference/cli.md)。
