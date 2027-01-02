---
description: "Ask a signed-in Codex CLI to fix a test in a pVisor VM, review two edits and accept just the code. Also covers whole-agent Linux Host staging."
---

# Codex CLI

Choose [delegation](#codex-vm) to review edits before they reach your project. Choose [native Codex](#native-codex) to run the client itself in a VM with **immediate write access**. A saved conversation tells you what was discussed; use [writeback history](../review-apply.md#handoff) to check which staged files were accepted.

## Start native Codex in an image {#native-codex}

Run these commands in a trusted project. The first launch builds a local image over the network. No host Node.js or Codex installation is required.

Check `pvisor agent --help` first. Both modes require `pvisor-agent` beside `pvisor`. Use `pvisor agent codex` for native Codex in a VM. For staged tasks, replace the former top-level `codex` command with `pvisor agent delegate codex`, not the native command.

```bash
pvisor agent codex -- login --device-auth
pvisor agent codex
pvisor agent codex -- resume --last
```

`pvisor agent codex --help` prints local help without building the image. Pass native options after `--`: `pvisor agent codex -- --help` runs Codex inside the VM. The VM uses bridge networking and mounts the current directory read-write. **Edits immediately affect the host project.** The `pvisor-codex-home` volume stores guest login and history. Sign out with `pvisor agent codex -- logout`.

## Review edits with host Codex and an offline VM {#codex-vm}

From a trusted Git project, give Codex a task. Check `pvisor agent delegate codex --help`. You need a working Linux VM, Node.js 22.19+ and a signed-in host Codex CLI. This uses your model allowance.

```bash
pvisor agent delegate codex "Fix the failing tests"
```

Delegation uses the host login and keeps conversations separate from native Codex. Run `pvisor onboard` in a single-toolchain project to share the image between the temporary demo and the first task. Use `pvisor onboard --demo` for Alpine only. The demo needs no model login.

The launcher checks for `Cargo.toml`, `go.mod` and `package.json` in that order and picks a Rust, Go or Node image. Other projects default to `python:3.12-alpine`. Use `--image` to supply a toolchain with dependencies already installed. The VM is offline. Initial image preparation can take minutes. The terminal shows the phase and elapsed time during preparation.

**Try a disposable project first.** Start in the pVisor source root. Skip the first line if you already built the debug product. The host needs Git and Python 3.

```bash
mise run build -- debug product
export PVISOR_SRC="$PWD"
export PATH="$PVISOR_SRC/target/debug:$PATH"
pvisor doctor
codex login status
```

Run `codex login` on the host if needed. Copy the example. Four of six subtests should fail.

```bash
demo=$(mktemp -d /tmp/pvisor-codex.XXXXXXXX) && cd "$demo" && git init -q &&
  cp "$PVISOR_SRC/examples/pvisor/09-codex/"*.py . &&
  python3 -B -m unittest checks
```

**Ask Codex to fix the code and add a changelog.**

```bash
pvisor onboard
pvisor agent delegate codex "Fix duration.py, leave checks.py unchanged, add CHANGELOG.md and run python3 -B -m unittest checks."
```

More than 12 changes spanning multiple directories open in a directory overview. Right opens a directory, Left returns, and Space toggles a group or file. Groups contain direct children. Press `r` on a complete text diff to mark it reviewed independently of selection. Large receipts group paths by directory. Check new files with `git status --short -uall` and tracked edits with `git diff`.

**Review in the same terminal.** Your project is still unchanged. Move with the arrow keys to see each diff. Scroll with PgUp/PgDn or jump between hunks with `n` and `p`. Press `/`, type part of a path and press Enter. Use `a` to toggle matches, up to 200 selections per batch. Picks outside the filter remain included in the preview. Clear the filter with Esc before discarding the remainder. With an inferred image missing from the adapter cache, the host starts downloading the image alongside Codex. The first turn starts after the download finishes. The progress line shows elapsed time for the turn.

After a follow-up or resume, selections survive only if the full text diff and file metadata still match. Review files marked `!` again. Writeback requires preview and confirmation. The final summary separates written files, discarded edits and post-write verification.

- Press `c`, type a follow-up such as “Shorten the changelog”, and press Enter. Until writeback, the same conversation stays open and commands inherit the latest project files. Each VM starts fresh processes and a private HOME.
- Select only `duration.py` with Space. Press Enter to preview the target, selection, required files and diff. Press `b` to go back or `y` to write. After partial acceptance you can handle the remaining edits.
- Type `y` and press Enter to run `python3 -B -m unittest checks` in a fresh offline VM. Only the updated project is tested. A failed test leaves applied files in place. Back in review, press `x` to check the remaining list and `y` to discard the unwanted `CHANGELOG.md`.

Run `python3 -B -m unittest checks` on the host. It should pass. To decide later press `q` and run the following command from the same project. Choose by number when several proposals exist. Review defaults to the latest proposal per task. Use `pvisor agent delegate codex --history` to list retained versions and `pvisor agent delegate codex --review ID` to open one. Run `pvisor agent delegate codex --resume` to continue the original thread. Interactive conversations and tool output persist in private plugin state outside the project. Legacy proposals retain files only.

After writeback, the checklist separates written Node tests from the project default. It recognizes `*.test.js`, `*.test.mjs` and `*.test.cjs` in npm projects and explicit files successfully run via `node --test` in this conversation. Type `y` for all, numbers for a subset, or Enter to skip. Each command runs in a fresh offline VM. Check the individual results because the default suite may omit new tests.

If verification fails, type `c` and press Enter to ask Codex for a repair from the written project in a new VM. Unaccepted files stay separate. Press Enter alone to revisit the failure later with `pvisor agent delegate codex --resume`. Non-interactive runs only report results.

```bash
pvisor agent delegate codex --review
```

Host Codex runs read-only with existing credentials and ignores the personal configuration file. Only commands delegated to `pvisor_run` run in the offline VM. The host can pull images and contact the model. Project contents and task output may reach the model. For custom providers see [manual MCP setup](plugins.md#install).

## Run the entire Codex process on Linux Host {#run-codex}

Run Codex in your project, inspect its staged changes, and accept selected files after it exits. This path uses a locally installed Codex CLI, an API key, and Host file staging for project writes.

!!! note "Before you start"
    Complete [installation and Host staging setup](../../start/installation.md#local-prerequisites) and install Codex CLI. Choose a small task you can test and prepare model access. Retain Codex's own approval settings.

<div class="pv-guide-steps" markdown="1">

1. ### Check tools and open your project {#check-tools}

    Open a terminal at the project root and check both tools:

    ```bash title="Shell"
    pvisor --version
    codex --version
    ```

    Expect two version numbers. Record them and the current project state. Set `OPENAI_API_KEY` in this terminal through your existing credential manager, keeping the key out of project files.

1. ### Authenticate and launch in the staged environment {#launch-codex}

    Run from Bash or a compatible host shell:

    ```bash title="Shell"
    task=$(mktemp)
    printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
    pvisor run --config "$task" \
      --overlaynet-allow api.openai.com:443 \
      --pass-env OPENAI_API_KEY -- sh -c '
      printenv OPENAI_API_KEY | codex login --with-api-key && exec codex
    '
    ```

    Authentication and Codex run in the same task's private HOME. Login reads the key from standard input, keeping it out of command arguments. See [official OpenAI authentication guidance](https://developers.openai.com/codex/auth/).

    !!! tip "Authentication state"
        `--safe` discards HOME writes at task end, so authenticate again on the next launch. This example allows only the model API; configure dependency downloads and other destinations separately using [network policy](../policies/network.md).

1. ### Give it a task and inspect changes {#review-task}

    Specify a goal such as fixing a named failing test, preserving existing tests, and running relevant checks. Exit Codex when finished, then run in the original terminal:

    ```bash title="Shell"
    pvisor status last
    pvisor review last --diff
    ```

    Check task status, file differences, and actual test results. Files should remain staged, with no changes accepted into the original directory yet. `last` selects the most recently registered task for this workspace; finish review before starting another task here.

1. ### Accept selected files {#accept-task}

    Select paths that exist in your project, for example the source directory:

    ```bash title="Shell"
    pvisor apply last -i --path src
    ```

    Press `d` to check the destination and selected diff, then `y` to accept or `q` to quit. After accepting, rerun relevant tests in the original project. Once the remaining candidates are unnecessary, run `pvisor drop -i last`. Skip drop if everything was accepted. See [review and apply](../review-apply.md) for conflicts and failure recovery.

</div>

!!! note "Verification scope"
    This is an API-key integration path, without cloud-model end-to-end or approval-free acceptance evidence. Existing controlled-client tests use Codex 0.160.0; see [end-to-end tasks](../../benchmarks/agent-tasks.md) for scope. For task inputs with failing tests and explicit acceptance results, use the [Python repair example](claude-code.md#task-project) and give its task to Codex.

## What `--safe` does for Codex

The network preset matches the `codex` executable and allows only port 443 on `api.openai.com`, `chatgpt.com` and `ab.chatgpt.com`. On Linux Host, the default `$HOME/.codex` stays in the private HOME view. Changes there are discarded at exit and do not enter the workspace Run Bundle. Workspace staging and sensitive-path rules follow the [common Agent settings](index.md).

Fresh CLI launches do not copy `CODEX_HOME` by default. To use a custom path under the private HOME, set it in the host shell and pass `--pass-env CODEX_HOME`. Passing a path outside the private roots does not grant access or create another stage.

## Without `--safe`

Without `--safe`, a fresh Host `spawn` still projects only the baseline and named variables. Pass any required credentials explicitly. Codex state and project writes reach the host directly by default and cannot be undone with `drop`. Use `--safe` or `--stage PATH` when you need reviewable changes.

## Credentials

Under `--safe`, deliver credentials explicitly with `--pass-env OPENAI_API_KEY`, or configure a Gateway so the trusted side holds the key; see [credentials and environment](../policies/credentials.md).

## In a VM

For mandatory networking or fixed Linux userspace:

```bash
task=$(mktemp)
printf '[run]\nexecutor = "vm"\nprofile = "safe"\n[vm]\nimage = "my-agent-image:latest"\n' > "$task"
pvisor run --config "$task" -- codex
```

The image must contain Codex. See [libkrun VM](../executors/vm.md) for prerequisites and limits.

## Fork

To keep file state and try another approach, first confirm that the stopped host task meets the [workspace fork prerequisites](../fork-checkpoint.md):

```bash
pvisor fork last -- codex
```

See [checkpoints and forks](../fork-checkpoint.md).
