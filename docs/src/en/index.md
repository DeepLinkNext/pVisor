---
template: home.html
title: Containers for AI agents and cloud workloads
description: A lightweight container runtime for AI agents and cloud workloads, combining Docker simplicity with VM isolation.
hide:
  - navigation
  - toc
---
## A lightweight container runtime for AI agents and cloud workloads, combining Docker simplicity with VM isolation.

Start an OCI image with `run`. pVisor creates a VM for that container. Use `exec` to run tests inside it and `logs` to see what the main process printed. You don't need a Docker daemon.

- With a published Image Pack, a new worker can [fetch chunks as tools read them](benchmarks/lazy-image-startup.md) without waiting for a full pull.
- If several VMs load the same libraries, you can [share identical memory pages](benchmarks/vm-memory/index.md).
- On Linux, mount your project with `:stage`. After the agent runs its tests, [choose which edits to keep](start/first-run.md#docker-stage).
