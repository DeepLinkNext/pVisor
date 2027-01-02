# pVisor launch kit · 维护者发布清单

Use this checklist for a **specific build**. A successful docs build does not update GitHub settings, publish a wheel or change a Homebrew tap.

For **pVisor 0.5.0**, use the [release copy, visuals, demo and handoff notes](releases/0.5.0/README.md). The general drafts below are not version announcements.

## One public identity

- **Name:** pVisor · **CLI:** `pvisor` · **Python distribution:** `pvisor-sandbox`
- **Tagline:** Beyond Containers. Built for Agents.
- **Release positioning:** A container runtime for the agent era. / 面向 Agent 时代的容器运行时。
- **GitHub About:** An agent-friendly sandbox and container runtime with Docker compatibility, VM isolation, and reviewable execution.
- **Website:** https://deeplinknext.github.io/pVisor/
- **Suggested topics:** `agent-sandbox`, `container-runtime`, `docker`, `oci`, `virtual-machine`, `kvm`, `copy-on-write`, `coding-agents`, `rust`. Retain relevant integration tags. Explain the supported Docker subset rather than suggesting full Engine compatibility.
- **Social preview:** upload [the English PNG](../docs/overrides/assets/logos/pvisor-social.png) under GitHub repository settings. [Preview both languages](social-preview.html) locally. The docs site uses localized cards automatically.
- **Public kit:** [English](../docs/src/en/community/media-kit.md) · [中文](../docs/src/zh/community/media-kit.md). Use the supplied artwork with its original proportions. Keep `PolicyVisor` only for historical references and search aliases.

## Before announcing

- [ ] Name a release owner and a person monitoring replies and private reports. Do not announce until the reporting route in [SECURITY.md](../SECURITY.md) works for a non-maintainer. Enable private vulnerability reporting in repository settings and check notifications.
- [ ] Confirm the approved README, [contribution guide](../CONTRIBUTING.md), [code of conduct](../CODE_OF_CONDUCT.md), issue forms and PR template are on the default branch. Check the issue chooser while signed in as a contributor. Have a maintainer review and sponsor [starter tasks](starter-tasks.md) before opening any.
- [ ] Check the deployed English and Chinese sites, social image URLs and demo on a phone and desktop. The GIF and browser demo are illustrations. Use the recording cues in the public kit for real footage.
- [ ] Pick **one** published version and installation path for the post. Compare the tag, release assets, `pvisor --version`, package metadata and published notes. Check PyPI trusted publisher settings and the actual tap version separately. Never advertise an unpublished package, stale nightly or untested fallback.
- [ ] On each advertised platform, have a new user run the published instructions without help. Record install source, build, host and observed output. Require `hello`, two pending files, one confirmed writeback, and just `result.txt` after cleanup. If a check fails, fix the path or remove the unsupported claim.
- [ ] A staged Agent demo also needs the exact delegation command. Never substitute `pvisor agent codex`: it writes directly. Do not market pre-apply verification, blanket rollback, production security certification or general speedups.

## Community post drafts

Adapt to the community and identify your connection to the project. Link the tested tag if giving commands. For forums requiring human-written submissions, write the post yourself.

**English · developer community**

> **pVisor — Beyond Containers. Built for Agents.**
>
> pVisor is a container runtime for the agent era. Keep your OCI images and run each image container in its own VM.
>
> A service can write to a persistent volume. An agent can explore in a staged workspace. On supported hosts, independent VMs can share identical memory pages until a write makes a private copy.
>
> [Try the browser simulation](https://deeplinknext.github.io/pVisor/#staged-task-demo). Which step would be hardest to fit into your workflow? [Share a reproducible example](https://github.com/DeepLinkNext/pVisor/discussions).

**中文 · 技术社区**

> **pVisor — Beyond Containers. Built for Agents.**
>
> pVisor 是面向 Agent 时代的容器运行时。沿用现有 OCI 镜像，让每个镜像容器在独立虚拟机中运行。
>
> 服务可以把数据写入持久卷，Agent 可以在暂存工作区里探索不同方案。在支持的宿主上，不同 VM 还可以共享内容相同的内存页，写入时再各自复制。
>
> [无需模型账号，先试试浏览器模拟演示](https://deeplinknext.github.io/pVisor/zh/#staged-task-demo)。你最想把哪个真实工作流接进来？欢迎在[讨论区](https://github.com/DeepLinkNext/pVisor/discussions)分享脱敏案例。

## Follow-up

Separate installation, compatibility, performance and design questions. For a new issue, acknowledge the concrete symptom, request only missing evidence and identify the next check. For a PR, mark blocking feedback separately from suggestions. Move security reports off public threads immediately.

Record the release and channel beside each observation. Compare day-one visitors, week-one completed walkthroughs and day-30 repeat use or second contributions. Count actual user feedback separately from CI traffic and stars. Do not collect project contents or prompts.
