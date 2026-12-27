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

# Run a container and review an agent task {#local-workflow}

Choose what to verify first. The examples are independent and neither needs a model account.

- [Review staged edits offline](#agent-style): create two files with your local shell, review both, and write only one back to your project.
- [Container commands](#docker-style): pull an image, start a separate VM, execute commands, then stop and remove the container.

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

## Agent tasks {#agent-style}

Use your local shell to create two candidate files and hand only the greeting back to the original directory. You are done when `hello.txt` is in the original directory and `scratch.txt` has been discarded. No model account, VM image, or running Daemon is needed. Run the steps in order in the same terminal and directory.

### Before you start {#before-you-start}

This demo requires Linux x86_64 with FUSE and user namespaces. Follow the [Host staging prerequisites](installation.md#local-prerequisites). On Apple Silicon macOS, use a [VM workspace](../guides/executors/vm.md) instead.

If you installed the CLI with pip, activate the virtual environment you used. With the dedicated environment in the installation guide, run:

```bash
source ~/.venvs/pvisor/bin/activate
pvisor --version
```

You should see a version number. Skip `source` for Homebrew or native packages. If the command is missing, follow the [installation checks](installation.md#verify-installation) before continuing.

<a id="prepare-demo"></a>

### 1. Create a demo directory {#prepare-workspace}

Open a terminal where you want to keep the demo files and create an empty directory:

```bash
mkdir pvisor-demo
cd pvisor-demo
pwd
```

Run the remaining commands here. If the directory exists, choose a new name so files from an earlier run do not affect the result. You do not need to clone pVisor or initialize Git.

### 2. Create files in a staged workspace {#run-and-stage}

Run this command:

```bash
pvisor run --name edit-demo --network none @host sh -c '
  echo "Hello from pVisor" > hello.txt
  echo "Temporary notes" > scratch.txt
'
```

`edit-demo` names the container. `@host` uses the Linux host kernel and local tools, staging workspace changes automatically without a VM. `--network none` denies egress and disables Gateway capture. If the name is taken, choose a fresh name and use it throughout. If your release predates `@host`, [update the CLI](installation.md#install-cli) first.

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

Find the stopped container and review its changes by name:

```bash
pvisor ps -a
pvisor review edit-demo --diff
```

`ps -a` should list `edit-demo` as exited. `review` should list two additions, `hello.txt` and `scratch.txt`, containing `Hello from pVisor` and `Temporary notes`. IDs, paths, and timestamps vary between runs.

You can also read a staged file in a read-only view:

```bash
pvisor inspect --files edit-demo -- cat hello.txt
```

Expect `Hello from pVisor`. In the original directory, `cat hello.txt` should still report a missing file.

Stop other writers. In Bash, run the next line and paste **only the ID**
following `--reviewed` in the `apply` suggestion from the diff you just checked.
If there is no ID, stop and [check the stage](../reference/cli.md#apply-results).

```bash
read -r -p 'Review ID: ' REVIEW_ID
```

Preview the selection with that same ID:

```bash
pvisor apply edit-demo --reviewed "${REVIEW_ID:?}" --path hello.txt --dry-run --diff
```

The preview should contain only `hello.txt` and leave both files staged.
If the ID is rejected, review again and check the new diff. Do not remove
`--reviewed` or fetch a new ID without inspecting the changes.

### 4. Apply one file {#apply-changes}

Only after a successful preview, check the target directory and accept the greeting:

```bash
pvisor apply edit-demo --reviewed "${REVIEW_ID:?}" --path hello.txt
```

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
This batch invalidates the first review ID.

### 5. Discard the remaining change {#discard-changes}

Review the remaining changes:

```bash
pvisor review edit-demo --diff
```

`drop` discards **all** remaining changes in this stage. Continue only if
`scratch.txt` is the only change left and you do not want it:

```bash
pvisor drop edit-demo && pvisor rm edit-demo
cat hello.txt
test ! -e scratch.txt && echo 'scratch.txt: absent'
```

Expect the same two lines again. `drop` discards pending changes and `rm` releases the container name. Both leave the accepted `hello.txt` in place.

### What happened? {#what-happened}

| Operation | Staged files | Files in the original directory |
| --- | --- | --- |
| `run @host` completes | Both files are candidates | Neither file exists |
| `apply --path hello.txt` completes | Temporary notes still await a decision | Only `hello.txt` |
| `drop` completes | Remaining candidates discarded | Still only `hello.txt` |

File staging controls acceptance of file changes. `drop` does not undo accepted files or external API calls. Network and read restrictions depend on the executor and installed controls; see [security boundaries](../security/index.md).

### Troubleshooting {#troubleshooting}

| Symptom | Check and next action |
| --- | --- |
| `pvisor: command not found` | Activate the installation environment or put the native package's `bin` on `PATH`; see [installation checks](installation.md#verify-installation). |
| FUSE or mount failure | Check the Linux device and mount helper under [platform setup](installation.md#local-prerequisites). |
| `setgroups`, `uid_map`, or user namespace permission error | Check system user namespace and AppArmor policies; see the [Host executor](../guides/executors/host.md). |
| Container name collides with a local path | Use `pvisor ps -a --no-trunc` to find the [full container ID](../reference/sessions.md) and use it instead of the name. |
| `apply` refuses to run | Check that the container stopped, then inspect conflicts or incomplete records; see [review and apply](../guides/review-apply.md). |

`@host` refuses to start if required controls cannot be installed. Do not substitute plain `spawn`: it writes directly to the original workspace on the host by default.

## Next steps {#next-steps}

After the offline demo, [connect the agent or script you already use](../guides/agents/index.md). Try one small task in your own project: review the diff, then apply the files you want or discard the stage. Use the [review and apply guide](../guides/review-apply.md) if you need to handle conflicts.

If you started with an image container, try the [VM tool execution example](infrastructure.md) to collect structured results in a caller script. Look up flags, container selection, and storage rules in the [CLI reference](../reference/cli.md).
