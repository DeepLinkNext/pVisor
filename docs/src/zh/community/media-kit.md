# pVisor 宣传素材

**Beyond Containers. Built for Agents.**

一款对 AI Agent 友好的沙箱与容器运行时，在兼容 Docker 工作流的基础上，提供虚拟机级隔离、可追溯的执行历史、可审阅的变更以及更高效的资源管理。

## pVisor 0.5.0 发布预览 {#v050-film}

<video class="pv-release-film" controls playsinline preload="none" poster="../assets/pvisor-0.5.0.webp" src="assets/pvisor-0.5.0.mp4" aria-label="计算矩阵 — pVisor 0.5.0 无声发布短片"></video>

[观看短片（MP4，40 秒）](assets/pvisor-0.5.0.mp4) · [发布说明与升级指南](changelog.md#v050)

**《计算矩阵》**是一支无声动画。容器改变了软件的交付方式，Agent 正在改变软件的开发方式。矩阵的变化展示了四项设计选择：沿用 OCI 镜像、为每个镜像容器提供独立虚拟机、审阅暂存改动后再写回，以及按需读取已发布的 Image Pack。

## 分享项目 {#copy}

**社交平台短文案**

> pVisor 是面向 Agent 时代的容器运行时。沿用现有 OCI 镜像，让每个镜像容器在独立虚拟机中运行，给 Agent 一个可以自由探索的暂存工作区。[了解工作原理](https://deeplinknext.github.io/pVisor/zh/why/)。

**技术文章或线下分享简介**

> 镜像打包工具链，Agent 决定下一步运行什么。pVisor 让你沿用熟悉的容器工作流，每个镜像容器独享一台虚拟机。服务数据可以写入持久卷，需要审阅的改动则可以留在暂存工作区。计算节点能按需读取已发布的 Image Pack。在支持的宿主上，还可以让不同 VM 共享内容相同的内存页。

产品名写作 `pVisor`，命令为 `pvisor`，[Python 发行包](https://pypi.org/project/pvisor-sandbox/)为 `pvisor-sandbox`。请附上[项目仓库](https://github.com/DeepLinkNext/pVisor)及实际使用的[发行版本](https://github.com/DeepLinkNext/pVisor/releases)。四个支柱是**兼容、隔离、可控、高效**。

## 图片与动图 {#artwork}

![pVisor：面向 Agent 时代的容器运行时。蓝色计算单元组成 π。](../assets/logos/pvisor-social-zh.png)

- [中文分享图，1280 × 630 PNG](../assets/logos/pvisor-social-zh.png) · [英文分享图](../assets/logos/pvisor-social.png)
- [完整标志](../assets/logos/pvisor-logo.png) · [方形图标](../assets/logos/pvisor-icon.png)
- [11 秒中文 π 矩阵动图](../assets/logos/pvisor-review-zh.gif) · [英文动图](../assets/logos/pvisor-review.gif)

保留标志的原始颜色、比例和字形。静态预览请用 PNG。GIF 建议替代文字：“蓝色计算单元从白色矩阵中升起，组成 pVisor 的 π 标志。”这是品牌动画，单元数量不代表实测容量。

## 单独录制 30 秒技术演示 {#walkthrough}

使用 [Codex 委派指南](../guides/agents/codex.md#codex-vm)中的临时 Python 项目。先检查 `pvisor agent delegate codex --help` 并展示实际版本。需要可启动的虚拟机、Git、Python 3、Node.js 22.19+、已登录的宿主 Codex 和模型额度。只有委派的命令在离线 VM 中运行。下表是剪辑节奏，不代表实测耗时。

| 时间 | 画面 | 旁白 |
| --- | --- | --- |
| 0–5 秒 | 在宿主运行 `python3 -B -m unittest checks`。 | “程序输出 95s，测试期望的是 1m 35s。” |
| 5–14 秒 | 用 `pvisor agent delegate codex` 委派修复和测试。 | “Codex 可以在暂存工作区里修改代码、运行测试。” |
| 14–21 秒 | 写回前，在宿主重跑测试，与 VM 中的结果并排展示。 | “虚拟机里测试通过了，原项目里仍然能复现错误。” |
| 21–30 秒 | 审阅差异，确认目标，写回 `duration.py` 并在宿主复测。 | “我审阅补丁，确认写回，再对更新后的项目跑一次测试。” |

结果异常或 `checks.py` 被改动时请停止操作。画面中不要出现凭据、敏感路径或真实客户数据。没有模型账号时，可改用 [Linux 暂存挂载](../start/first-run.md#docker-stage)或 [Apple Silicon VM 工作区](../start/first-run.md#macos-stage)演示暂存。

## 说明适用范围 {#scope}

请说明[支持的 Docker CLI 与 Compose 子集](../reference/cli.md#container-commands)，pVisor 不提供 Docker Engine API。暂存不能撤销[外部操作](../security/index.md#boundaries)。引用性能数据请附上[工作负载、机器配置、对照组与代价](../benchmarks/index.md)。请区分[设计提案](roadmap.md#versioned-execution)和已在指定版本上验证的能力。
