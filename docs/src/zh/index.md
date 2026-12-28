---
template: home.html
title: AI Agent 与云工作负载的容器运行时
description: 面向 AI Agent 和云工作负载的轻量级容器运行时，兼具 Docker 的易用性与虚拟机的隔离能力。
hide:
  - navigation
  - toc
---
## 面向 AI Agent 和云工作负载的轻量级容器运行时，兼具 Docker 的易用性与虚拟机的隔离能力。

用 `run` 启动 OCI 镜像，pVisor 会为容器创建一台独立的虚拟机。用 `exec` 在里面跑测试，用 `logs` 查看主进程的输出。无需 Docker 守护进程。

- 镜像已发布为 Image Pack？新节点可以[按需下载镜像数据](benchmarks/lazy-image-startup.md)，不用等整个镜像拉完。
- 多台虚拟机加载同一套库时，可以[共享相同的内存页](benchmarks/vm-memory/index.md)。
- 在 Linux 上用 `:stage` 挂载项目。等 Agent 跑完测试，再[挑选要写回的改动](start/first-run.md#docker-stage)。
