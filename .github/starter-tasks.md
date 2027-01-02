# Starter task drafts

These are proposals, not assigned issues. Before posting, reproduce the gap on the current branch, search for existing work, agree on scope and name a willing reviewer. Use `good first issue` only if that person can help. Otherwise use `help wanted`. Publish a few at a time. Do not post security reports, proprietary fixtures or credentials.

Include the chosen row, the check below and the reviewer's GitHub handle in the issue. Ask contributors to comment before they start and to leave their findings if they stop. Check in before reopening an inactive claim.

| Draft title / skills | Starting point and expected change | Acceptance |
| --- | --- | --- |
| Explain why a CLI flag is missing · bilingual Markdown | In `docs/src/{en,zh}/guides/troubleshooting.md`, add a symptom-first path from unrecognized option to `command -v pvisor`, version and command help. | **Docs**. Use an actual version pair; never recommend removing a safety option. |
| Show how to report an install failure · writing | In `SUPPORT.md`, add a short anonymized sample for a wheel/platform mismatch. | **Forms**. A reader can identify source, Python, OS, architecture, and first error without seeing a home path. |
| Clarify review vs export · bilingual Markdown | Add a worked choice to `docs/src/{en,zh}/guides/review-apply.md` for a user who wants a copy without accepting changes. | **Docs**. Link the CLI contract, distinguish artifact and project, and show what remains pending. |
| Explain conflicting edits after a fork · bilingual Markdown | Use `docs/src/{en,zh}/guides/parallel-agents.md` to show why a second proposal needs a new review after the first writeback. | **Docs**. Name each workspace; don't imply automatic merging. |
| Test repeated timeline seeks · JavaScript | In `tests/home_demo.test.mjs`, seek backwards and forwards across acceptance and compare the final project and pending files with uninterrupted playback. | **Demo**. Assert files, not UI labels or snapshots of markup. |
| Check bilingual proposal states · JavaScript | Exercise the same stop and fork sequence in both locales in `tests/home_demo.test.mjs`. | **Demo**. Compare state and lineage without requiring translated labels to match. |
| Document a safe bug reproduction · GitHub forms | Add an example minimal command and expected result to `.github/ISSUE_TEMPLATE/01-bug.yml` hints. | **Forms**. Use a disposable directory and no credentials. Check both narrow and wide previews. |
| Improve a Compose report · YAML | In `.github/ISSUE_TEMPLATE/02-compatibility.yml`, provide a short minimal Compose example with a public image and no host secrets. | **Forms**. Keep the form usable for a CLI-only report. |
| Add an installer path regression · Python | In `tests/regression/test_native_installer.py`, use existing fixtures to exercise a non-ASCII path with spaces under a temporary home. | **Installer**. Check the selected version and executable location; no external downloads. |
| Explain a performance comparison · bilingual Markdown | In `docs/src/{en,zh}/concepts/resource-optimization.md`, add a worked example of choosing measurement boundaries for an idle agent versus an active build. | **Docs**. Link the existing measurements, state their limits and avoid new performance claims. |

## Verification

- **Docs:** after checking both locales, `python3 scripts/docs/check_site.py --record-translations` then `mise run ci-docs`.
- **Forms:** `mise run test-py -- tests.unit.test_community` and read the rendered Markdown or form preview. No VM required.
- **Demo:** `node --test tests/home_demo.test.mjs`. No VM or model account required.
- **Installer:** `mise run test-py -- tests.regression.test_native_installer`.
