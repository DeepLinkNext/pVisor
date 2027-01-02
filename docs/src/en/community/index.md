# Community

pVisor is an Apache-2.0 open source project.

## Communication channels

| Purpose | Channel |
| --- | --- |
| Questions and use cases | [GitHub Discussions](https://github.com/DeepLinkNext/pVisor/discussions), in English or Chinese |
| Bugs, Docker compatibility, performance and requests | [Choose an issue form](https://github.com/DeepLinkNext/pVisor/issues/new/choose) |
| Security vulnerabilities | Keep details private; see the [disclosure policy](../security/disclosure.md) |
| Code contributions | GitHub Pull Requests; see [Contributing](contributing.md) |
| Present pVisor at a meetup or in an article | [Media kit and demo script](media-kit.md) |

## Start with a reproducible problem

Include the version or commit, operating system, executor, minimal command, and expected and actual results in a report. Remove credentials and private content before sharing a Run Bundle or logs. Discuss substantial interface or behavior changes in an issue first, covering options, compatibility effects, and acceptance criteria before implementation.

Keep a PR focused on one change: repair the implementation, add relevant regressions, and update the authoritative Chinese and English documentation together. Read READMEs along the modified path, prepare dependencies using [Development environment](development.md), then follow [Contributing](contributing.md) for formatting, lint, and relevant tests. State which checks you actually ran and which conditions remain unverified; do not report unexecuted scenarios as passing.

## Separate validation from approval

Unit and integration tests check implementation. Native Scrut specifications express product commitments as claims, violation examples and executable checks, beside their related regressions in `tests/spec/<feature>/`. You may draft cases, fix implementations and maintain fixture tests, but must not weaken existing claims, checks or `xfail` annotations to obtain PASS.

Human semantic review is separate from tests and PR merging. AI must not approve/revoke specifications or edit real `REVIEWED.toml` or `.approved/` snapshots. See [Testing and Scrut](testing.md) for the rules. Contributions are licensed under Apache-2.0.

## Discussion norms

Follow the [pVisor code of conduct](https://github.com/DeepLinkNext/pVisor/blob/main/CODE_OF_CONDUCT.md). Explain what you observed and how to test an alternative. Critique the change, not the contributor. For abusive content use GitHub's reporting tools. There is no dedicated private conduct inbox.

## Trying it out and sharing a case

No organization case is currently registered here with public authorization; organization names, logos, and production scale are published only after the user's confirmation. If you have tried pVisor, a useful case record includes the original workflow and the problem, the pVisor version, platform and executor, agent and model versions, key commands or configuration, how results were reviewed, and what actually changed after adoption. Attach task counts, machine specs, and measurement methods to performance numbers; failed executions and the configurations adjusted afterward are equally valuable. Confirm public authorization for names, quotes, and data before submitting, and replace private code and credentials with publicly reproducible material.
