# Feature specifications

Organize product specifications by user-visible feature. Each feature directory
owns its Markdown contract and the regression tests that exercise that contract.
Runner or historical suite names are not feature boundaries.

See the [product behavior index](../../specs/README.md) for decisions that
span features. Guest ABI checks belong to the
[Linux compatibility kit](../../crates/pvisor-linux-compat/README.md), not Scrut.

```text
tests/spec/
  docker-cli/
    README.md
    spec.md
    regression/
  docker-compose/
    README.md
    spec.md
    regression/
```

## Directory contract

- `README.md` describes the feature boundary, prerequisites and native test
  commands. State explicitly which checks need a real VM or other hardware.
- `spec.md` describes the supported behavior, errors, observable state after
  failure and known limits. Keep claims distinct from verified coverage.
- Additional Markdown files may hold independently selectable Scrut cases.
  Preserve stable case IDs when moving an existing specification.
- `regression/` contains the feature's executable regression sources and local
  fixtures. Use the native runner; do not add a feature-specific test dispatcher
  or a second Markdown parser.
- Keep one authoritative copy of each specification and test. Documentation
  should link to that source instead of maintaining a second executable copy.

Private-state Rust tests remain inside their owning crate. Cargo integration
targets may reference Rust regression modules here explicitly; moving a source
must not silently remove it from Cargo discovery. Shared resource helpers and
vendored reference suites retain their own ownership rather than being copied
into every feature.

## Features

| Feature | Contract | Scope |
| --- | --- | --- |
| Docker basic commands | [docker-cli/spec.md](docker-cli/spec.md) | Individual container and image commands |
| Docker Compose profile | [docker-compose/spec.md](docker-compose/spec.md) | Project and multi-service orchestration |
| Lazy images | [lazy-image/spec.md](lazy-image/spec.md) | Image push to S3, lazy import and daemon image retirement; unreviewed |
| Sessions | [session/README.md](session/README.md) | Launch, completion, status and cancellation |
| Staging | [stage/README.md](stage/README.md) | Review, selective apply, conflicts, drop and staged binds |
| Checkpoints | [checkpoint/README.md](checkpoint/README.md) | Checkpoint, restore and fork |
| Configuration | [config/README.md](config/README.md) | TOML/RunSpec input, result publication and parse refusal |
| Containers | [container/README.md](container/README.md) | Refusal of retired native OCI task settings, distinct from VM-backed Docker commands |
| Gateway | [gateway/README.md](gateway/README.md) | Routing without recording and refusal of capture settings |
| Isolation | [isolation/README.md](isolation/README.md) | Host boundary and denied effects |
| Network | [network/README.md](network/README.md) | Network configuration and policy |
| Replay | [replay/README.md](replay/README.md) | Recorded execution and replay |
| Resources | [resources/README.md](resources/README.md) | Resource limits and timeout |
| VM | [vm/README.md](vm/README.md) | VM Sessions, machine control and restore |

## Execution and evidence

Product cases live in feature-local `S-ID.md` files. Scrut 0.4.3 owns Markdown
parsing and execution; resource fixtures provide independent workspaces and
bounded process cleanup. The report gate checks the exact selected inventory.

`--feature` discovers every `S-*.md` in the feature. `--suite` selects only
its own ID domain; it does not include unrelated prefixes such as `S-DOCKER-*`
or `S-COMPOSE-*`. Use `--case` to select individual IDs.

```sh
mise run cases -- --suite use --list
mise run cases -- --feature stage --list
mise run cases -- --feature stage
mise run cases -- --feature docker-cli
mise run cases -- --feature docker-compose
mise run test-spec-fixtures
```

`--require-reviewed` refuses execution until maintainers authorize a review
policy for Scrut. Existing ledgers are not approvals for Scrut and are not
rewritten by tests.

The [pre-migration cases and digests](https://github.com/DeepLinkNext/pVisor/tree/e4143c44a5af4e0e0e0ff7a438afd9c5c952f388/tests/spec)
retain the old CLI contracts. The current DOC and STAGE cases keep their IDs:
supported tasks use `run --config` or `run --spec`, and scripted discard
binds the remaining inventory with `--reviewed`. Native OCI execution and
Gateway recording now have refusal checks. `fixtures/regression/migration_contracts.json`
pins the current 72 claims, scripts and XFAIL settings; it is not an approval ledger.

Preserve existing assertions, exception reasons and approval records. Passing
tests are execution evidence, not human approval. Missing prerequisites in an
explicit acceptance gate must fail rather than produce a misleading success.

## Review a committed specification diff

From the repository root, compare a branch with its fork point or inspect two
specific commits (the default head is `HEAD`):

```sh
python3 -I scripts/ci/scrut_spec_diff.py --base "$(git merge-base origin/main HEAD)"
python3 -I scripts/ci/scrut_spec_diff.py --base HEAD^ --head HEAD
```

The Repository cleanliness job adds the same report to the GitHub step summary,
before case selection. PRs compare the merge base with the actual PR head, not
GitHub's synthetic merge. Pushes compare `before` with `after`; manual runs
compare the first parent with the selected commit. A new branch or root commit
uses the empty tree. Missing revisions fail the report. If the summary is
truncated, its command reproduces the full diff locally.

Review the patches for **all** changed `tests/spec/<feature>/S-*.md` documents,
including new IDs outside the migration guard. The filename is the case ID.
Moves keep that ID; a different ID paired by Git similarity is only a possible
rename. Unpaired removals and additions stay visible separately.

Labels flag changed lines, not parsed Scrut semantics. Check `$` and `>` lines
for commands and assertions, `PASS` and `(PASS|XFAIL)` lines for expected
outcomes, and `--xfail-` lines for platform or reason changes. Other text
includes claims, violation examples, settings and unfamiliar formats. ID
references are textual hints. The report neither runs commands from the
documents nor judges whether a change weakens a case. It does not update
digests or grant approval.

## Scenario resource ownership

`fixture.py` assigns a fresh workspace, HOME, XDG directories, Session directory,
Docker store and image store per case, overriding inherited explicit store paths.
Image inputs needed for VM acceptance must be prepared for the owned store;
pointing an ambient store at someone else's data is not an isolation strategy.
Stores start absent so config/validation cases can detect unwanted initialization.
Success normally deletes scenario resources; failure, XFAIL and `--keep` retain
inputs, exact output streams and verdict metadata. Retaining evidence does not
leave a workload intentionally running.

Scenario directories stay under the host's `/tmp`: safe execution gives that
path a private view, and moving a case outside it changes the tested policy.
Keep `PVISOR_CASE_ARTIFACTS` under `/tmp` for those scenarios, not under the
checkout or a runner's home directory. CI writes reports and setup logs to
`RUNNER_TEMP` separately, then archives both roots without relocating resources
or changing their permissions. The completed archive includes hidden files and
symlink identities; the uploader never traverses the extracted OCI rootfs.

On Linux the fixture is a child subreaper: it first terminates its process group,
then kills and reaps its adopted descendants, including setsid/double-fork
children. It never kills by command name or scans unrelated processes. Cleanup
is bounded; inability to release owned children is a gate failure. On macOS
cleanup covers the owned process group only: cases must not detach or
daemonize children there. Such detached lifecycle acceptance requires a native
resource owner rather than a claim that the generic fixture cleans it up.

Both Linux and macOS observe the scenario anchor with `waitid(WNOWAIT)` and
retain its identity until process-group signals finish. macOS uses the native
libc interface because Python does not expose `os.waitid` there. Darwin's
zombie-only `killpg` EPERM is accepted only when the direct child is still
waitable and exited, and a bounded query of that exact group contains the anchor
and exclusively zombie members. A live member, missing anchor, lost ownership,
failed query or genuine permission error fails cleanup; these are not skipped
tests. Mocked ABI/error regressions supplement, not replace, native macOS CI.

After each polling sleep, timeout classification makes a final non-reaping exit
observation. An already waitable child takes priority if the observer was
descheduled; a still-running child at that observation times out without an
extended budget. Polling does not establish the kernel's exact exit timestamp.

An explicit prerequisite refusal (`exit 77`) is always a failed Scrut gate, even
on an XFAIL platform. Unexpected signals, missing commands and timeouts are not
accepted XFAIL outcomes. `PVISOR_CASE_REQUIRE_PASS=1` also rejects XFAIL; USE IDs
always require PASS, including when selected through a feature rather than the
historical USE suite.
