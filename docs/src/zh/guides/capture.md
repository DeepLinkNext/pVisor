# 用 Gateway 转发模型请求

Gateway 转发已授权的模型请求，由宿主保管上游凭据，随任务启停，不保存模型对话。

先按[安装指南](../start/installation.md)安装 `pvisor`。请使用启用 `gateway` feature 的构建。下面的原生任务在宿主运行，默认直接写入工作区。

将以下内容保存为 `gateway.toml`。通过宿主环境变量提供 `DEEPSEEK_API_KEY`，不要将密钥写入文件。

```toml
[run]
agent = "deepseek"
command = ["claude"]

[overlaynet]
mode = "proxy"

[gateway]
mode = "route"

[[gateway.routes]]
name = "deepseek"
upstream = "https://api.deepseek.com/v1"
api_key_env = "DEEPSEEK_API_KEY"

[[gateway.routes]]
name = "*"
forward = "deepseek"
```

```bash
pvisor run --config gateway.toml
```

pVisor 为子进程注入代理或 base URL。可在 Run Bundle 的 `network.intercepted` 中查看汇总流量计数，但这不能证明所有请求都经过 Gateway。

### 任务记录的范围

Agent、模型服务商或已捕获的标准输出和错误流仍可能保留内容。请单独保护这些记录。

只有使用注入代理或 base URL 的客户端，其流量才对 Gateway 可见。直接 socket 是否受限取决于执行器。
可在 Run Bundle 的 `executor_observations` 中核对执行器实际安装的控制措施。

[从历史边界继续执行](replay.md)使用的是 Agent 自身保存的原生轨迹。需要回放时，请保留所选适配器要求的原生会话文件。
