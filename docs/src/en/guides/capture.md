# Route model requests through Gateway

Gateway forwards authorized model requests and holds upstream credentials on the host. It starts and stops with the task and does not store model conversations.

Install `pvisor` with the [installation guide](../start/installation.md). Use a build with the `gateway` feature. The following native task runs on the host and writes directly to the workspace by default.

Save this as `gateway.toml`. Supply `DEEPSEEK_API_KEY` through the host environment, not the file.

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

pVisor injects proxy or base-URL configuration into the child process. Check `network.intercepted` in the Run Bundle for aggregate traffic counters. They do not prove that every request went through Gateway.

### What the task records

The agent, model provider or captured stdout/stderr may still retain content. Protect these records separately.

A client is observable only when it uses the injected proxy or base URL. The executor determines whether direct sockets are restricted. Check `executor_observations` in the Run Bundle for the controls it installed.

[Continuing from a historical boundary](replay.md) uses the agent's own native trajectory. Retain the native files required by the selected replay adapter.
