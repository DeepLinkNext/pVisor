---
description: Choose a VM for agent tools, delegate individual commands or run a local CLI agent with explicit credentials and network access.
---

# Connect your agent

Decide which process needs isolation and who can change the project before sharing credentials. For example, [native Codex](codex.md#native-codex) runs in a VM and writes directly to the project. With [host Codex delegation](codex.md#codex-vm), only delegated commands run in the offline VM and their edits wait for review.

Choose a workflow:

- **Tools in an OCI image:** [run the test command inside a container](../../start/first-run.md#docker-style). Mount only its inputs. On Linux, [use `:stage`](../../start/first-run.md#docker-stage) when a tool should edit files without writing directly to the project. For parallel jobs, [give each attempt its own workspace](../parallel-agents.md).

- **Local script, strictly offline:** use [Linux `run @host`](../../start/first-run.md#agent-style) or keep `--overlaynet-deny-all` in the [native script example](custom-scripts.md). `--safe` alone can grant network access even to a shell.
- **Existing IDE or agent conversation:** delegate individual commands to pVisor, or use the [Pi, DSH and Codex task plugins](plugins.md). Only delegated tasks run under pVisor; the IDE and built-in tools keep their own permissions.
- **Whole CLI agent using a remote model API:** `@host` cannot reach it. The [Claude Code example](claude-code.md#repair-task) and steps below use `run --config` with the safe profile on Linux. Its selective proxy cannot block direct sockets. For mandatory destination limits, use a [prepared VM](../executors/vm.md) with [OverlayNet](../policies/network.md).

<div class="pv-guide-steps" markdown="1">

1. ### Check the agent and authentication {#prepare-agent}

    Check the command in the terminal where you will launch the task, for example Claude Code:

    ```bash title="Shell"
    command -v claude
    ```

    Expect a local executable path. For an image-based VM, install the agent in the image instead.

    Choose model authentication with the [Claude Code](claude-code.md) or [Codex CLI](codex.md) guide. For API keys, set the variable in the current terminal using your existing credential manager and pass it explicitly. Keep real keys out of project files and example commands. HOME isolation may hide host login state; check that the agent can authenticate in the task.

1. ### Launch from the project directory {#launch-agent}

    Run at the root of the project to modify, for example with `ANTHROPIC_API_KEY` already set:

    ```bash title="Shell"
    task=$(mktemp)
    printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
    pvisor run --config "$task" --pass-env ANTHROPIC_API_KEY -- claude
    ```

    Specify the goal, allowed file scope, and required tests. Wait for the agent to finish and exit back to the launching terminal. For model connectivity or dependency-download failures, check destinations and credentials against the network table below. Retain errors and task records before changing configuration and retrying.

1. ### Review and accept results {#accept-results}

    ```bash title="Shell"
    pvisor status last
    pvisor review last --diff
    ```

    Inspect task status, candidate files, and test output before accepting actual paths. Run key tests again in the original project. See [staged task handoff](../index.md#handoff) for commands and remaining-change cleanup. Failed or cancelled tasks may still have candidate files; inspect status before deciding rather than deleting the stage directly.

</div>

## Approval settings and verification scope {#approval-scope}

Retain the agent's own approval settings and decide from actual tool prompts. pVisor does not automatically disable agent or IDE approvals; authentication, deployment, pushes, and paid operations retain their own controls. See [Claude Code verification scope](claude-code.md#verification) for recorded client-version evidence, cloud-tutorial acceptance gaps, and prompts to record.

## Files, credentials, and networking {#controls}

- **Writes:** Plain Host tasks write through by default. The Linux Host safe profile stages workspace changes. Discarding them cannot reverse a push, API request or charge.
- **Reads:** In the staged view, `--safe` denies `.ssh`, `.gnupg` and names such as `id_rsa`. For `.env`, `*.pem` and `*.key`, the default is `warn`: it reports the path but allows access. Remove secrets or set [deny rules](../policies/files.md) before launch. `--no-agent-defaults` skips personal agent configuration and presets; even on [`@root`](../../reference/cli.md#run-host-tools), where it is the default, it does not hide files.
- **Credentials:** Linux host `--safe` discards private HOME changes at exit. Pass only required variables with `--pass-env NAME` or let Gateway hold the key. See [credentials and environment](../policies/credentials.md).

**Network:** Without Gateway routes or overrides, `run.profile = "safe"` requests these HTTPS destinations (port 443) by **direct executable name**. A wrapper matches its own name, not the agent inside it. Allowing a host also permits non-inference requests to that host.

| Agent | Executable | `--safe` default allowlist | Guide |
| --- | --- | --- | --- |
| Claude Code | `claude` | `api.anthropic.com` | [Claude Code](claude-code.md) |
| Codex CLI | `codex` | `api.openai.com`, `chatgpt.com`, `ab.chatgpt.com` | [Codex CLI](codex.md) |
| Gemini CLI | `gemini` | `generativelanguage.googleapis.com` | See [`--safe` presets](../../reference/cli.md#safe-参数预设) |
| ZCode | `zcode` | No preset; needs `--overlaynet-allow` | See "Agents without presets" below |
| aider | `aider` | No preset; needs `--overlaynet-allow` | See "Agents without presets" below |
| OpenCode | `opencode` | No preset; needs `--overlaynet-allow` | See "Agents without presets" below |
| Any script | Any | None; `bash`, `sh`, `zsh`, `fish` reuse the Codex destinations | [Any script](custom-scripts.md) |

Unrecognized names get no preset grants. `--overlaynet-allow HOST:PORT` replaces the preset list.

## Agents without presets {#custom-agent}

Take aider as the example: install it in the selected executor, pick the provider in the agent's own configuration, then explicitly allow its API destination and pass the credential variable (variable names come from the agent's own documentation, such as `OPENAI_API_KEY` or `GEMINI_API_KEY`):

```bash title="Shell"
task=$(mktemp)
printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
pvisor run --config "$task" --overlaynet-allow api.openai.com:443 \
  --pass-env OPENAI_API_KEY -- aider
pvisor review --details last
pvisor apply last --path src
```

Logins, other providers and dependency downloads each need their own allowed destination.

After a run, check the installed controls and observations in the Run Bundle. Supported agent version ranges are not systematically tested; see [end-to-end tasks](../../benchmarks/agent-tasks.md).

!!! note "Experimental integrations"
    The aider, Gemini CLI, and OpenCode integrations use only existing pVisor options and stay experimental until a pinned-version regression exists.
