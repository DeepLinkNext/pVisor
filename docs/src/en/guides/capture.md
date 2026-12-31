# Capture agent trajectories

Enable Gateway capture on a task to inspect the requests an agent sends to a model and the responses it receives. Capture records traffic passing through Gateway and starts and stops with the task. It needs no standalone Gateway command or daemon. See [capabilities and evidence](../concepts/capabilities-and-evidence.md) for the distinction between capture coverage and enforcement.

Install `pvisor` with the [installation guide](../start/installation.md). Use a build with the `gateway` feature. The following native task runs on the host and writes directly to the workspace by default.

```bash
export DEEPSEEK_API_KEY=sk-...
pvisor run --session \
  --name deepseek \
  --gateway-mode capture \
  --gateway-route 'name="deepseek", upstream="https://api.deepseek.com/v1", api_key_env="DEEPSEEK_API_KEY"' \
  --gateway-route 'name="*", forward="deepseek"' \
  -- claude
```

pVisor starts an embedded Gateway, injects proxy or base-URL configuration into the child process, waits for execution, drains capture and stops the Gateway. Find the trace in `.capture/` under the task directory.

### Event timestamps and order

`events.trace.jsonl` starts with a `pvisor.trace/6` header. `position.offset` orders records in the file. `event.observed_at_unix_ms` is the observation time and `event.caused_by` links a response to its known request.

Gateway content lives in `event.data.payload.content`, story/session routing in `event.data.payload.story`, and call linkage in `event.data.payload.correlation`. Ordinary runs have no trace. Use a fresh directory for v6; the writer refuses older files.

A client is observable only when it uses the injected proxy or base URL. The executor determines whether direct sockets are restricted. Check `executor_observations` in the Run Bundle for the controls it installed.

Use Gateway capture to inspect model traffic. [Continuing from a historical boundary](replay.md) uses the agent's own native trajectory; retain the native session files required by the selected replay adapter too.
