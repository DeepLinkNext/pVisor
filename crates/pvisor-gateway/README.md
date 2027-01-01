# pvisor-gateway

Gateway authorizes model requests, delegates upstream credentials and translates
provider protocols. It serves HTTP without a storage directory, transcript,
session index or recovery worker. An agent, supplier or captured process output
may independently retain content.

[`pvisor-overlaynet`](../pvisor-overlaynet/README.md) owns transport, ordinary
proxy policy and interception metrics. Network data-plane callers use
`pvisor_overlaynet::api` and its declared traits. Policy records belong to
`pvisor_core::network`.

## Running a Gateway

Native tasks select `gateway.mode = "route"` and explicit routes. For an
embedded server use `runtime::in_process::InProcessGateway::start(config)` or
`start_with_runtime(config, runtime)`. Async callers can supply already-bound
listeners to `serve_with_listeners_and_shutdown`. Readiness follows policy
validation and binding of both listeners. `GET /admin/status` reports listener
addresses, startup time, active requests and interception counters.

Routes and egress rules are fixed for the lifetime of the service. Each
destination still passes policy, controller and resolved-address checks.
`InProcessRuntime.root_session_id` and `execution_id` come from the host.
Client session headers partition tool context, never authorization. A VM owner
must set `resolved_address_policy` to `VmEgress`, including for network-only
operation. Host proxies default to `HostConnectorAliases`.

When pVisor owns supplier credentials, it generates a fresh local SDK token per
Execution. Gateway consumes it before dispatch. Missing or foreign tokens get
401. An unsandboxed process running as the same host UID may access a token.
Only [supported model actions](../../docs/src/en/design/gateway.md#delegated-credential-actions)
can use delegated credentials. Ordinary proxy traffic follows OverlayNet policy.

`InProcessRuntime.model_events` optionally accepts a bounded Tokio channel.
Each `ModelEvent` contains a generated call ID and a `ModelEventKind`:
request, buffered response, stream completion, or cancellation with a fixed
reason and received byte count. A full or closed channel drops notifications.
They contain no client headers or message bodies, and cannot prove delivery
to the guest. Model waits are independent of this channel.

## Conversion and resource limits

Protocol bridges parse provider data into `llm` types, then render the target
wire format. `understanding::understand_request` accepts bytes and
`understanding::understand_request_value` accepts parsed JSON. Both return
the semantic request consumed by `conversion::translate_request_for_bridge`.
`conversion::translate_response_for_bridge` handles buffered replies.
Provider wire formats are never chained through an intermediate Chat request.
Gemini cached content suppresses system/tool declarations, while optional
zero-valued usage details retain their source-presence semantics.

- JSON requests are limited to 16 MiB. Oversize returns 413; upload failure
  returns 400. Both precede model-wait admission and upstream dispatch.
- Buffered replies are limited to 32 MiB. SSE frames have a 2 MiB limit
  excluding the delimiter. The streaming decoder keeps a partial frame and
  bounded protocol state, not a copy of the stream. The delivery queue applies
  backpressure. Upstream read inactivity times out after ten minutes.
- Translated Responses terminal events repeat text and function arguments.
  Their content budget is 32 MiB. Candidate and tool maps are limited to
  1,024 entries; tool IDs to 4,096 bytes. The Responses-to-Chat bridge may
  reuse up to 16 KiB of reasoning for follow-up tool calls. Oversized
  reasoning is discarded rather than truncated.
- Transparent streams preserve upstream bytes even on a decoding error.
  Errors prevent successful completion at EOF. Translation errors stop
  delivery without synthesizing a successful terminal. Chat Completions
  requires a finish reason for every candidate; `[DONE]` alone is insufficient.
- `TokenUsage::merge` is atomic on overflow. Metrics report provider token
  totals without estimating prices. Semantic totals are at least input plus output, with checked
  addition. Messages usage updates retain omitted fields and replace supplied
  fields, including zeros, without recursively merging nested objects.
  `extract_usage_from_sse` uses the same cumulative Messages updates as the
  stream decoder. Only independent, untyped usage records are added together.

## Host-observed inference waits

Install [`ModelWaitLifecycle`](src/model_wait.rs) through
`InProcessRuntime.model_wait` or `GatewayDriverConfig::model_wait`. The host
observes every authorized model call. Client headers cannot enable, disable
or bypass the lifecycle. A model request is a scheduling hint only. The VM
owner still needs guest-kernel idle evidence and must retain pause ownership.

Gateway reserves a guard after authorization and credential resolution, then
awaits `enter` before upstream dispatch. Buffered replies cross the delivery
barrier at body EOF or read failure. By default SSE waits for the first
nonempty chunk, EOF or error. `ModelWait::stream_buffer` can defer delivery
until a byte limit (1 byte to 16 MiB), fixed deadline (>0 to 60 seconds),
host wake, EOF or error. Heartbeats do not extend the deadline. One oversized
transport chunk may leave a suffix for ordered delivery after the copied
prefix. The limit excludes transport buffers, protocol state and that suffix.

Repeated streams call `before_batch` to resume and hold off rearming.
An internal marker acknowledges consumption of prior queue items by the
HTTP writer, not a TCP or guest ACK. Only then can `after_batch` release
the hold and the next batch begin. The final drain calls `before_delivery`
once. Failed entry or delivery, a dropped handler or shutdown cancels a
pending guard once. Cleanup must be bounded, fenced and nonblocking.
Shutdown allows one second for existing cancellation responses, then closes
outstanding proxy and admin transport I/O.

`ModelWaitLifecycle::reserve_download` can supply the host wait hook for
authorized GET and CONNECT traffic. CONNECT is opaque; it does not identify
model requests. The [native adapter](../pvisor/README.md#cooperative-model-waits-opt-in-rust-api)
owns resume, offload and concurrent-call arbitration. Gateway does not release
scheduler reservations. The [sandbox daemon](../../docs/src/en/design/daemon/index.md#integration)
uses a different proxy path.

## Develop

Run `mise run test -- pvisor-gateway`. See [test coverage](tests/README.md),
[Gateway design](../../docs/src/en/design/gateway.md) and
[routing configuration](../../docs/src/en/guides/capture.md).
