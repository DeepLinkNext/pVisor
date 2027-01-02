# 社区

pVisor 是 Apache-2.0 开源项目。

## 沟通渠道

| 用途 | 渠道 |
| --- | --- |
| 提问和分享案例 | [GitHub Discussions](https://github.com/DeepLinkNext/pVisor/discussions)，中文、英文均可 |
| 缺陷、Docker 兼容性、性能和新需求 | [选择 Issue 表单](https://github.com/DeepLinkNext/pVisor/issues/new/choose) |
| 安全漏洞 | 请按[漏洞披露政策](../security/disclosure.md)私下报告 |
| 代码贡献 | GitHub Pull Request，见[贡献指南](contributing.md) |
| 写文章或做技术分享 | [宣传素材与演示脚本](media-kit.md) |

## 从一个可复现问题开始

报告问题时附上版本或提交、操作系统、执行器、最小命令以及预期与实际结果。分享 Run Bundle 或日志前移除凭据和私有内容。较大的接口或行为变更先用 issue 讨论方案、兼容影响和验收条件，再实现。

准备 PR 时只聚焦一件事：修复实现，补上相关回归，并同步中英文权威文档。先阅读修改路径上的 README，按[开发环境](development.md)准备所需依赖，再按[贡献指南](contributing.md)运行格式、lint 和相关测试。说明实际运行了哪些检查、哪些条件未验证，不把未运行的场景列为通过。

## 分开验证与批准

单元和集成测试检查实现；Scrut 规格把产品承诺写成声明、违反示例和可执行检查，源码与相关回归位于 `tests/spec/<feature>/`。可以起草新用例、修复实现和维护 fixture 测试，不得削弱已有 claims、checks 或 `xfail` 来获得 PASS。

人工语义审核独立于测试和 PR 合并。AI 不批准或撤销规格批准，不编辑真实 `REVIEWED.toml` 或 `.approved/` 快照；具体规则见[测试与 Scrut](testing.md)。贡献内容按 Apache-2.0 授权。

## 讨论约定

请遵守 [pVisor 行为准则](https://github.com/DeepLinkNext/pVisor/blob/main/CODE_OF_CONDUCT.md)。说清观察到的行为和替代方案的验证方法，讨论改动本身，不评价贡献者。遇到不当内容请使用 GitHub 的举报工具。项目暂未设专用的私密行为投诉邮箱。

## 试用与案例

当前没有在此登记、获得公开授权的组织案例；组织名称、logo 与生产规模需要使用者确认后再发布。如果你试用了 pVisor，一份有用的案例记录包括：原来的工作流与要解决的问题、pVisor 版本、平台与执行器、Agent 和模型版本、关键命令或配置、任务后的评审方式，以及采用之后实际改变了什么。性能数字请带上任务数量、机器与测量方法；失败案例和后来调整的配置同样有价值。提交前确认组织名、引用和数据得到公开授权，私有代码与凭据替换为可公开复现的内容。
