---
description: 在独立 VM 中运行 Agent 工具、委派单条命令，或为本机 CLI Agent 配置凭据和网络权限。
---

# 接入你的 Agent

传递凭据前，先确定哪些进程需要隔离、谁可以改项目。例如，[原生 Codex](codex.md#native-codex) 在 VM 里运行，直接写入项目；用[宿主 Codex 委派](codex.md#codex-vm)时，只有委派的命令在离线 VM 中运行，其改动等待审查。

按任务选择工作流：

- **工具已装在 OCI 镜像内**：[在容器里运行测试命令](../../start/first-run.md#docker-style)，只挂载必要的输入。Linux 上需要工具修改文件但不直接写回项目时，[使用 `:stage`](../../start/first-run.md#docker-stage)。并行任务请[分别准备工作区](../parallel-agents.md)。

- **严格离线的本地脚本**：用 [Linux `run @host`](../../start/first-run.md#agent-style)，或保留[原生脚本示例](custom-scripts.md)中的 `--overlaynet-deny-all`。单用 `--safe` 连 Shell 都可能获得联网权限。
- **已有 IDE 或 Agent 会话**：把个别命令交给 pVisor，或使用 [Pi、DSH 和 Codex 任务插件](plugins.md)。只有交给 pVisor 的任务受其控制，IDE 和内置工具仍使用原有权限。
- **需要远程模型 API 的 CLI Agent 整进程**：`@host` 无法访问远程模型。[Claude Code 示例](claude-code.md#repair-task)和下方步骤在 Linux 上使用 `run --config` 和安全预设，其选择性代理无法阻止直连套接字。若必须强制限制目标，请用[预装工具的 VM](../executors/vm.md) 配合 [OverlayNet](../policies/network.md)。

<div class="pv-guide-steps" markdown="1">

1. ### 确认 Agent 和认证方式 {#prepare-agent}

    在准备启动任务的终端检查命令，例如 Claude Code：

    ```bash title="Shell"
    command -v claude
    ```

    应输出本机可执行文件路径。若使用镜像启动 VM，需在镜像内安装 Agent。

    按 [Claude Code](claude-code.md) 或 [Codex CLI](codex.md) 指南选择模型认证。使用 API Key 时，在当前终端通过你已有的凭据管理方式设置变量，再显式传入；不要把真实 Key 写进项目文件或示例命令。HOME 隔离可能使宿主登录状态不可见，需要检查 Agent 在任务内能否完成认证。

1. ### 从项目目录启动 {#launch-agent}

    在要修改的项目根目录执行。例如使用已设置的 `ANTHROPIC_API_KEY`：

    ```bash title="Shell"
    task=$(mktemp)
    printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
    pvisor run --config "$task" --pass-env ANTHROPIC_API_KEY -- claude
    ```

    给出明确目标、允许修改的文件范围和测试要求。等待 Agent 完成任务并退出，回到启动时的终端。若模型连接或依赖下载失败，按下方网络表检查目标与凭据；保留错误和任务记录，再调整配置重试。

1. ### 审查并接收结果 {#accept-results}

    ```bash title="Shell"
    pvisor status last
    pvisor review last --diff
    ```

    检查任务状态、候选文件和测试输出后，按实际路径选择合入，再在原项目运行关键测试。具体命令与剩余改动清理见[Agent 任务成果交接](../index.md#handoff)。失败或取消的任务可能仍有候选文件，先检查状态再决定，不要直接删除 stage。

</div>

## 审批设置与验证范围 {#approval-scope}

保留 Agent 自身的审批设置，按实际提示决定是否允许工具操作。pVisor 不会自动关闭 Agent 或 IDE 的审批；认证、部署、推送和付费操作仍需各自控制。已有客户端版本证据、云模型教程的验收缺口和需要记录的提示，见 [Claude Code 验证范围](claude-code.md#verification)。

## 文件、凭据与网络 {#controls}

- **写入**：普通宿主任务默认直写。Linux 宿主上的安全预设暂存工作区改动。丢弃改动无法撤销推送、API 请求或费用。
- **读取**：在暂存视图内，`--safe` 拒绝访问 `.ssh`、`.gnupg` 和 `id_rsa` 等指定文件名。`.env`、`*.pem`、`*.key` 默认是 `warn`，只报告路径，仍允许访问。启动前移走敏感文件或设置 [deny 规则](../policies/files.md)。`--no-agent-defaults` 跳过个人 Agent 配置和预设，不会隐藏文件，即使在默认启用该选项的 [`@root`](../../reference/cli.md#run-host-tools) 上也是如此。
- **凭据**：Linux 宿主上的 `--safe` 在退出时丢弃私有 HOME 的改动。用 `--pass-env NAME` 只传入必要变量，或由 Gateway 持有密钥。见[凭据与环境变量](../policies/credentials.md)。

**网络**：没有 Gateway 路由或显式覆盖时，`run.profile = "safe"` 按**直接启动的可执行文件名**请求放行下列 HTTPS 目标（443 端口）。包装器匹配自身名称，不匹配内部 Agent。放行某个主机也会允许向它发送非推理请求。

| Agent | 命令名 | `--safe` 默认放行 | 指南 |
| --- | --- | --- | --- |
| Claude Code | `claude` | `api.anthropic.com` | [Claude Code](claude-code.md) |
| Codex CLI | `codex` | `api.openai.com`、`chatgpt.com`、`ab.chatgpt.com` | [Codex CLI](codex.md) |
| Gemini CLI | `gemini` | `generativelanguage.googleapis.com` | 见 [`--safe` 参数预设](../../reference/cli.md#safe-参数预设) |
| ZCode | `zcode` | 无预设，需要 `--overlaynet-allow` | 见下方无预设 Agent 的示例 |
| aider | `aider` | 无预设，需 `--overlaynet-allow` | 见下方「无预设 Agent」 |
| OpenCode | `opencode` | 无预设，需 `--overlaynet-allow` | 见下方「无预设 Agent」 |
| 任意脚本 | 任意 | 无；`bash`、`sh`、`zsh`、`fish` 沿用 Codex 的目标 | [任意脚本](custom-scripts.md) |

未识别的名称没有预设放行目标。`--overlaynet-allow HOST:PORT` 会替换预设列表。

## 无预设 Agent 的接入 {#custom-agent}

以 aider 为例：先在所选 executor 内安装 aider，并在 Agent 自身配置里选好 provider，然后显式放行它的 API 目标并传入凭据变量（变量名由 Agent 自身文档定义，如 `OPENAI_API_KEY`、`GEMINI_API_KEY`）：

```bash title="Shell"
task=$(mktemp)
printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
pvisor run --config "$task" --overlaynet-allow api.openai.com:443 \
  --pass-env OPENAI_API_KEY -- aider
pvisor review --details last
pvisor apply last --path src
```

登录、其他 provider 或依赖下载需要逐个补充放行目标。

运行后检查 Run Bundle 中实际安装的控制与观察结果。各 Agent 受支持的版本范围尚未系统测试，见[端到端任务](../../benchmarks/agent-tasks.md)。

!!! note "实验性接入"
    aider、Gemini CLI、OpenCode 的接入只使用已有 pVisor 选项，在出现固定版本的回归之前都属于实验性。
