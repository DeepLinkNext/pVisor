# Gateway implementation

Gateway is a runtime driver embedded in pVisor for authorized model routing. It starts and stops with the Execution. The public CLI has no standalone Gateway daemon and does not record a local model transcript.

The [sandbox daemon](daemon/index.md) does not embed this Gateway. Its execd/egress endpoint proxy forwards prepared OpenSandbox services; it does not perform model routing/capture, inference-idle pause coordination or CPU-reservation release. These are distinct data paths, even though both forward HTTP.

## Data path

```text
Agent → injected proxy or base URL → OverlayNet HTTP path
      → protocol adapter → authorized upstream → client response
```

Gateway compiles egress rules before signaling readiness. Each destination still requires a policy decision, controller approval where applicable and resolved-address checks. The host binds the Execution identity. Session headers can partition tool-call context but cannot grant access.

## Delegated credential actions {#delegated-credential-actions}

Gateway checks the HTTP method and endpoint before selecting a model route or
resolving its credential. POST is allowed for Chat Completions, Messages,
Responses, Embeddings and token counting at their exact unversioned or
`/v1` paths. Native Gemini allows `models/{model}:generateContent`,
`:streamGenerateContent` and `:countTokens` under `/v1`, `/v1beta` or no version
prefix. GET `/models`, `/v1/models` and `/v1beta/models` returns the local model
configuration without contacting an upstream. One trailing slash is accepted.
Administrative endpoints, other methods, unknown paths, ambiguous escaped/dot/
repeated-slash paths and method/path override headers or query parameters
(`_method`, `method`, `path`, `url` and related spellings) are rejected. Ordinary
API query parameters such as `alt=sse` and `api-version` are preserved.

The protocol bridge result is checked again. Gemini uses the URI model as its
identity, rejects a conflicting body model and rewrites the URI when a route
forwards to another model. Model path segments accept ASCII letters, digits,
hyphens, underscores and dots, but cannot be `.` or `..`.

Clients must use these Gateway paths; arbitrary client prefixes are rejected even if they
match a protocol suffix. A trusted route's `upstream`
can still include a service prefix such as `/team/v1`. The configured upstream
must implement the advertised API semantics. The ordinary egress policy and
the explicit delegated model grant are separate: `no-network` can still permit
these model requests. Action checks do not establish a spend budget.

The legacy Detect classification has no defined delegated model action and is
not on this allowlist. Realtime HTTP session/credential management is also not
delegated; WebSocket transport retains its explicit unsupported response.

## Streaming and delivery

The Gateway limits JSON requests to 16 MiB, buffered responses to 32 MiB and each SSE frame to 2 MiB. It forwards streams through a bounded queue without keeping a raw copy of the entire response. Translated Responses streams repeat text and function arguments in the final event, so the renderer buffers up to 32 MiB of terminal content. The limit does not count bytes already forwarded on transparent routes.

The host can install `ModelWaitLifecycle` after binding the Execution. Gateway reserves a wait only after authorization and credential resolution. Delivery waits for the host to resume the Execution. A dropped connection cancels a pending wait. For Chat Completions, `[DONE]` alone cannot replace a finish reason for each candidate.

## Observation boundary

`GET /admin/status` reports listener addresses, startup time, active requests and aggregate interception metrics. Direct sockets can bypass an explicit proxy without executor network enforcement.

Rust callers can supply a bounded `model_events` channel for call IDs and delivery transitions. Notifications omit headers and bodies. A full or closed channel drops notifications without blocking the request. Check the [Run Bundle](../reference/run-bundle.md) for execution results.

## Code ownership

| Component | Source area | Responsibility |
| --- | --- | --- |
| Protocol parsing/forwarding | `pvisor-gateway` | Model protocol conversion and call observation |
| Runtime integration | `pvisor` | Execution lifecycle, routes, model waits and shutdown |
| Network path | `pvisor-overlaynet` | Proxy transport and policy integration |

See [Gateway routing](../guides/capture.md) for usage, [OverlayNet](overlaynet.md) for network enforcement and [Core architecture](architecture.md) for component ownership.
