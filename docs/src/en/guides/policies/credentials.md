# Credentials and environment

Fresh CLI launches project a small baseline environment. Credentials in readable files can still be visible to the agent.

## Environment projection

| Case | Behavior |
| --- | --- |
| Fresh `spawn` commands, including Codex and ZCode | Disable host environment inheritance and project baseline variables such as `HOME`, `PATH`, `LANG`, `SHELL`, `TERM`, `USER`, and `LOGNAME` |
| Explicit `--pass-env NAME` | Hands the named variable to the agent |
| `--clear-pass-env` | Clears `run.pass_env` from the config file; later `--pass-env` flags still apply |

`--safe` clears `run.pass_env` from the config file, so under `--safe` credentials can only be delivered with an explicit `--pass-env` on the command line. The variables actually projected are listed in the Environment and resources section of `review --details`.

pVisor also injects runtime variables such as `PVISOR_RUN_ID`; when a network proxy is enabled it injects `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and their lowercase forms.

## HOME and local credential files

Linux Host `--safe` uses private views of `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` and `XDG_CACHE_HOME`. State changes there are discarded at exit. Passing an application-specific path with `--pass-env` does not grant filesystem access or create another private view. macOS Host does not support staging; use a VM for staged work.

The `--safe` preset denies access to `.ssh`, `.gnupg` and private-key files within the view; see [file policies](files.md). On Linux, overlay deny rules do not hide secret files at original paths outside the workspace view. Use `--filesystem sandbox` or a VM when you need a stronger guarantee.

## Two ways to deliver an API key

| Method | How | Can the agent see the key? |
| --- | --- | --- |
| Environment variable | `--pass-env OPENAI_API_KEY` | Yes, and it can use it however it likes |
| Gateway-held | Configure a Gateway route with `api_key_env` pointing at a trusted-side variable | No; the agent only connects to the Gateway |

Save the route in `openai.toml`. Supply the key in the host environment.

```toml
[gateway]
mode = "route"

[[gateway.routes]]
name = "openai"
provider = "openai"
upstream = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
```

```bash
pvisor run --config openai.toml --safe -- my-agent
```

Prefer [Gateway routing](../capture.md): the key stays on the trusted side and the task does not save a model transcript.

Gateway-held keys are delegated only to supported model POST endpoints; unknown
or administrative actions are rejected before forwarding. Model discovery is
served locally. A configured model grant can still operate under `no-network`,
which controls ordinary proxy egress. See [Gateway action scope](../../design/gateway.md#delegated-credential-actions)
for supported paths and custom upstream prefix requirements.

## Out of scope

pVisor does not track how credentials handed to the agent through `--pass-env` are used, and it does not make them expire. See the [threat model](../../security/threat-model.md).
