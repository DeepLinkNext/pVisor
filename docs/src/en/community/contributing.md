# Contributing

This is the full guide. The repository-root [`CONTRIBUTING.md`](https://github.com/DeepLinkNext/pVisor/blob/main/CONTRIBUTING.md) is its English summary; keep changes synchronized.

## Where to start

- **Ask a question** in [Discussions](https://github.com/DeepLinkNext/pVisor/discussions) or [choose an issue form](https://github.com/DeepLinkNext/pVisor/issues/new/choose) for bugs, Docker compatibility, performance or feature requests. Do not report security issues publicly; follow the [disclosure policy](../security/disclosure.md).
- **Discuss substantial changes** in an issue before implementation.
- **Improve documentation:** correct examples, add common questions, or clarify behavior. Engineering follow-ups live in `docs/README.md`; update both languages together.

## First contribution {#first-contribution}

Check [starter issues](https://github.com/DeepLinkNext/pVisor/labels/good%20first%20issue) and related PRs. If none fit, propose a confusing instruction to fix, a small regression case or a reproducible compatibility report. Share your approach in the issue before a larger change. Ask to collaborate on active work and leave a handoff note if you need to stop. Follow the [code of conduct](https://github.com/DeepLinkNext/pVisor/blob/main/CODE_OF_CONDUCT.md). Contributions are licensed under [Apache-2.0](https://github.com/DeepLinkNext/pVisor/blob/main/LICENSE).

With Node.js 22.19+ in a checkout, run `node --test tests/home_demo.test.mjs` at the root. It checks the homepage simulation, including partial apply and conflicts, without KVM or a model account.

For site changes, [prepare the tools](development.md) and review the matching articles under `docs/src/en/` and `docs/src/zh/` before recording translations:

```bash
python3 scripts/docs/check_site.py --record-translations
mise run ci-docs
```

## Development loop

```bash
mise run build            # debug 构建
mise run test             # 通过 cargo nextest 运行 Rust 测试，再运行 Python 测试
mise run test -- pvisor-core # 只运行一个包的 Rust 测试
mise run ci -- "fmt-rust --check" "fmt-py --check"        # 格式检查
mise run lint             # clippy 与 ruff
mise run docs-build       # 构建并检查文档站点
```

See [Development environment and engineering](development.md) for Linux FUSE, KVM/HVF and OCI runtime preparation, and [Testing and Scrut](testing.md) for test responsibilities.

## Semantic specification rules

Product promises are native Scrut semantic specifications in `tests/spec/<feature>/`.
User chapters and the [scenario appendix](../reference/cases.md) link to the single check source.
Passing tests is separate from human approval:

- You may draft new cases and repair implementations;
- Never weaken existing claims, checks or `xfail` annotations to obtain a pass;
- Specification approval/revocation and edits to `REVIEWED.toml`/`.approved/` snapshots are human-only maintainer operations; Scrut's replacement digest-review policy remains pending.

## Submit a PR

- Focus each PR on one change; explain behavior and validation;
- Run `mise run ci -- "fmt-rust --check" "fmt-py --check"`, `mise run lint` and relevant `mise run test` checks;
- Update the authoritative page for the behavior, following `docs/README.md`: one authoritative article per subject, with concise links elsewhere.
