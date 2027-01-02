---
description: 在 Apple Silicon Mac 和 Linux 上运行 Alpine，审查 Agent 提出的两个改动，只写回一个文件。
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

# 管理容器与审查改动 {#local-workflow}

刚用稳定版看到 `hello`，可以继续[在同一台 VM 里执行两条命令](#docker-exec)。
想体验审阅，用 Shell 代替模型创建 `result.txt` 和 `scratch.txt`。
写回前项目仍为空；只接纳 `result.txt` 后，即使丢弃另一个文件，`result.txt` 也应保留。

| 环境 | 练习 | 用什么找到暂存的改动 |
| --- | --- | --- |
| Linux x86_64，支持 KVM | [用 `:stage` 挂载空目录](#docker-stage) | 容器名 `edit` |
| Apple Silicon Mac | [暂存 VM 工作区](#macos-stage) | 项目外的目录 `../stage-vm` |
| Linux，支持 FUSE 和用户命名空间 | [不启动 VM，运行本机脚本](#agent-style) | 容器名 `edit-demo` |

开始前请[核对 CLI 选项](installation.md#verify-installation)。稳定版 `0.4.0` 无法完成整套交互式审阅和清理步骤。
没有 VM 或 FUSE 时，可以[离线预览审批](../guides/ci.md#approval)。

## 在 Mac 上只保留一个文件 {#macos-stage}

在 macOS 上使用 [VM 工作区](../guides/executors/vm.md)，不能使用 Linux 的 `:stage` 挂载。
请[确认构建](installation.md#verify-installation)支持 `run --workspace-stage`、`review --files`、`review --history` 和 `drop -i`。
如果刚切换构建，请先用新的 CLI [再运行一次 Alpine](#docker-run)。

在一个新建的空目录里，用交互式终端分段执行。记下 `pwd` 输出的项目路径。遇到错误或结果不符就停止。

```bash
mkdir agent-demo && cd agent-demo && pwd
```

让 Shell 代替 Agent 写两个文件。`--workspace-stage` 在断网的 Linux 镜像 VM 中执行命令，把候选改动留在项目外。

```bash
pvisor run --workspace-stage ../stage-vm --network none alpine:3.20 \
  sh -ec 'echo useful > result.txt; echo temporary > scratch.txt'
```

确认 `ls` 没有输出，差异里有 `result.txt` 和 `scratch.txt` 两项新增。

```bash
ls -A
pvisor review ../stage-vm --diff
```

停止其他写入，打开选择器，只预选结果文件。

```bash
pvisor apply ../stage-vm -i --path result.txt
```

按 `d` 预览。确认目标与刚才的 `pwd` 一致，且只新增内容为 `useful` 的 `result.txt`，再按 `y`。否则按 `q` 退出。

```bash
cat result.txt
pvisor review ../stage-vm --files
```

应看到 `useful` 和唯一剩余的 `scratch.txt`。继续前核对丢弃清单，只有这一项时才输入 `y` 回车。直接回车可取消。

```bash
pvisor drop -i ../stage-vm
```

确认项目只剩 `result.txt`。写回历史应显示 `1 committed, 0 pending`。

```bash
ls -A
pvisor review ../stage-vm --history
```

`../stage-vm` 保留任务记录。这里用路径审查原生任务，无需 `pvisor rm`。`drop` 无法撤销已写回的内容或外部操作。

## 容器命令 {#docker-style}

请先[运行第一个容器](container-quickstart.md)，并[把 `pvisor` 加入 `PATH`](installation.md#shell-installer)。使用具备 KVM 的 Linux x86_64 或支持 Hypervisor.framework 的 Apple Silicon macOS。

### 1. 准备镜像 {#docker-image}

```bash
pvisor pull alpine:3.20
```

宿主需要访问镜像仓库并有足够的缓存空间。拉取失败时先检查网络和磁盘空间。这是普通 OCI 拉取。若执行节点经常从空缓存启动，可以比较[从 Image Pack 按需加载](../reference/shared-image-cache.md#publish-a-local-image)的方式。

### 2. 执行一次命令 {#docker-run}

```bash
pvisor run --rm --network none alpine:3.20 echo hello
```

预期输出 `hello`。客户机离线运行，`--rm` 在退出后删除容器，保留镜像缓存。

### 3. 保持运行并执行工具 {#docker-exec}

选择未占用的名称。用 `run -d` 返回的 ID 操作这次创建的容器，在同一终端、`sleep` 退出前的十分钟内执行。启动失败就停止，跳过清理。

```bash
cid=$(pvisor run -d --name pvisor-demo --network none alpine:3.20 sleep 600) &&
test -n "$cid" &&
pvisor ps &&
pvisor exec "$cid" sh -c 'echo "inside the VM" > /tmp/result.txt' &&
pvisor exec "$cid" cat /tmp/result.txt
```

`ps` 应列出 `pvisor-demo`。两次 `exec` 使用同一容器，因此第二次会输出 `inside the VM`。文件在客户机内，不在宿主项目中。

### 4. 停止并清理 {#docker-cleanup}

```bash
test -n "$cid" &&
pvisor stop "$cid" &&
pvisor rm "$cid" &&
pvisor ps -a
```

最后的列表不应再包含 `pvisor-demo`。若容器已停止，跳过 `stop`。删除容器写层时会一起删除 `/tmp/result.txt`。[卷和绑定挂载](../reference/cli.md#container-commands)有各自的保留规则。

| 问题 | 下一步 |
| --- | --- |
| KVM 权限或虚拟化不可用 | 检查 [VM 前置条件](installation.md#docker-prerequisites)，云主机还需开放嵌套虚拟化。 |
| 镜像架构不匹配 | 使用宿主原生架构镜像；当前不提供 CPU 模拟。 |
| 名称已占用或 `exec` 找不到容器 | 用 `pvisor ps -a` 检查名称和状态，确认是否超过 `sleep` 时限。只清理你认识的容器。 |

### 预览本地网站 {#preview-site}

这个示例需要 `pvisor port`，稳定版 `0.4.0` 没有该命令。启动前先检查 `pvisor port --help`。
使用新目录、未占用的容器名 `preview` 和 curl 7.71 或更新版本。
只向宿主回环地址发布端口。`run -d` 返回容器 ID 不代表 HTTP 已就绪，首次请求可能收到空响应。

```bash
mkdir site && echo first > site/index.html &&
preview_id=$(pvisor run -d --name preview -p 127.0.0.1::8000 -v "$PWD/site:/site:ro" \
  python:3.12-slim python -u -m http.server 8000 --directory /site) &&
test -n "$preview_id" && printf '%s\n' "$preview_id"
```

若镜像准备失败，此时尚未创建新容器。检查宿主 DNS、代理和 TLS 证书信任配置，
先重试 `pvisor pull python:3.12-slim`，再重新启动。拿到容器 ID 后，检查 HTTP 响应：

```bash
address=$(pvisor port "${preview_id:?}" 8000) &&
curl --noproxy '*' -fsS --retry 5 --retry-all-errors --retry-delay 1 --max-time 3 "http://$address/"
```

应输出 `first`。若重试后仍失败，先查看 `pvisor ps -a` 和 `pvisor logs "$preview_id"`。
成功后修改宿主文件，无需重启服务：

```bash
echo second > site/index.html &&
curl --noproxy '*' -fsS --max-time 3 "http://${address:?}/"
```

确认输出变为 `second` 后，只停止并删除刚才启动的容器：

```bash
pvisor stop -t 2 "${preview_id:?}" && pvisor rm "$preview_id"
```

### 在 Linux 上用 Alpine 试用 `:stage` {#docker-stage}

使用支持 `:stage`、`review --files` 和 `drop -i` 的[当前构建](installation.md#verify-installation)。
如果已经运行过首页示例，请[从核对差异继续](#docker-stage-apply)。
否则在新目录里用 `pvisor ps -a` 确认 `edit` 未被占用。在交互式终端分段执行，遇到错误或结果不符就停止。

`:ro` 禁止写入，`:rw` 直接写入项目。使用 `:stage` 时，工具能立即看到两个文件，原项目仍保持不变。不加 `--rm`，让提案保留到审查结束：

```bash
mkdir stage-demo && pvisor run --name edit --network none \
  -v ./stage-demo:/work:stage alpine:3.20 \
  sh -ec 'echo useful > /work/result.txt; echo temporary > /work/scratch.txt'
```

```bash
ls -A stage-demo
pvisor ps -a
pvisor review edit --diff
```

`ls` 不应有输出，差异里应有两个新增文件。`CHANGES` 表示暂存状态，不是文件数。`staged` 可能为空；`partial` 表示部分已接收；`unknown` 不能当作空。若见 `recovery_required`，先用 `pvisor review edit --history` 核对记录，不要丢弃或删除。

只想取回副本？用 `pvisor export edit --path result.txt -o ./artifacts` 导出到 `stage-demo` 外的新目录，清理前检查 `artifacts/files/result.txt`。导出失败时停止。导出不会清除暂存提案。

#### 只写回一个文件并清理 {#docker-stage-apply}

确认刚才创建的 `edit` 已停止，`stage-demo` 仍为空，差异中只有 `result.txt` 和 `scratch.txt` 两个新增文件。如果从首页示例进入，无需重新创建容器。先停止其他写入进程，再打开选择器：

```bash
pvisor apply edit --interactive --path result.txt
```

按 `d`，确认目标是 `stage-demo`，且只新增内容为 `useful` 的 `result.txt` 后才按 `y`。否则按 `q` 退出并停止。

```bash
cat stage-demo/result.txt
pvisor review edit --files
```

检查文件内容是 `useful`，待处理清单里只剩 `scratch.txt`。任一结果不符，请停止操作并[核对写回批次](../guides/review-apply.md#handoff)。

```bash
pvisor drop -i edit
```

看到 `useful` 且只剩 `scratch.txt` 才输入 `y` 回车；否则回车取消并停止。丢弃成功后：

```bash
pvisor rm edit && ls -A stage-demo
```

目录中应只剩 `result.txt`。有多个暂存挂载时，请[按挂载分别审查](../reference/cli.md#container-staged-binds)。接下来可以[接入云端执行节点](#next-steps)，或继续试跑下面的本地脚本。

## 审查本地脚本的改动 {#agent-style}

用本机 Shell 创建两个候选文件。最终原目录只留下 `hello.txt`，`scratch.txt` 被丢弃。不需要模型账号、VM 镜像或运行中的 Daemon。以下步骤在同一个终端、同一个目录依次执行。

### 开始前 {#before-you-start}

本演示需要 Linux x86_64、FUSE 和 user namespace。请先完成 [Host 暂存准备](installation.md#local-prerequisites)。Apple Silicon macOS 上请改用 [VM 工作区](#macos-stage)。

使用交互式终端（标准输入和输出均连接终端），全程使用同一个 CLI。
启动前先检查 Host 条件：

```bash
pvisor doctor
```

在[预检报告](../reference/cli.md#doctor)中查找 `Host checks passed`。预检不代表已成功运行，
本练习也不需要 VM 固件。没有 `doctor` 时先[核对安装的构建](installation.md#verify-installation)；
`v0.4.0` 标签没有 `@host`。分段执行，遇到错误或结果不符就停止。

<a id="prepare-demo"></a>

### 1. 创建演示目录 {#prepare-workspace}

在你希望存放演示文件的位置打开终端，创建一个空目录：

```bash
mkdir pvisor-demo && cd pvisor-demo && pwd
```

记下项目路径以便预览时核对，后续命令都在这里运行。跨目录任务要从目标文件的共同父目录启动，
不要从子目录启动。若目录已存在，换个新名称。无需 Git 仓库。

### 2. 在暂存工作区中创建文件 {#run-and-stage}

使用未占用的容器名（这里用 `edit-demo`）。不确定时先用 `pvisor ps -a` 检查。

```bash
pvisor run --name edit-demo --network none @host sh -c '
  echo "Hello from pVisor" > hello.txt
  echo "Temporary notes" > scratch.txt
'
```

`@host` 自动暂存工作区改动。唯一支持的网络模式 `--network none` 阻断对外 IP 通信并关闭 Gateway 路由。若名称已占用，请换一个新名字，后续命令也用新名字。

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
`hello.txt` 后才按 `y`。若内容不符、操作受阻或预览刷新，按 `q` 退出并停止，重新审查后再决定。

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

预期只剩内容为 `Temporary notes` 的 `scratch.txt`。只想核对全部路径、不看文件内容和日志时，
用 `pvisor review edit-demo --files`。要丢弃**所有**剩余改动，请保留 `-i` 以便确认：

```bash
pvisor drop -i edit-demo
```

确认项目根目录正确、只列出 `scratch.txt`，且显示 `0 environment; 0 unclassified`。
输入 `y` 回车丢弃，直接回车取消。执行前会再次校验确认界面中的清单；若内容有变化或校验失败，
停止操作并重新审查。不要去掉 `-i` 重试。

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

`Workspace unchanged` 只验证了写回情况。脚本仍能读取 `.env` 这类仅触发 [warn 规则](../guides/policies/files.md)的文件。`drop` 无法撤销已合入的文件，也无法撤销联网任务发出的 API 请求等外部操作。

### 遇到问题时 {#troubleshooting}

| 现象 | 检查与下一步 |
| --- | --- |
| `--rm` 被拒绝或名称已占用 | `@host` 保留改动供审查。换用新名称，或用 `pvisor ps -a --no-trunc` 找到旧 ID。按 ID 审查已停止的任务，处理全部暂存改动后再 `pvisor rm ID`。仅导出不会清除暂存。 |
| `frontend foreground process group` | 在前台终端运行选择器，仅有 PTY 还不够。无需输入的 CI 命令可去掉 `-it` 并从 `/dev/null` 重定向标准输入。 |
| `unsafe owner executable ancestor` | 核对报错中的程序路径、所有者 UID 和权限。检查受管 runner 的 UID 映射或改用可信安装目录。不要放宽共享目录权限。此时还没有启动新任务或生成日志。 |
| `recovery_required` 或缺少审查 ID | 停止写入，保留暂存区和目标，运行 `pvisor review edit-demo --history`。预览成功不保证实际写入权限。 |
| `pvisor: command not found` | 激活安装环境，或检查原生包的 `bin` 是否在 `PATH`；见[安装检查](installation.md#verify-installation)。 |
| FUSE 或挂载失败 | 按[平台准备](installation.md#local-prerequisites)检查 Linux 设备与挂载工具。 |
| `setgroups`、`uid_map` 或 user namespace 权限错误 | 检查系统的 user namespace 与 AppArmor 策略；见 [Host 执行器](../guides/executors/host.md)。 |
| 容器名与本地路径冲突 | 用 `pvisor ps -a --no-trunc` 查找[完整容器 ID](../reference/sessions.md)，用它代替名称。 |
| `apply` 拒绝执行 | 确认容器已停止，并检查冲突或未完成的记录；见[审查与合入](../guides/review-apply.md)。 |

`@host` 无法落实所需控制时会拒绝启动。`run --config FILE` 中的普通 Host 任务默认在宿主上直接写入原工作区。

### 可选：分开预览和确认 {#automation}

无人值守任务请用[带独立审批关卡的 Bash 和 jq 示例](../guides/ci.md#unattended)。
以下命令则由人在终端确认。

**另起一次演示**，仅当 `pvisor apply --help` 列出 `--reviewed` 和 `--approved` 时才可用以下 Bash
命令替代第 4 步的交互写回。第 3 步改用 `pvisor review edit-demo --details --diff`
查看带校验的命令。核对差异后，将 `apply` 建议命令中 `--reviewed` 后的 ID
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

## 下一步 {#next-steps}

- [在 VM 中运行 Agent 工具](infrastructure.md)，把结果交给评测器或 CI 节点。
- [接入编程 Agent](../guides/agents/index.md)，学习[处理文件冲突](../guides/review-apply.md)。
- [用实验性 Compose 运行多项服务](../reference/cli.md#compose)，或在开放宿主工具前[比较执行环境](../guides/executors/index.md)。
