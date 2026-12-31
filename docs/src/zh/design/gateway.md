# Gateway 实现

Gateway 是嵌入 pVisor 的运行时驱动，负责已授权的模型调用路由。它随 Execution 启停，公共 CLI 不提供独立 Gateway daemon，也不录制本地模型对话。

[Sandbox daemon](daemon/index.md) 未嵌入该 Gateway。它的 execd/egress 端点代理转发预制 OpenSandbox 服务，不提供模型路由／捕获、推理空闲 pause 协调或 CPU 预留释放。即使都转发 HTTP，这仍是不同数据路径。

## 数据路径

```text
Agent → 注入的代理或 base URL → OverlayNet HTTP 路径
      → 协议适配器 → 已授权的上游 → 客户端响应
```

Gateway 在报告就绪前编译出站规则。每个目标仍需单独进行策略判定、适用的控制器授权和解析后地址检查。宿主绑定 Execution 身份。会话头可用于区分工具调用上下文，不能授予访问权限。

## 委托凭据的动作范围 {#delegated-credential-actions}

Gateway 在选择模型路由、解析凭据之前检查 HTTP method 和端点。POST 允许
Chat Completions、Messages、Responses、Embeddings 和 token counting
的精确路径，支持无版本前缀或 `/v1`。原生 Gemini 支持 `/v1`、`/v1beta` 或
无版本前缀下的 `models/{model}:generateContent`、`:streamGenerateContent`
和 `:countTokens`。GET `/models`、`/v1/models`、`/v1beta/models` 只返回本地
模型配置，不联系上游。允许一个末尾斜杠。管理端点、其他 method、未知路径、
有转义/dot/重复斜杠歧义的路径，以及 method/path override headers 或 query
参数（`_method`、`method`、`path`、`url` 等）会被拒绝。`alt=sse`、`api-version`
等正常 API query 参数继续保留。

协议桥转换出的路径也要重新检查。Gemini 以 URI model 为身份，拒绝冲突的
body model；route forwarding 到其他模型时同步改写 URI。模型路径段只允许
ASCII 字母、数字、连字符、下划线和点，但不能是 `.` 或 `..`。

客户端必须使用这些 Gateway 路径；任意客户端前缀即使匹配协议后缀
也会被拒绝。可信 route 的 `upstream` 仍可包含 `/team/v1` 这样的服务前缀。
配置的上游必须实现所声明的 API 语义。普通网络出口权限与显式模型委托权限
分开：`no-network` 仍可允许这些模型调用。动作检查不限制消费预算。

旧 Detect 分类没有已定义的模型委托动作，不在白名单中。Realtime HTTP session/
凭据管理也不受委托；WebSocket 继续显式返回不支持。

## 流式转发与交付

Gateway 将 JSON 请求限制在 16 MiB，缓冲响应限制在 32 MiB，单个 SSE 帧限制在 2 MiB。流式响应经有界队列转发，不保留完整原始响应。转换到 Responses 协议时，终止事件需要重复文本和函数参数，因此渲染器最多缓冲 32 MiB 终止内容。这个限制不累计透传路径已转发的字节。

宿主绑定 Execution 后可安装 `ModelWaitLifecycle`。Gateway 只在授权通过并解析凭据后申请等待，宿主恢复 Execution 后才能交付。连接断开会取消尚未完成的等待。对于 Chat Completions，单独的 `[DONE]` 不能代替各候选项的结束原因。

## 观察边界

`GET /admin/status` 返回监听地址、启动时间、活跃请求数和汇总拦截指标。执行器没有强制网络边界时，直接连接可以绕过显式代理。

Rust 调用方可以提供有界 `model_events` 通道，接收调用 ID 和交付状态变化。通知不包含请求头或正文。通道已满或关闭时，Gateway 丢弃通知，不阻塞请求。执行结果见 [Run Bundle](../reference/run-bundle.md)。

## 代码职责

| 组件 | 源码区域 | 职责 |
| --- | --- | --- |
| 协议解析与转发 | `pvisor-gateway` | 模型协议转换与调用观察 |
| 运行时集成 | `pvisor` | Execution 生命周期、路由配置、模型等待和关闭 |
| 网络路径 | `pvisor-overlaynet` | 代理传输和策略接入 |

使用方式见[Gateway 路由](../guides/capture.md)。网络强制控制见 [OverlayNet](overlaynet.md)，组件归属见[核心架构](architecture.md)。
