---
description: Run an offline command, inspect staged files, selectively apply changes, and discard the rest, step by step.
---

<a id="your-first-run"></a>
<a id="1-prepare-a-project"></a>
<a id="2-write-the-fake-agent"></a>
<a id="demo-script"></a>
<a id="3-run-unattended-within-the-boundary"></a>
<a id="4-review-changes-and-blocked-accesses"></a>
<a id="5-apply-only-what-you-want"></a>
<a id="6-use-your-own-command"></a>
<a id="7-after-switching-to-a-real-task"></a>

# Review staged edits or run a container {#local-workflow}

No FUSE or VM? Start with the [offline review exercise](../guides/ci.md#approval).
It uses a temporary example, not a real workload or a test of isolation.

For a real run without a model account, choose by where your tools are installed:

- [Local Linux tools (`run @host`)](#agent-style): run a shell offline on the host kernel, review two files and write back just one.
- [Tools in an image (`run IMAGE`)](#docker-style): pull an image on the host, then run it in a VM with guest networking off and no host directories mounted.

Need a VM with your host tools? On Linux x86_64/KVM, [`run @root`](../reference/cli.md#run-host-tools) stages writes but exposes readable host files, including credentials. Use an image with only the necessary mounts if those files must stay private.

## Review a local script's edits {#agent-style}

Use your local shell to create two candidate files and hand only the greeting back to the original directory. You are done when `hello.txt` is in the original directory and `scratch.txt` has been discarded. No model account, VM image, or running Daemon is needed. Run the steps in order in the same terminal and directory.

### Before you start {#before-you-start}

This demo requires Linux x86_64 with FUSE and user namespaces. Follow the [Host staging prerequisites](installation.md#local-prerequisites). On Apple Silicon macOS, use a [VM workspace](../guides/executors/vm.md) instead.

Use an interactive terminal (both input and output) and the same CLI throughout.
Check Host prerequisites before starting:

```bash
pvisor doctor
```

Look for `Host checks passed` in the [report](../reference/cli.md#doctor).
This is a preflight, not a test run. VM firmware is not required. If `doctor`
is missing, [check your build](installation.md#verify-installation); the `v0.4.0`
tag lacks `@host`. Run one block at a time and stop on errors or unexpected output.

<a id="prepare-demo"></a>

### 1. Create a demo directory {#prepare-workspace}

Open a terminal where you want to keep the demo files and create an empty directory:

```bash
mkdir pvisor-demo && cd pvisor-demo && pwd
```

Note the project path for the preview and stay here. Start in the common parent
of all files you want staged, not a subdirectory. If the directory exists,
choose a new name. No Git repository is needed.

### 2. Create files in a staged workspace {#run-and-stage}

Use an unused container name (`edit-demo` here). Check `pvisor ps -a` if unsure.

```bash
pvisor run --name edit-demo --network none @host sh -c '
  echo "Hello from pVisor" > hello.txt
  echo "Temporary notes" > scratch.txt
'
```

`@host` stages workspace edits automatically. Its only network mode, `--network none`, blocks external IP traffic and disables Gateway capture. If the name is taken, choose a fresh name and use it throughout.

The command writes to files without printing their contents. Both files should remain staged. Check that neither appeared in the original directory:

```bash
test ! -e hello.txt && test ! -e scratch.txt && echo 'Workspace unchanged'
```

Expected output:

```text
Workspace unchanged
```

If this line is absent, stop before applying anything. Check that the container started successfully and that you are in the right directory. For startup failures, see [troubleshooting](#troubleshooting) below.

### 3. Review the staged changes {#review-changes}

Stop other writers and keep them stopped through cleanup. Review by name:

```bash
pvisor review edit-demo --diff
```

Check for exactly two additions: `hello.txt` containing `Hello from pVisor`
and `scratch.txt` containing `Temporary notes`. Stop if either diff is missing
or incomplete, or if there are other changes.

### 4. Apply one file {#apply-changes}

Open the picker. Keep `--interactive`: `--path` alone can write without prompting.

```bash
pvisor apply edit-demo --interactive --path hello.txt
```

Only `hello.txt` should be checked. Press `d` to preview the selected diff.
In the picker, `a` selects all. **Only in the preview**, press `y` if the
project target matches `pwd` and the only change adds the exact greeting
to `hello.txt`. If anything differs, is blocked or refreshes, press `q`
and stop. Review again before making a new decision.

If apply fails, preserve the stage. For conflicts or a recovery warning, follow
[failure handling](../reference/cli.md#apply-results) before retrying or dropping.
After success, verify the original directory:

```bash
cat hello.txt
test ! -e scratch.txt && echo 'scratch.txt: absent'
```

The output should include:

```text
Hello from pVisor
scratch.txt: absent
```

`hello.txt` is now in the original directory; `scratch.txt` remains staged.
The first review ID is now stale.

### 5. Discard the remaining change {#discard-changes}

Review the remaining changes:

```bash
pvisor review edit-demo --diff
```

Expect only `scratch.txt` with `Temporary notes`. For a complete path list
without file contents or logs, use `pvisor review edit-demo --files`.
To discard **all** remaining changes, keep `-i` for confirmation:

```bash
pvisor drop -i edit-demo
```

Check the project root, `scratch.txt` and `0 environment; 0 unclassified`.
Type `y` and press Enter to discard, or press Enter alone to cancel.
The prompt checks its own inventory again before discarding. If anything
differs or the check fails, stop and review again. Do not retry without `-i`.

Only after drop succeeds, release the name and verify the project:

```bash
pvisor rm edit-demo
cat hello.txt
test ! -e scratch.txt && echo 'scratch.txt: absent'
```

Expect the same two lines again. `drop` discards pending changes and `rm` releases the container name. Both leave the accepted `hello.txt` in place.

### What happened? {#what-happened}

| Operation | Staged files | Files in the original directory |
| --- | --- | --- |
| `run @host` completes | Both files are candidates | Neither file exists |
| `apply --interactive --path hello.txt` completes | Temporary notes still await a decision | Only `hello.txt` |
| `drop` completes | Remaining candidates discarded | Still only `hello.txt` |

`Workspace unchanged` verifies writeback only. A script can still read files such as `.env` under a [warn rule](../guides/policies/files.md). `drop` cannot undo accepted files or external effects such as API calls in a networked run.

### Troubleshooting {#troubleshooting}

| Symptom | Check and next action |
| --- | --- |
| `--rm` rejected or name already in use | `@host` keeps edits for review. Choose a fresh name or find the existing ID with `pvisor ps -a --no-trunc`. Review the stopped task by ID, resolve all staged edits, then `pvisor rm ID`. Exporting alone does not clear them. |
| `frontend foreground process group` | Run the picker in a foreground terminal. A PTY alone is insufficient. For a CI command needing no input, omit `-it` and redirect stdin from `/dev/null`. |
| `unsafe owner executable ancestor` | Check the executable path, owner UID and mode in the error. Check UID mappings in managed runners or use a trusted installation directory. Do not relax shared directory permissions. No new workload or logs exist at this point. |
| `recovery_required` or missing review ID | Stop writes, keep the stage and target, and use `pvisor review edit-demo --history`. A successful preview is not a guarantee of write permissions. |
| `pvisor: command not found` | Activate the installation environment or put the native package's `bin` on `PATH`; see [installation checks](installation.md#verify-installation). |
| FUSE or mount failure | Check the Linux device and mount helper under [platform setup](installation.md#local-prerequisites). |
| `setgroups`, `uid_map`, or user namespace permission error | Check system user namespace and AppArmor policies; see the [Host executor](../guides/executors/host.md). |
| Container name collides with a local path | Use `pvisor ps -a --no-trunc` to find the [full container ID](../reference/sessions.md) and use it instead of the name. |
| `apply` refuses to run | Check that the container stopped, then inspect conflicts or incomplete records; see [review and apply](../guides/review-apply.md). |

`@host` refuses to start if required controls cannot be installed. Do not substitute plain `spawn`: it writes directly to the original workspace on the host by default.

### Optional: split preview and approval {#automation}

For unattended jobs, use the [Bash and jq handoff](../guides/ci.md#unattended)
with a separate approval gate. The following variant uses a human at the terminal.

For a **new run**, replace step 4 with these Bash commands only if
`pvisor apply --help` lists `--reviewed` and `--approved`. In step 3 use
`pvisor review edit-demo --details --diff` to see the pinned commands. After
checking that diff, use the ID following `--reviewed` in the `apply` suggestion as `REVIEW_ID`.
Stop if the ID is missing. Preview without writing:

```bash
pvisor apply edit-demo --reviewed "${REVIEW_ID:?}" --path hello.txt --dry-run --diff
```

Only after a successful preview matching the project, path and greeting
above, copy its **Selection ID** and execute the same selection:

```bash
read -r -p 'Selection ID: ' APPROVAL_ID
pvisor apply edit-demo --approved "${APPROVAL_ID:?}" --path hello.txt
```

On rejection or failure, stop and preserve the stage. Never remove `--approved`
or refresh the ID automatically. [Resolve any recovery warning](../reference/cli.md#apply-results)
and review again before retrying. On success, verify the project as in
[step 4](#apply-changes), then [review the remainder](#discard-changes) separately.

## Container commands {#docker-style}

New to pVisor on Apple Silicon? [Run your first container](container-quickstart.md) before trying this walkthrough.

In a local terminal, [install the CLI](installation.md#install-cli) and complete [VM platform setup](installation.md#docker-prerequisites). Linux x86_64 needs read/write access to `/dev/kvm`; Apple Silicon macOS needs a release package with the Hypervisor entitlement. No Docker Daemon or model account is needed, and this example mounts no host directory.

### 1. Prepare an image {#docker-image}

```bash
pvisor pull alpine:3.20
```

Wait for the download to complete. First use needs registry access and enough cache space; later runs can reuse the cache. Resolve download failures by checking connectivity and disk space before starting a container.

### 2. Execute one command {#docker-run}

```bash
pvisor run --rm --network none alpine:3.20 echo hello
```

Expect output containing `hello`. `--network none` disables guest networking; image download happens on the host. After exit, `--rm` removes this container while retaining the image cache.

Already familiar with `exec` and `stop`? On Linux, [try a staged mount](#docker-stage) next.

### 3. Keep it running and execute tools {#docker-exec}

Choose an unused name. If `pvisor-demo` exists, replace it throughout the following commands:

```bash
pvisor run -d --name pvisor-demo --network none alpine:3.20 sleep 600
pvisor ps
pvisor exec pvisor-demo sh -c 'echo "inside the VM" > /tmp/result.txt'
pvisor exec pvisor-demo cat /tmp/result.txt
```

`ps` should list a running `pvisor-demo`; the last command should print `inside the VM`. Both `exec` calls use the same container. The file lives in the VM's `/tmp`, outside your current host directory. `sleep 600` keeps it running for up to ten minutes; finish the remaining steps before it expires.

### 4. Stop and clean up {#docker-cleanup}

```bash
pvisor stop pvisor-demo
pvisor rm pvisor-demo
pvisor ps -a
```

The final list should no longer contain `pvisor-demo`. If ten minutes have elapsed and it has stopped, skip `stop` and run `rm` directly. Removal clears the container's writable layer, including `/tmp/result.txt`, while keeping cached images for reuse.

| Problem | Next action |
| --- | --- |
| KVM permissions or virtualization unavailable | Check [VM prerequisites](installation.md#docker-prerequisites); virtualized servers also need nested virtualization. |
| Image architecture mismatch | Use a native-architecture image; CPU emulation is not provided. |
| Name already exists | Inspect `pvisor ps -a` and choose another name; remove only containers you know belong to this demo. |
| `exec` cannot find a running instance | Check status and name with `pvisor ps -a`, including whether the sleep deadline elapsed. |

These commands manage a VM-backed image container. See the [container reference](../reference/cli.md#container-commands) for flags and volume persistence. This demo has no staged mounts, so there are no pending edits to resolve.

To run several services together, try [experimental Compose](../reference/cli.md#compose).

### Try `:stage` with the same image on Linux {#docker-stage}

A `:rw` bind writes directly into your project; `:ro` prevents writes. With `:stage`
the container can read and write, but you decide what to keep after exit. Use
`--name` instead of `--rm` so the results survive for review. Use a terminal and a
[current build](installation.md#verify-installation) supporting `:stage`, `review --files`
and `drop -i`. Use a fresh directory and unused name. Run each block separately and stop on errors.

```bash
mkdir stage-demo && pvisor run --name edit --network none \
  -v ./stage-demo:/work:stage alpine:3.20 \
  sh -ec 'echo useful > /work/result.txt; echo temporary > /work/scratch.txt'
```

Check that the host directory is empty and review both additions:

```bash
ls -A stage-demo
pvisor ps -a
pvisor review edit --diff
```

Expect no output from `ls`. The terminal's `CHANGES` column shows stage state,
not a file count. `staged` can be empty; `partial` means some changes were accepted.
Never assume `unknown` means empty. For `recovery_required`, inspect
`pvisor review edit --history` before proceeding. Do not discard or remove.

Just want a copy? For staged containers, use `pvisor export edit --path result.txt -o ./artifacts`
instead of `cp`. Check `artifacts/files/result.txt` in the new directory. Export
does not clear staged changes. To write back to the project instead:

```bash
pvisor apply edit --interactive --path result.txt
```

Press `d`. Press `y` only if the target is `stage-demo` and the only addition
is `result.txt` containing `useful`. Check the host and remaining proposals:

```bash
cat stage-demo/result.txt
pvisor drop -i edit
```

Type `y` and press Enter only if you saw `useful` and only `scratch.txt` remains.
Otherwise press Enter to cancel and stop. After successful discard, release the name:

```bash
pvisor rm edit && ls -A stage-demo
```

Only `result.txt` should remain. With multiple staged binds, [review each mount separately](../reference/cli.md#container-staged-binds).

## Next steps {#next-steps}

After the offline demo, [connect the agent or script you already use](../guides/agents/index.md). Try one small task in your own project: review the diff, then apply the files you want or discard the stage. Use the [review and apply guide](../guides/review-apply.md) if you need to handle conflicts.

If you started with an image container, try the [VM tool execution example](infrastructure.md) to collect structured results in a caller script. Look up flags, container selection, and storage rules in the [CLI reference](../reference/cli.md).
