# 1.4 Gateway 转发与管控 LLM 交互

**问题：Agent 使用注入的 OpenAI endpoint 时，Gateway 能否选择 upstream 而不保存对话？预期结果：2 次 upstream POST、2 次 Gateway sink request、0 次失败，没有 `.capture/`。**

`run.sh` 启动无需 API key 的 Mock LLM，再通过配置好的 pVisor Gateway 执行两轮 Agent，
由 Mock server 检查两轮请求的完整消息历史，Agent 检查两次回复和不同的调用 ID。
`mise run examples -- 04-gateway-llm-control` 检查这些产物的指标。
`configs/` 另外保留真实 DeepSeek、多厂商和 allowlist 配置模板。

## Run

```bash
./run.sh
mise run examples -- 04-gateway-llm-control  # 从仓库根执行并验证
```

## Links

- [pVisor examples](../README.md)
- [Gateway routing](../../../docs/src/zh/guides/capture.md)
- [Gateway architecture](../../../docs/src/zh/design/gateway.md)
