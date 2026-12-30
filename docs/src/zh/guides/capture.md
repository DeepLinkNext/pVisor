# 捕获 Agent 轨迹

要检查 Agent 发给模型的请求和收到的响应，可以为任务启用 Gateway capture。它记录经过 Gateway 的模型流量，随 Run 启停，无需单独启动 Gateway 命令或守护进程。捕获范围与强制控制的区别见[能力与证据](../concepts/capabilities-and-evidence.md)。

先按[安装指南](../start/installation.md)安装 `pvisor`。真实 Agent 可直接通过 `pvisor spawn` 配置：

```bash
export DEEPSEEK_API_KEY=sk-...
pvisor spawn \
  --name deepseek \
  --gateway-mode capture \
  --gateway-route 'name="deepseek", upstream="https://api.deepseek.com/v1", api_key_env="DEEPSEEK_API_KEY"' \
  --gateway-route 'name="*", forward="deepseek"' \
  -- claude
```

pVisor 启动内嵌 Gateway、向子进程注入代理或 base URL、等待执行、排空捕获并停止
Gateway。轨迹位于 Run 目录下的 `.capture/`。

### 事件时间戳与顺序

`events.trace.jsonl` 以 `pvisor.trace/6` 文件头开始。`position.offset` 表示文件内顺序，
`event.observed_at_unix_ms` 表示观测时间，`event.caused_by` 将响应关联到已知请求。

Gateway 内容位于 `event.data.payload.content`，story/session 路由位于
`event.data.payload.story`，call 关联位于 `event.data.payload.correlation`。
普通运行不生成轨迹。请为 v6 使用新目录，写入方会拒绝旧文件。

客户端只有使用注入的代理或 base URL 才能被观察；直接 socket 是否受限取决于 executor，
实际隔离边界以 Run Bundle 为准。

Gateway 捕获用于核对模型流量。[从历史边界继续执行](replay.md)使用的是 Agent 自身保存的原生轨迹；需要回放时，也要保留所选适配器要求的原生会话文件。
