# pVisor 0.5.0 · 发布材料交接

**状态：待发布。** 这里是文案和素材，不会触发任何发布动作。以下正文按 0.5.0 已公开后的场景撰写；版本 URL 需等标签和站点上线才可供用户访问。

- **英文标题**：pVisor 0.5.0 — A container runtime for the agent era
- **中文标题**：pVisor 0.5.0：面向 Agent 时代的容器运行时
- **品牌语**：Beyond Containers. Built for Agents.

本次发布讲容器运行时如何适应 Agent 的工作方式。面向智能体计算的执行基础设施是长期愿景，不作为 0.5.0 的交付承诺。发布封面和短片使用 **The π Field · 计算矩阵**。蓝色单元构成 π，数量和排列不表示实测并发度或调度拓扑。

## 按用途取用

| 需要什么 | 文件 | 使用说明 |
| --- | --- | --- |
| GitHub Release | [英文正文](github-release.md) · [中文正文](github-release.zh-CN.md) | 选择一种语言作为正文，另一种用文首链接。若已有自动生成的说明，保留制品和源码信息，避免重复安装段落。 |
| 技术社区与短消息 | [社区稿、短帖、周刊和 FAQ](announcements.md) | 包含英文 Discussions、中文技术社区、X / Bluesky、微信和周刊版本。只复制对应段落。 |
| 发布封面 | [English PNG](pvisor-0.5.0-en.png) · [中文 PNG](pvisor-0.5.0-zh.png) | 1280 × 630。替代文字：pVisor 0.5.0，面向 Agent 时代的容器运行时。蓝色计算单元在白色矩阵上组成 π。 |
| 发布短片 | [English MP4](pvisor-0.5.0-en.mp4) · [中文 MP4](pvisor-0.5.0-zh.mp4) | 40 秒，1280 × 720，H.264，无声，画面自带文案。用于开场或独立分享。 |
| 长期分享图 | [English PNG](../../../docs/overrides/assets/logos/pvisor-social.png) · [中文 PNG](../../../docs/overrides/assets/logos/pvisor-social-zh.png) | 无版本号。仓库 Social Preview 用英文版。 |
| 循环动图 | [English GIF](../../../docs/overrides/assets/logos/pvisor-review.gif) · [中文 GIF](../../../docs/overrides/assets/logos/pvisor-review-zh.gif) | 11 秒，无版本号。平台不支持动画时用静态分享图。 |
| 技术演示 | [双语旁白、命令和分镜](demo.md) | 单独录制，展示 Codex 委派和暂存工作区。无需模型账号的练习见附录。 |
| 版本历史 | [仓库摘要](../../../CHANGELOG.md) · [English](../../../docs/src/en/community/changelog.md) · [中文](../../../docs/src/zh/community/changelog.md) | 当前为待发布状态。正式发布时更新本版状态行，保留 `v050` 等锚点。 |

**短片分镜**：0–10 秒从软件交付转到 Agent 开发；10–30 秒依次展示 OCI 镜像、每个镜像容器独立的 VM、暂存审阅、Image Pack 按需读取；30–40 秒矩阵汇成 π，定格版本、定位和品牌语。MP4、GIF 都是品牌动画；`onboard --demo` 是本地环境自检，官网并行演示是浏览器模拟。

## 按渠道选用安装段落

GitHub 正文默认从发行页下载原生归档，不依赖 PyPI 或 Homebrew。**仅在确认 PyPI 已提供 0.5.0 后**，可加下面这段。给升级用户时请把迁移提醒放在安装命令前。

> In a Python 3.10+ virtual environment on Linux x86_64/KVM or Apple Silicon macOS, install the pinned CLI. The host needs Docker Hub for the first Alpine pull.
>
> 在支持 KVM 的 Linux x86_64 或 Apple Silicon Mac 上，使用 Python 3.10+ 虚拟环境安装指定版本。首次拉取 Alpine 时宿主需要访问 Docker Hub。

```bash
python -m pip install 'pvisor-sandbox==0.5.0'
pvisor --version
pvisor doctor --check-vm && pvisor onboard --demo
```

## 稿件依据与取舍（内部核对，不随正文发布）

对比 `v0.4.0` 与 `main` 上的 `832464cd3`。以用户可感知的变化为主，优先列出升级时需要改动脚本、权限或存储的部分。最终以维护者选定的发行提交为准。

| 主题 | 源码提交或依据 |
| --- | --- |
| 裸命令、Host 模式、命令迁移、移除原生 OCI 任务 | `73b19eeb1`、`b91f4263d`、`dda29a399`、`702b854ac` |
| 写回审批、批次历史、上手演示、Codex 分流 | `d89cc4dc8`、`32680e877`、`d69fde994` |
| 构建、Compose 检查、前台服务、文件密钥、日志 | `0628dfbfe`、`668af3c0d`、`3450fd181`、`28e2e4938`、`57fa6a3c9` |
| 内核、工作区 WAL、镜像池与内存共享 | `8204fff73`、`b40ee12cc`、`07f7b4170`、`2c9b27fc9` |
| Daemon、Session、记录及 Gateway 迁移 | `33486c22e`、`84ae48307`、`ae899788d`、`e799b66d4`、`702b854ac` |

未将开发分支上尚未提交的修复、内部 CI 重构、测试数量或历史跑分写成版本承诺。没有把暂存挂载本身说成首次提供，也没有宣称完整 Docker Engine API、自动写回前验证、通用回滚或完全隔离外部副作用。

## 交付时核对

- 核对最终构建中的 `--version`、`doctor --check-vm` 和 `onboard --demo`。在宣传覆盖的平台上实走相应教程。若要展示 Codex，核对 `pvisor agent delegate codex --help`，不能用直写模式代替。
- 确认 `v0.5.0` 下载、版本对比、双语发布说明及示例链接已公开可用。检查平台、命令、兼容边界是否与最终构建一致。未验证的渠道不写入对外文案。
- 在仓库根目录依次运行 `python3 docs/overrides/assets/logos/generate.py` 和 `python3 .github/releases/0.5.0/render.py`，分别生成长期素材和版本素材。需要[原始标志与字体](../../../docs/overrides/assets/logos/README.md)、Pillow 和带 `libx264` 的 FFmpeg。
