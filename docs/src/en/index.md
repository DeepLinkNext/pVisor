---
template: home.html
title: A container runtime optimized for agent workloads
description: Run image containers in separate Linux VMs, share memory across VMs and review staged file changes by container name.
hide:
  - navigation
  - toc
---
## A container runtime optimized for agent workloads

Run containers with familiar Docker CLI commands. On Linux, add `:stage` to a project mount, then use the container name to review edits and keep selected files.

- [Stronger isolation](security/executor-boundaries.md): Each image-based container has its own Linux kernel, keeping the agent's tools separate from host processes and other containers.
- [Lower memory use](benchmarks/vm-memory/index.md): With page sharing enabled, VMs running the same tools can use one copy of identical pages.
- [Faster tool startup](benchmarks/lazy-image-startup.md): Lazy images load content on demand, so an agent can start a tool before the whole image downloads.
