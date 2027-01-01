# 凭据与环境变量

CLI 新启动默认只投影少量基础环境变量。Agent 仍可能看到可读文件中的凭据。

## 环境变量投影

| 情况 | 行为 |
| --- | --- |
| 新启动的 `spawn` 命令，包括 Codex 和 ZCode | 关闭宿主环境继承，投影 `HOME`、`PATH`、`LANG`、`SHELL`、`TERM`、`USER`、`LOGNAME` 等基础变量 |
| 显式 `--pass-env NAME` | 把指定变量交给 Agent |
| `--clear-pass-env` | 清空配置文件中的 `run.pass_env`；之后的 `--pass-env` 仍然生效 |

`--safe` 会清空配置文件中的 `run.pass_env`，所以使用 `--safe` 时，凭据只能通过命令行上显式的 `--pass-env` 交付。实际投影的变量列在 `review --details` 的 Environment and resources 一节。

pVisor 还会注入运行时变量，例如 `PVISOR_RUN_ID`；启用网络代理时注入 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY` 及其小写形式。

## HOME 与本地凭据文件

Linux Host `--safe` 为 `HOME`、`XDG_CONFIG_HOME`、`XDG_DATA_HOME`、`XDG_STATE_HOME` 和 `XDG_CACHE_HOME` 提供私有视图，退出时丢弃其中的状态改动。用 `--pass-env` 传入应用专用路径不会授予文件访问权限或创建额外的私有视图。macOS Host 不支持暂存，需要暂存时请使用 VM。

`--safe` 预设拒绝访问视图内的 `.ssh`、`.gnupg` 与私钥文件，见[文件策略](files.md)。Linux 上，overlay deny 规则不会隐藏工作区视图之外原路径上的秘密文件；需要更强保证时使用 `--filesystem sandbox` 或 VM。

## 两种交付 API Key 的方式

| 方式 | 做法 | Agent 能否看到 Key |
| --- | --- | --- |
| 环境变量 | `--pass-env OPENAI_API_KEY` | 能，并可以按任意方式使用 |
| Gateway 持有 | 配置 Gateway 路由，`api_key_env` 指向可信侧的变量 | 不能；Agent 只连接 Gateway |

把路由保存为 `openai.toml`，由宿主环境变量提供密钥。

```toml
[gateway]
mode = "route"

[[gateway.routes]]
name = "openai"
provider = "openai"
upstream = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
```

```bash
pvisor run --config openai.toml --safe -- my-agent
```

优先使用 [Gateway 路由](../capture.md)：密钥留在可信侧，任务不保存模型对话。

Gateway 持有的 key 只委托给支持的模型 POST 端点；未知或管理动作在转发前
被拒绝。模型列表在本地返回。显式模型委托仍可在 `no-network` 下使用；后者
控制普通代理出口。支持路径与自定义上游前缀要求见
[Gateway 动作范围](../../design/gateway.md#delegated-credential-actions)。

## 不在保护范围内

通过 `--pass-env` 交给 Agent 的凭据，pVisor 不追踪它如何被使用，也不会让它自动失效。见[威胁模型](../../security/threat-model.md)。
