# 贡献指南

这里是完整版；仓库根目录的 [`CONTRIBUTING.md`](https://github.com/DeepLinkNext/pVisor/blob/main/CONTRIBUTING.md) 是它的英文摘要，两处修改需同步。

## 从哪里开始

- **提问**：使用[讨论区](https://github.com/DeepLinkNext/pVisor/discussions)。缺陷、Docker 兼容性、性能或新需求请[选择 Issue 表单](https://github.com/DeepLinkNext/pVisor/issues/new/choose)。安全问题不要公开提交，按[漏洞披露政策](../security/disclosure.md)处理。
- **较大的改动**：先开 issue 讨论设计，再写代码。
- **改进文档**：修正示例、补充常见问题或澄清行为；工程后续事项见仓库 `docs/README.md`，提交时同步中英文。

## 首次贡献 {#first-contribution}

先查找[入门任务](https://github.com/DeepLinkNext/pVisor/labels/good%20first%20issue)及相关 PR。如果没有合适的任务，可以指出难懂的步骤、补一个小型回归用例，或提交可复现的兼容性报告。较大的改动请先在 Issue 里说明方案；已有他人参与时先询问能否协作，中途离开时请留下进度说明。请遵守[行为准则](https://github.com/DeepLinkNext/pVisor/blob/main/CODE_OF_CONDUCT.md)。贡献内容按 [Apache-2.0](https://github.com/DeepLinkNext/pVisor/blob/main/LICENSE) 授权。

准备好 Node.js 22.19+ 后，在仓库根目录运行 `node --test tests/home_demo.test.mjs`。它验证首页模拟演示中的部分写回和冲突处理，无需 KVM 或模型账号。

修改站点时先[准备工具](development.md)，核对 `docs/src/en/` 和 `docs/src/zh/` 下对应的文章，然后记录翻译：

```bash
python3 scripts/docs/check_site.py --record-translations
mise run ci-docs
```

## 开发循环

```bash
mise run build            # debug 构建
mise run test             # 通过 cargo nextest 运行 Rust 测试，再运行 Python 测试
mise run test -- pvisor-core # 只运行一个包的 Rust 测试
mise run ci -- "fmt-rust --check" "fmt-py --check"        # 格式检查
mise run lint             # clippy 与 ruff
mise run docs-build       # 构建并检查文档站点
```

平台准备（Linux FUSE、KVM/HVF、OCI runtime）见[开发环境与工程说明](development.md)，测试分工见[测试与 Scrut](testing.md)。

## 语义规格的规则

产品承诺写成 Scrut 原生语义规格，位于 `tests/spec/<feature>/`；
用户章节和[场景附录](../reference/cases.md)链接唯一检查源码。测试通过不等于人工批准：

- 可以起草新用例、修复实现；
- 不得为了通过而削弱已有的声明、检查或 `xfail` 标注；
- 规格批准／撤销以及编辑 `REVIEWED.toml`、`.approved/` 快照只能由维护者人工完成；Scrut 的摘要审核替代策略仍待决定。

## 提交 PR

- 每个 PR 聚焦一件事，说明行为变化以及你如何验证；
- 运行 `mise run ci -- "fmt-rust --check" "fmt-py --check"`、`mise run lint` 和相关的 `mise run test`；
- 同步更新负责该行为的权威文档页，遵守 `docs/README.md` 的约定：每个主题只有一篇权威页面，其他页面一句话加链接。
