---
template: home.html
title: 面向 Agent 工作负载优化的容器运行时
description: 用独立 Linux VM 运行镜像容器，跨 VM 共享内存页，按容器名审查暂存的文件改动。
hide:
  - navigation
  - toc
---
## 面向 Agent 工作负载优化的容器运行时

用熟悉的 Docker CLI 命令运行容器。在 Linux 上，给项目挂载加上 `:stage`，就能按容器名审查改动，只写回选中的文件。

- [更好的隔离性](security/executor-boundaries.md)：每个从镜像启动的容器使用独立的 Linux 内核，减少 Agent 运行工具时对宿主和其他任务的影响。
- [更节约资源](benchmarks/vm-memory/index.md)：启用内存页共享后，多个 Agent 使用同一套工具时，宿主不必为相同的页保留多份副本。
- [提速智能体应用](benchmarks/lazy-image-startup.md)：惰性镜像按需加载内容，Agent 不必等整个镜像下载完就能开始运行工具。
