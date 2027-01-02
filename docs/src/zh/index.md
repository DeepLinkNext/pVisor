---
template: home.html
title: 面向 Agent 时代的容器运行时
tagline: Beyond Containers. Built for Agents.
summary: 用现有的 OCI 镜像在独立虚拟机里运行 Agent 的工具。启用暂存后，Agent 可以反复尝试，你来决定哪些改动写回项目。
description: 一款对 AI Agent 友好的沙箱与容器运行时，在兼容 Docker 工作流的基础上，提供虚拟机级隔离、可追溯的执行历史、可审阅的变更以及更高效的资源管理。
hide:
  - navigation
  - toc
---

## 镜像提供工具，Agent 决定下一步 {#why-agents}

订单总额差了一分钱。看到测试报错，Agent 可以调整舍入时机，也可以改用十进制计算。怎样让它并行尝试两种修复方案，又不覆盖你手上的代码？

- **兼容** 用项目现有的 Python 镜像跑测试。pVisor 支持[部分 Docker 命令](reference/cli.md#container-commands)，无需 Docker 守护进程。
- **隔离** 每种方案用一个镜像容器，各有[独立的客户机内核](security/executor-boundaries.md)。你可以分别限制挂载和网络访问。
- **可控** 为两个容器分别启用暂存。[审阅两份差异](guides/review-apply.md)后再选文件写回。普通可写挂载会直接修改项目。
- **高效** 两边用的是同一套工具。可以按需读取[已发布的 Image Pack](benchmarks/lazy-image-startup.md)，也可以让虚拟机[共享相同的内存页](benchmarks/vm-memory/index.md)。
