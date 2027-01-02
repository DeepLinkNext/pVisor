---
template: home.html
title: A container runtime for the agent era.
tagline: Beyond Containers. Built for Agents.
summary: Run agent tools in a dedicated VM with your existing OCI image. Enable staging so the agent can try different fixes while you choose which edits to keep.
description: An agent-friendly sandbox and container runtime with Docker compatibility, VM isolation, and reviewable execution.
hide:
  - navigation
  - toc
---

## The image supplies the tools. The agent decides what to try. {#why-agents}

An order total is off by a cent. The failing test points to two possible fixes: change when the code rounds, or switch to decimal arithmetic. How can the agent try both in parallel without overwriting your work?

- **Compatibility** Run the tests in your existing Python image. pVisor supports [a subset of Docker commands](reference/cli.md#container-commands) without a Docker daemon.
- **Isolation** Give each fix an image container with [its own guest kernel](security/executor-boundaries.md). Set mounts and network access separately.
- **Control** Stage each fix in its own workspace. [Review both diffs](guides/review-apply.md) and choose files to apply. A writable bind writes through immediately.
- **Efficiency** Both fixes use the same tools. Read a [published Image Pack](benchmarks/lazy-image-startup.md) on demand or [share identical memory pages](benchmarks/vm-memory/index.md) across VMs.
