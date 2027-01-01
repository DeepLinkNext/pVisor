# S-DOC-041：H01 Gateway 路由与持久 stage


建议场景：适合使用模型路由、但不在本地保存对话的任务。

准备：启用 Gateway 的构建，Linux user/mount namespace 和 FUSE 可用。

**语义**：Gateway 与 stage 成功建立。示例上游是占位地址，`/bin/true` 不发送模型请求；此例不验证对话内容。管理监听地址与运行记录中的 `gateway_listen` 不是同一个服务地址。

**理由**：在 TOML 中配置路由、管理监听和会话头，验证代理计数和文件变更仍可审查，且不写本地轨迹。

**违反示例**：Gateway/stage 未建立，或 gateway_listen 不是有效的 loopback 地址。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-041 --timeout 180 <<'CASE'
> require_python3
> require_stage
> case_setup
> case_run success <<'CASE_COMMAND'
> cat > gateway.toml <<TOML
> [overlaynet]
> mode = "proxy"
> [gateway]
> mode = "route"
> admin_listen = "$CASE_GATEWAY_LISTEN"
> session_header = "X-Session-ID"
> [[gateway.routes]]
> name = "default"
> upstream = "https://example.com/v1"
> TOML
> pvisor run --config gateway.toml --stage "$CASE_ROOT/gateway-stage" -- "$CASE_TRUE"
> CASE_COMMAND
>
> record_get gateway_listen | grep -Eq '^127\.0\.0\.1:[0-9]+$'
> test "$(record_get gateway_listen)" != "$CASE_GATEWAY_LISTEN"
> bundle_expect network.interception.driver explicit-proxy
> bundle_expect network.intercepted.requests_seen 0
> bundle_expect filesystem.state staged
> assert_absent "$CASE_ROOT/gateway-stage/.capture"
> CASE
PASS S-DOC-041
```
