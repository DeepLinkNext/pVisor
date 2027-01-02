---
description: Run Alpine on an Apple Silicon Mac or Linux, review two proposed edits and keep just one file.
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

# Manage containers and review edits {#local-workflow}

If you just saw `hello` with the stable CLI, [run a second command in the same VM](#docker-exec).
To practice review, use a shell instead of a model. It creates `result.txt` and
`scratch.txt`. The project stays empty until you accept `result.txt`. Discarding
the other file should leave `result.txt` intact.

| Environment | Walkthrough | How to identify the staged changes |
| --- | --- | --- |
| Linux x86_64 with KVM | [Mount an empty directory with `:stage`](#docker-stage) | Container name `edit` |
| Apple Silicon Mac | [Stage a VM workspace](#macos-stage) | Directory `../stage-vm` outside the project |
| Linux with FUSE and user namespaces | [Run a local script without a VM](#agent-style) | Container name `edit-demo` |

[Check the CLI options](installation.md#verify-installation) before starting.
Stable `0.4.0` cannot complete the interactive review and cleanup steps.
Without a VM or FUSE, you can [preview an approval offline](../guides/ci.md#approval).

## Keep one file on a Mac {#macos-stage}

On macOS, use a [VM workspace](../guides/executors/vm.md) instead of a Linux `:stage` bind.
Check that your [build](installation.md#verify-installation) supports `run --workspace-stage`,
`review --files`, `review --history` and `drop -i`. If you changed builds,
[run Alpine again](#docker-run) with that CLI first.

Start in a fresh empty directory in an interactive terminal. Run each block separately and note the project path printed by `pwd`. Stop on errors or unexpected results.

```bash
mkdir agent-demo && cd agent-demo && pwd
```

Use a shell as the agent. `--workspace-stage` runs it in an offline Linux image VM and keeps proposed changes outside the project.

```bash
pvisor run --workspace-stage ../stage-vm --network none alpine:3.20 \
  sh -ec 'echo useful > result.txt; echo temporary > scratch.txt'
```

Check that `ls` prints nothing and the diff shows two additions, `result.txt` and `scratch.txt`.

```bash
ls -A
pvisor review ../stage-vm --diff
```

Stop other writers and open the picker with only the result preselected.

```bash
pvisor apply ../stage-vm -i --path result.txt
```

Press `d` to preview. Press `y` only if the target matches `pwd` and the only addition is `result.txt` containing `useful`. Otherwise quit with `q`.

```bash
cat result.txt
pvisor review ../stage-vm --files
```

Expect `useful` and only `scratch.txt` left to review. Check the discard list and type `y` then Enter only for that one file. Enter alone cancels.

```bash
pvisor drop -i ../stage-vm
```

Check that only `result.txt` remains in the project. The writeback history should show `1 committed, 0 pending`.

```bash
ls -A
pvisor review ../stage-vm --history
```

`../stage-vm` retains the task record. Review this native task by path. There is no container to remove with `pvisor rm`. Discard cannot undo accepted writes or external effects.

## Container commands {#docker-style}

Finish the [first container](container-quickstart.md) and [put `pvisor` on `PATH`](installation.md#shell-installer). Use Linux x86_64 with KVM or Apple Silicon macOS with Hypervisor.framework.

### 1. Prepare an image {#docker-image}

```bash
pvisor pull alpine:3.20
```

The host needs registry access and cache space. If the pull fails, check connectivity and free space before continuing. This is an ordinary OCI pull. For workers that start with empty caches, compare [on-demand loading from an Image Pack](../reference/shared-image-cache.md#publish-a-local-image).

### 2. Execute one command {#docker-run}

```bash
pvisor run --rm --network none alpine:3.20 echo hello
```

Expect `hello`. The guest runs offline. `--rm` removes the container after exit but leaves the image cached.

### 3. Keep it running and execute tools {#docker-exec}

Choose an unused name. Use the ID returned by `run -d` to target this container. Stay in the same terminal and run the commands within ten minutes, before `sleep` exits. If startup fails, stop and skip cleanup.

```bash
cid=$(pvisor run -d --name pvisor-demo --network none alpine:3.20 sleep 600) &&
test -n "$cid" &&
pvisor ps &&
pvisor exec "$cid" sh -c 'echo "inside the VM" > /tmp/result.txt' &&
pvisor exec "$cid" cat /tmp/result.txt
```

`ps` should list `pvisor-demo`. The second `exec` prints `inside the VM` because both commands use the same running container. The file lives in the guest, not in your host project.

### 4. Stop and clean up {#docker-cleanup}

```bash
test -n "$cid" &&
pvisor stop "$cid" &&
pvisor rm "$cid" &&
pvisor ps -a
```

The final list should no longer contain `pvisor-demo`. If it already stopped, skip `stop`. Removing its writable layer removes `/tmp/result.txt`. [Volumes and bind mounts](../reference/cli.md#container-commands) have different lifetimes.

| Problem | Next action |
| --- | --- |
| KVM or virtualization unavailable | Check [VM prerequisites](installation.md#docker-prerequisites), including nested virtualization on cloud VMs. |
| Image architecture mismatch | Use a native-architecture image; CPU emulation is not provided. |
| Name in use or `exec` cannot find the container | Check `pvisor ps -a` and the sleep deadline. Remove only containers you recognize. |

### Preview a local website {#preview-site}

This example needs `pvisor port`, which is missing from `0.4.0`. Check
`pvisor port --help` before starting. Use a fresh directory, an unused
`preview` name and curl 7.71 or newer.
Publish only on the host loopback interface. `run -d` returns an ID, not
proof that HTTP is ready. The first request can get an empty reply.

```bash
mkdir site && echo first > site/index.html &&
preview_id=$(pvisor run -d --name preview -p 127.0.0.1::8000 -v "$PWD/site:/site:ro" \
  python:3.12-slim python -u -m http.server 8000 --directory /site) &&
test -n "$preview_id" && printf '%s\n' "$preview_id"
```

If image preparation fails, check host DNS, proxy and TLS trust and retry
`pvisor pull python:3.12-slim` before starting again. No new container exists
at that point. Once you have an ID, check the response:

```bash
address=$(pvisor port "${preview_id:?}" 8000) &&
curl --noproxy '*' -fsS --retry 5 --retry-all-errors --retry-delay 1 --max-time 3 "http://$address/"
```

Expect `first`. If retries run out, inspect `pvisor ps -a` and `pvisor logs "$preview_id"`.
After success, change the host file without restarting the service:

```bash
echo second > site/index.html &&
curl --noproxy '*' -fsS --max-time 3 "http://${address:?}/"
```

After you see `second`, stop and remove only the container you started:

```bash
pvisor stop -t 2 "${preview_id:?}" && pvisor rm "$preview_id"
```

### Try `:stage` with Alpine on Linux {#docker-stage}

Use a [current CLI](installation.md#verify-installation) with `:stage`, `review --files` and `drop -i`. Already ran the homepage example? [Continue from the diff](#docker-stage-apply).
Otherwise, start in a fresh directory and confirm `edit` is unused with `pvisor ps -a`.
Run each block separately in an interactive terminal. Stop on errors or unexpected results.

A `:ro` bind prevents writes and `:rw` writes directly to the project. With `:stage` the tool sees both files immediately, but the project stays unchanged. Omit `--rm` to keep the proposals:

```bash
mkdir stage-demo && pvisor run --name edit --network none \
  -v ./stage-demo:/work:stage alpine:3.20 \
  sh -ec 'echo useful > /work/result.txt; echo temporary > /work/scratch.txt'
```

```bash
ls -A stage-demo
pvisor ps -a
pvisor review edit --diff
```

Expect no output from `ls` and two additions in the diff. `CHANGES` shows stage state, not a count. `staged` can be empty; `partial` means some changes were accepted. Never assume `unknown` means empty. For `recovery_required`, inspect `pvisor review edit --history`; do not discard or remove.

For a copy instead of writeback, use `pvisor export edit --path result.txt -o ./artifacts` with a new directory outside `stage-demo`. Check `artifacts/files/result.txt` before cleanup. If export fails, stop. Export leaves the proposals staged.

#### Apply one file and clean up {#docker-stage-apply}

Check that the `edit` container you just created has stopped, `stage-demo` is empty and the diff adds only `result.txt` and `scratch.txt`. If you ran the homepage example, do not recreate the container. Stop other writers before opening the picker:

```bash
pvisor apply edit --interactive --path result.txt
```

Press `d`. Press `y` only if the target is `stage-demo` and the only addition is `result.txt` containing `useful`. Otherwise press `q` and stop.

```bash
cat stage-demo/result.txt
pvisor review edit --files
```

Check for `useful` and a single pending file, `scratch.txt`. If either differs, stop and [inspect the batch](../guides/review-apply.md#handoff).

```bash
pvisor drop -i edit
```

Type `y` and press Enter only if you saw `useful` and only `scratch.txt` remains. Otherwise press Enter to cancel and stop. After successful discard:

```bash
pvisor rm edit && ls -A stage-demo
```

Only `result.txt` should remain. With multiple staged binds, [review each mount separately](../reference/cli.md#container-staged-binds). Continue to [cloud workers](#next-steps) or try a local script below.

## Review a local script's edits {#agent-style}

Use your local shell to create two candidate files and hand only the greeting back to the original directory. You are done when `hello.txt` is in the original directory and `scratch.txt` has been discarded. No model account, VM image, or running Daemon is needed. Run the steps in order in the same terminal and directory.

### Before you start {#before-you-start}

This demo requires Linux x86_64 with FUSE and user namespaces. Follow the [Host staging prerequisites](installation.md#local-prerequisites). On Apple Silicon macOS, use a [VM workspace](#macos-stage) instead.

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

`@host` stages workspace edits automatically. Its only network mode, `--network none`, blocks external IP traffic and disables Gateway routing. If the name is taken, choose a fresh name and use it throughout.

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

`@host` refuses to start if required controls cannot be installed. A plain Host task in `run --config FILE` writes directly to the original workspace by default.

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

## Next steps {#next-steps}

- [Run agent tools in a VM](infrastructure.md) and return results to an evaluator or CI worker.
- [Connect a coding agent](../guides/agents/index.md) and [handle conflicting edits](../guides/review-apply.md).
- [Run services together with experimental Compose](../reference/cli.md#compose) or [compare execution modes](../guides/executors/index.md) before exposing host tools.
