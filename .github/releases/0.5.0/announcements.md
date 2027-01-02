# pVisor 0.5.0 · 社区发布文案

以下均为**正式发布后的备用稿**。每段引用可独立复制。使用已公开的版本链接，配同语言的 π 矩阵封面或 40 秒发布短片。论坛若要求作者原创，请由维护者亲自撰写。

## GitHub Discussions · English

> **pVisor 0.5.0 — A container runtime for the agent era**
>
> Containers changed how we ship software. Agents are changing how we build it.
>
> We can package a toolchain in an image before a job starts. We often won’t know the next command an agent will run until it sees the result of the last one. What should the runtime keep private between attempts? What can it share? What should survive when the container exits?
>
> We built pVisor around those questions. Keep your OCI images and familiar Docker commands. Each image container gets its own VM. Give a service a persistent volume, or an agent a staged workspace where it can try a change without writing directly to your checkout. Workers can fetch published Image Packs on demand. On supported hosts, VMs can also share identical memory pages until a write makes a private copy.
>
> **In 0.5.0**, you can check a Dockerfile or experimental Compose workload before launch, delegate commands from Codex to an offline VM, and inspect the history of staged writes. Linux x86_64 users can also try the experimental Rust guest kernel on eligible workloads.
>
> Start with `pvisor onboard --demo` without a model account. Then try [a container workflow you already use](https://deeplinknext.github.io/pVisor/start/first-run/). We support a subset of the Docker CLI, not the Engine API. If your workflow behaves differently, tell us the first command where it diverged.
>
> **Beyond Containers. Built for Agents.**
>
> [Get pVisor 0.5.0](https://github.com/DeepLinkNext/pVisor/releases/tag/v0.5.0) · [Upgrading from 0.4.0](https://deeplinknext.github.io/pVisor/community/changelog/#v050-upgrade)

## V2EX / 中文技术社区

> **pVisor 0.5.0：面向 Agent 时代的容器运行时**
>
> 容器改变了软件的交付方式。今天，Agent 正在改变软件的开发方式。
>
> 我们可以提前把整套工具链打包进镜像，却往往要等上一步的结果出来，才知道 Agent 下一步会运行什么。多个 Agent 同时探索时，哪些状态必须彼此隔离？哪些资源可以共享？容器退出后，哪些结果值得保留？
>
> 这些问题决定了 pVisor 的设计。你仍然可以用熟悉的容器命令运行已有的 OCI 镜像，每个镜像容器都有独立的虚拟机。服务可以把数据写入持久卷，Agent 则可以在暂存工作区里反复试验，不直接改动原项目。新节点能按需读取已发布的 Image Pack。在支持的宿主上，还可以让不同 VM 共享内容相同的内存页，写入时再各自复制。
>
> **在 0.5.0 中**，你可以在启动前检查 Dockerfile 和实验性 Compose 工作负载，把 Codex 的命令委派给离线 VM，并按批次核对暂存改动的写回历史。Linux x86_64 上符合条件的工作负载还可以使用实验性的 Rust 客户机内核。
>
> 安装后先运行 `pvisor onboard --demo`，无需模型账号。然后试试[你平时用的容器工作流](https://deeplinknext.github.io/pVisor/zh/start/first-run/)。pVisor 支持部分 Docker CLI，不提供 Docker Engine API。如果遇到兼容问题，欢迎告诉我们从哪条命令开始出现差异。
>
> **Beyond Containers. Built for Agents.**
>
> [0.5.0 下载](https://github.com/DeepLinkNext/pVisor/releases/tag/v0.5.0) · [升级注意事项](https://deeplinknext.github.io/pVisor/zh/community/changelog/#v050-upgrade) · [项目仓库](https://github.com/DeepLinkNext/pVisor)

## Short post · X / Bluesky

> pVisor 0.5.0 — A container runtime for the agent era.
>
> Keep your OCI images. Give each container its own VM. Let agents explore in staged workspaces.
>
> Beyond Containers. Built for Agents.
>
> https://github.com/DeepLinkNext/pVisor/releases/tag/v0.5.0

## 微信 / 即刻 / 技术群

> pVisor 0.5.0 发布了：面向 Agent 时代的容器运行时。
>
> 沿用现有 OCI 镜像，每个镜像容器独享一台虚拟机。让 Agent 在暂存工作区里探索不同方案，审阅后再决定哪些改动进入项目。
>
> https://github.com/DeepLinkNext/pVisor/releases/tag/v0.5.0

## Newsletter / 社区周刊

> **pVisor 0.5.0** — An open-source container runtime for the agent era. pVisor combines OCI images, a VM per image container and optional staged workspaces. This release adds Compose preflight checks, Codex delegation and writeback history. [Release notes](https://deeplinknext.github.io/pVisor/community/changelog/#v050)

> **pVisor 0.5.0**：面向 Agent 时代的开源容器运行时。沿用现有 OCI 镜像，每个镜像容器都在独立虚拟机中运行，可按需启用暂存工作区。本版新增 Compose 预检、Codex 委派和写回历史。[中文发布说明](https://deeplinknext.github.io/pVisor/zh/community/changelog/#v050)

## 维护者首条回复 · FAQ

**Does this replace Docker Engine? / 可以直接替换 Docker Engine 吗？**

There is a Docker CLI subset and experimental Compose support, but no Engine socket. Check the flags your workflow needs. / 支持部分 Docker CLI 和实验性 Compose，不提供 Engine Socket。迁移前请核对实际使用的参数。

**Is every write staged? / 所有写入都要审批吗？**

No. Use a Linux `:stage` bind or a staged VM workspace. A normal `:rw` bind writes directly. / 不是。Linux 可以显式使用 `:stage` 挂载，也可以选择暂存 VM 工作区。普通 `:rw` 挂载直接写入。

**Which Codex command should I use? / 哪条 Codex 命令能先审阅？**

Use `pvisor agent delegate codex` for staged delegation. Native `pvisor agent codex` writes through. / 要先审阅请选择委派模式。不要把原生模式当作暂存模式的替代品。

**Does apply prove that my selection passed? / 写回是否意味着所选组合已通过测试？**

No. Check the files actually written. Interactive Codex delegation offers a fresh VM for post-write checks. / 不代表。应复测实际写入项目的文件。交互式 Codex 委派可以在写回后用新 VM 复测。
