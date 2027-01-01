# pvisor-gateway 集成测试

运行 `mise run test -- pvisor-gateway`。HTTP 用例使用本地受控上游，不需要供应商凭据。
实现与资源限制见 [Gateway](../README.md)。

## 协议与数据

| 入口 | 验证内容 |
| --- | --- |
| `ag_fixture_tests.rs`、`llm_fixtures.rs` | 协议转换、图片输入、工具调用与用量统计 |
| `semantic_conversion.rs`、`semantic_rendering_contracts.rs` | Codex 历史、并行工具结果顺序、Gemini 缓存、消息合并和可选字段 |
| `usage_contracts.rs`、`stream_usage_contracts.rs` | 用量溢出与原子合并、零值覆盖、实例隔离、UTF-8 分块和精确透传 |
| `model_api_forwarding.rs` | Chat Completions、Responses、Messages 的文本和工具调用，覆盖普通响应与 SSE |
| `credential_action_scope.rs`、`network_policy_http.rs` | 授权、凭据隔离、网络策略、管理接口与关闭 |

[`fixtures/`](fixtures/README.md) 包含 agentgateway 数据、许可说明和
[本地补充用例](fixtures/local/README.md)。`support/ag_fixtures.rs` 负责加载和比较快照。

## 模型等待与流式交付

`model_wait_http.rs` 分别验证无生命周期、单次等待和多轮等待的交付屏障。
故障用例覆盖请求上传失败、响应头前断连、上游提前 EOF、帧中断、工具调用参数
不完整、客户端关闭和停止服务。失败不得生成成功终态。通过调用 ID 关联请求与
终态，检查取消次数、上游资源释放、后续请求和有界关闭。通知通道满或关闭时，
请求仍须完成，通知不得包含正文或凭据。

长流用例通过真实 HTTP 在本地转发超过 64 MiB 的 SSE 数据，逐块核对全部字节，
不在测试端拼接完整响应。帧大小、分隔符拆分、推理上下文上限和协议状态由
`src/conversion/typed_stream.rs` 的单元测试覆盖。

`src/model_wait/` 的内部测试覆盖前缀缓冲、固定等待预算、外部唤醒、重复批次和
排空确认。HTTP 屏障只说明交付顺序，不证明真实 VM 内存回收或延迟收益。
原生 VM 验证见 [工程探针](../../pvisor/README.md#long-reasoning-engineering-probe)。
