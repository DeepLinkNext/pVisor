---
description: "用已登录的 Codex CLI 在 pVisor VM 里修复测试，审查两个改动并只写回代码。另含 Linux Host 整体暂存方式。"
---

# Codex CLI

需要先审阅再写回时，选择[委派](#codex-vm)。要在 VM 里运行客户端本身，选择[原生 Codex](#native-codex)，它能**直接写入项目**。保存的对话说明讨论过什么；核对哪些暂存文件已被接纳，请查[写回历史](../review-apply.md#handoff)。

## 在镜像中启动原生 Codex {#native-codex}

在可信项目目录中运行以下命令。首次启动会联网构建本地镜像，无需宿主安装 Node.js 或 Codex。

先用 `pvisor agent --help` 检查安装。两种模式都需要与 `pvisor` 同目录的 `pvisor-agent`。用 `pvisor agent codex` 在 VM 内运行原生 Codex。原先使用顶层 `codex` 命令的暂存任务请改用 `pvisor agent delegate codex`，不要改用原生命令。

```bash
pvisor agent codex -- login --device-auth
pvisor agent codex
pvisor agent codex -- resume --last
```

`pvisor agent codex --help` 只显示本地帮助，不构建镜像。原生选项放在 `--` 后：`pvisor agent codex -- --help` 会在 VM 内启动 Codex。镜像使用桥接网络，当前目录以可读写方式挂载，**修改直接落到宿主项目**。登录和历史保存在独立的 `pvisor-codex-home` 卷里。用 `pvisor agent codex -- logout` 退出登录。

## 用宿主 Codex 和离线 VM 审查改动 {#codex-vm}

在可信 Git 项目中先检查 `pvisor agent delegate codex --help`。以下命令需要可用的 Linux VM、Node.js 22.19+ 和已登录的宿主 Codex CLI。调用会使用模型额度。

```bash
pvisor agent delegate codex "Fix the failing tests"
```

委托模式复用宿主登录，会话与原生镜像分开。首次在单工具链项目中运行 `pvisor onboard`，可让临时演示和首个任务共享镜像。仅体验隔离和写回可运行 `pvisor onboard --demo`。不需要登录即可演示。

任务描述可以用中文，例如 `pvisor agent delegate codex "修复失败的测试，保留原测试文件"`。启动器按项目根目录的 `Cargo.toml`、`go.mod`、`package.json` 依次选择 Rust、Go、Node 镜像，其余默认使用 `python:3.12-alpine`。多工具链项目可用 `--image` 指定已备好依赖的镜像。VM 禁止联网，无法在线补装依赖。首次准备镜像可能需要几分钟，等待时显示当前阶段和总耗时。

**先在临时副本试一遍。** 从 pVisor 源码根目录开始。已构建 debug 产品可跳过第一行。宿主需要 Git 和 Python 3。

```bash
mise run build -- debug product
export PVISOR_SRC="$PWD"
export PATH="$PVISOR_SRC/target/debug:$PATH"
pvisor doctor
codex login status
```

如有需要，先在宿主执行 `codex login`。复制下面的示例，预期 6 个子用例中有 4 个失败。

```bash
demo=$(mktemp -d /tmp/pvisor-codex.XXXXXXXX) && cd "$demo" && git init -q &&
  cp "$PVISOR_SRC/examples/pvisor/09-codex/"*.py . &&
  python3 -B -m unittest checks
```

**让 Codex 修复代码并添加更新说明。**

```bash
pvisor onboard
pvisor agent delegate codex "Fix duration.py, leave checks.py unchanged, add CHANGELOG.md and run python3 -B -m unittest checks."
```

跨目录改动超过 12 项时，先显示目录概览。右键进入目录，左键返回，空格选择当前组或文件。每组只包含该目录的直接子项。按 `r` 将完整文本差异标记为已审阅，不会自动勾选。结果页按目录汇总大批改动。用 `git status --short -uall` 核对新增文件，`git diff` 查看已跟踪内容。

**在同一个终端审查。** 原项目仍未改动。方向键切换文件，下方同步显示差异，PgUp/PgDn 翻页，`n` 和 `p` 跳转差异块。按 `/` 输入路径片段，回车结束筛选，`a` 切换匹配项的选择，每批最多 200 项。其他目录的选择会保留，回车预览包含所有已选项。按 Esc 清除筛选后才能丢弃全部剩余改动。首次自动选择镜像且缓存中缺少对应镜像时，宿主会在启动 Codex 的同时提前下载镜像，下载完成后才向 Codex 发送首轮任务。进度行显示本轮总耗时。

追问或恢复时，只有完整文本差异和文件信息都未变化的勾选会保留。标有 `!` 的文件需要重审。预览确认前不会写回。任务结束时分别列出已写回文件、已丢弃的改动和写回后复测结果。

- 按 `c` 后输入追加要求并回车，例如把更新说明改为中文。写回前可以继续同一段对话，后续命令继承上次的项目文件。每次启动新 VM，进程和私有 HOME 会重置。
- 用空格只勾选 `duration.py`，回车预览目标、所选文件、必需文件和差异。按 `b` 返回，按 `y` 写回。部分写回后只处理剩余改动。
- 输入 `y` 并回车，在新的离线 VM 运行 `python3 -B -m unittest checks`。复测只包含已写回的项目，失败也会保留写回。回到审查页后，按 `x` 核对剩余清单，按 `y` 丢弃不需要的 `CHANGELOG.md`。

在宿主运行 `python3 -B -m unittest checks` 应能通过。按 `q` 可留待稍后处理。从同一个项目运行下方命令，按编号选择提案。默认显示每个任务的最新提案。用 `pvisor agent delegate codex --history` 查看保留的旧版本，用 `pvisor agent delegate codex --review ID` 打开具体版本。用 `pvisor agent delegate codex --resume` 在原线程继续追问。交互会话在项目外的私有插件状态目录保存对话和工具输出。旧版提案只保留文件。

写回后，清单会单列已写回的 Node 测试文件和项目默认命令。在 npm 项目中会识别 `*.test.js`、`*.test.mjs`、`*.test.cjs`，也会识别本次对话用 `node --test` 直接运行成功的文件。输入 `y` 全跑，输入编号可选跑，回车跳过。每条命令都在新的离线 VM 中运行。请核对逐条结果，默认命令成功不能证明它运行了新增测试。

如果写回后复测失败，输入 `c` 并回车，请 Codex 在新 VM 中基于已写回的项目修复。未接受的文件仍单独保留。直接回车可稍后用 `pvisor agent delegate codex --resume` 重新打开失败结果。非交互模式仅显示结果。

```bash
pvisor agent delegate codex --review
```

宿主 Codex 以只读模式运行，复用登录并忽略个人配置文件。仅委派给 `pvisor_run` 的命令在禁止联网的 VM 中运行。宿主可拉取镜像并访问模型。项目内容和工具输出可能发给模型。使用自定义模型服务时请参阅[手动 MCP 接入](plugins.md#install)。

## 在 Linux Host 内运行整个 Codex {#run-codex}

在自己的项目中运行 Codex，结束后检查暂存改动，再选择要接收的文件。下面使用本机已安装的 Codex 和 API Key；项目文件通过 Host 执行器暂存。

!!! note "开始前"
    完成[安装与 Host 暂存准备](../../start/installation.md#local-prerequisites)，并安装 Codex CLI。准备一个可测试的小任务和模型访问权限；保留 Codex 自身的审批设置。

<div class="pv-guide-steps" markdown="1">

1. ### 检查工具并进入项目 {#check-tools}

    在要修改的项目根目录打开终端，确认工具可用：

    ```bash title="Shell"
    pvisor --version
    codex --version
    ```

    应看到两个版本号。记录版本和当前项目状态，再通过你已有的凭据管理方式，在当前终端设置 `OPENAI_API_KEY`。不要把 Key 写进项目文件。

1. ### 在暂存环境中认证并启动 {#launch-codex}

    使用 Bash 或兼容的宿主 Shell 执行：

    ```bash title="Shell"
    task=$(mktemp)
    printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
    pvisor run --config "$task" \
      --overlaynet-allow api.openai.com:443 \
      --pass-env OPENAI_API_KEY -- sh -c '
      printenv OPENAI_API_KEY | codex login --with-api-key && exec codex
    '
    ```

    这条命令在同一个任务的私有 HOME 中完成 API Key 登录并启动 Codex。登录从标准输入读取 Key，不把它放进命令参数。认证方式见 [OpenAI 官方说明](https://developers.openai.com/codex/auth/)。

    !!! tip "认证状态"
        `--safe` 的 HOME 写入在任务结束后丢弃，下次启动需要重新认证。这个例子只放行模型 API；依赖下载和其他目标需要另行配置，见[网络策略](../policies/network.md)。

1. ### 交付任务并检查改动 {#review-task}

    给 Codex 一个明确目标，例如修复指定失败测试，并要求保留现有测试、运行相关检查。完成后退出 Codex，回到原终端：

    ```bash title="Shell"
    pvisor status last
    pvisor review last --diff
    ```

    检查任务状态、文件差异和实际测试结果。文件应保留在暂存区，原目录尚未接收修改。`last` 指当前工作区最近一次登记的任务；完成审查前不要在此目录启动其他任务。

1. ### 接收需要的文件 {#accept-task}

    根据差异选择项目中实际存在的路径，例如源码目录：

    ```bash title="Shell"
    pvisor apply last -i --path src
    ```

    按 `d` 核对目标和选中内容，按 `y` 确认或按 `q` 退出。接收后，在原项目重新运行相关测试。确认剩余候选都不需要时，再执行 `pvisor drop -i last`；若已全部接收，跳过 drop。冲突和失败恢复见[审查并应用改动](../review-apply.md)。

</div>

!!! note "验证范围"
    这是一条 API Key 接入路径，不代表已完成云模型端到端或免审批验收。已有受控客户端测试使用 Codex 0.160.0，范围见[端到端任务](../../benchmarks/agent-tasks.md)。需要带失败测试和明确验收结果的任务材料时，可使用 [Python 修复示例](claude-code.md#task-project)，将任务交给 Codex。

## `--safe` 为 Codex 做了什么

网络预设按命令名 `codex` 匹配，只放行 `api.openai.com`、`chatgpt.com`、`ab.chatgpt.com` 的 443 端口。Linux Host 上，默认的 `$HOME/.codex` 位于私有 HOME 视图中，其中的状态改动在退出时丢弃，不进入工作区 Run Bundle。工作区暂存与敏感路径规则沿用 [Agent 通用设置](index.md)。

CLI 新启动默认不传入 `CODEX_HOME`。如需自定义路径，可在宿主 Shell 中将它设为私有 HOME 下的目录，再用 `--pass-env CODEX_HOME` 传入。传入私有视图之外的路径不会额外授权或创建暂存区。

## 不加 `--safe` 时

不加 `--safe` 时，Host `spawn` 新启动仍只投影基础环境和指定变量，需要的凭据请显式传入。Codex 状态和项目写入默认直接到达宿主，不能用 `drop` 撤销。需要审查改动时请使用 `--safe` 或 `--stage PATH`。

## 凭据

使用 `--safe` 时，凭据需要显式交付：用 `--pass-env OPENAI_API_KEY`，或配置 Gateway 由可信侧持有 Key，见[凭据与环境变量](../policies/credentials.md)。

## 在 VM 中运行

需要不可绕过的网络边界或固定的 Linux 用户空间时：

```bash
task=$(mktemp)
printf '[run]\nexecutor = "vm"\nprofile = "safe"\n[vm]\nimage = "my-agent-image:latest"\n' > "$task"
pvisor run --config "$task" -- codex
```

镜像中必须安装 Codex。VM 的准备与限制见 [libkrun VM](../executors/vm.md)。

## 分叉

对符合[工作区分叉前提](../fork-checkpoint.md)的已停止 host 任务，可以保留文件状态，换种方式继续：

```bash
pvisor fork last -- codex
```

见[逻辑检查点与分叉](../fork-checkpoint.md)。
