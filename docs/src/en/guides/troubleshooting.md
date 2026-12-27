# Troubleshoot a Run

For an image container, check whether it started and what the main process reported. Replace `worker` with the container name or ID:

```bash
pvisor ps -a
pvisor logs worker
pvisor inspect worker
```

If no container was created, check [VM support](../start/installation.md#docker-prerequisites) and image access first. `--rm` removes a container after exit; omit it when you need to investigate. For [staged mounts](../reference/cli.md#container-staged-binds), use `pvisor review worker --files` after exit. A successful container exit does not mean the files were written back.

For a native task, inspect its Run Bundle to check requested boundaries, installed mechanisms and warnings before deciding whether to change options and retry.

## Do three read-only checks first

Run these in the project directory where the command started. If you used an explicit stage, replace `last` with that path. [Finding containers and tasks](../reference/sessions.md) explains how to find the task again:

```bash
pvisor status last
pvisor inspect --files last -- git status --short
pvisor status --review last
```

`status` tells you whether the Run is still running or has stopped. `inspect --files` runs a command in the read-only Run view, which separates staged changes from changes in the real project. `status --review` shows the persisted Run Bundle and Evidence to help you decide before you apply or drop.

## The agent changed the project directly

First check whether the launch command used staging:

```bash
pvisor spawn --stage ../stage-task-001 -- AGENT_COMMAND
```

By default, the host executor sees the host filesystem. Without `--stage`, edits go straight into the project. You can't pick which files to apply afterward. Use `--filesystem sandbox` to restrict file access and `--stage` to review edits before writing them back. If staging was already on, check the recorded stage path and executor warnings before you retry.

## A requested capability was not enforced

Command-line options tell you what you requested. Check the [capability records](../concepts/capabilities-and-evidence.md) in the Run Bundle to see which controls the executor installed. For example, a program can bypass a cooperative network proxy by opening a direct connection.

## The stage is empty or has the wrong files

First check the command's working directory and the stage path:

```bash
pvisor inspect --files last -- pwd
pvisor inspect --files last -- git status --short
```

The agent modifies the Run-owned view. Writes outside that view may be recorded as an external Effect or may be something the executor cannot provide. Keep the stage outside the project directory, identify the task by an explicit stage path, and do not compare the generated Run directory with the project root by filename alone.

## Capture output is missing

A run can have a complete execution record without any model traffic logs. Check that the task finished and you can read the Run Bundle. Then check whether you enabled capture and where `--record-destination` points.

If the target directory is empty, check proxy or base-URL configuration using the [model traffic capture steps](capture.md), then start a new task. Use the Run Bundle to inspect execution results; with capture enabled, model requests and responses are recorded in the Gateway Journal in the capture directory.

## Before filing an issue

Provide the pVisor version, operating system, executor, the full command, and the relevant `status` and `status --review` output, with credentials and private workspace contents removed. The most helpful report says which capability was requested, which mechanism the Bundle recorded, and where the actual result differed.
