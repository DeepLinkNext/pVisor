# Terminal-Bench trajectory replay

Run from the repository root on Linux x86-64 with accessible `/dev/kvm`, pVisor
with Linux guest firmware, Python 3, curl and GNU coreutils:

```bash
bash examples/terminal_bench/replay/run.sh
```

`PVISOR_BIN` selects the CLI under test. `WORK_ROOT` selects the parent of the
unique output directory (default `.work/`). Network access is required on the
host to fetch the pinned inputs and the task image. `pvisor image build` adds
missing Python, tmux and `script` while preserving the base image configuration.
`pvisor run --network none` replays the workload in a single KVM VM using the
image's working directory and environment, not the host's.
No model is called.

The fixture is Terminal-Bench 2.0 `regex-log__YjNkvGj`, from the
[public Terminus-2 submission](https://huggingface.co/datasets/harborframework/terminal-bench-2-leaderboard/tree/572b2614be2c0cb2527e14f5b1e4026f1072e6c1/submissions/terminal-bench/2.0/terminus-2__AfterQuery-GPT-OSS-20B/new-s30-k5-dragon/regex-log__YjNkvGj).
The runner fetches and checksums the original ATIF. The seven recorded key batches run in
one tmux pane with their recorded waits. The two `mark_task_complete` calls
perform the confirmation handshake; they are not shell commands. By default
recorded observations are not used. This runner supports the printable keystrokes and
newlines in this fixture, not arbitrary ATIF tools or terminal key notation.

Success requires all nine call IDs in source order, fresh Python output,
unchanged host inputs, completion confirmation and a nonempty `/app/regex.txt`.
The runner does not download or execute upstream grading code.
`replay.json` contains the live pane captures; `container.json` and
`vm.log` contain container evidence. The nightly Linux/KVM regression uses the
same trial runner.

## Complete 445-trial corpus

```bash
python3 examples/terminal_bench/replay/corpus.py --list
PVISOR_BIN="$PWD/target/debug/pvisor" python3 examples/terminal_bench/replay/corpus.py --pilot
PVISOR_BIN="$PWD/target/debug/pvisor" python3 examples/terminal_bench/replay/corpus.py --shard 0
```

`cohort.txt` pins all 445 trajectories (89 tasks, five trials each) in the linked
leaderboard submission, along with the matching Linux/amd64 image digests and
task CPU and RAM settings. It does not include other leaderboard submissions.
The [nightly workflow](../../../.github/workflows/nightly.yml) runs ten shards
daily at 03:00 UTC and on manual dispatch from `main`. Each trial is assigned by
`SHA-256("130:" + trial ID) % 10`; the fixed seed balances recorded wait time.
The ten Linux firmware shards and an additional RNGK `--pilot` use the same
Linux build as [nightly RNGK chaos](../../../tests/README.md#specialized-workflows).
They do not wait for macOS or distribution verification. Publication still
requires the full distribution checks. Replay does not gate PR CI or publishing.
If the shared build, replay or chaos fails, the workflow opens or updates a
KVM regression issue with the job results and a link to the run and artifacts.

Within each shard, trials run sequentially in fresh offline VMs. `--pilot`
selects three short trials, and `--trial TRIAL_ID` reruns an individual failure.
The terminal starts in the task image's working directory. If its shell exits
at startup, the retained pane is included in the VM log. As in the source
recording, exiting the inner PTY shell returns to an outer shell in the same
pane; it does not restart the VM or reset the filesystem.
Consecutive agent turns must confirm completion; an intervening turn without a
tool call breaks the confirmation sequence.
The gate checks ordered call IDs, dispatch outcomes, VM exit and unchanged host
inputs. It does not require a successful original solve or compare all terminal
output byte-for-byte. Guest processes that need external downloads cannot reach
them. Only `regex-log__YjNkvGj` requires the smoke replay's extra output checks.

Empty keystrokes are waits. Only a standalone `C-c`, `C-d` or `C-z` is a
tmux key. Space-separated sequences such as `C-c C-c C-c C-c` are literal
text, as recorded in `bn-fit-modify`. A trace that ends without a completion
handshake is not rewritten.
Unknown tools or NUL bytes in terminal input fail validation before execution. Only
bounded fresh pane excerpts are retained per call.

### Prompt checks and offline tools

```bash
python3 examples/terminal_bench/replay/corpus.py \
  --trial sqlite-db-truncate__Z334hMe --sync-prompts --prepare-tools
```

`--sync-prompts` keeps recorded delays and additionally checks recognizable
turn-ending prompts against the live pane. A recorded root prompt can
include an environment name, e.g. `(.venv) root@modal:/app#`.
In `--sync-commands` mode, `mark_task_complete` sends no keys, so a shell observation on that
handshake can confirm the preceding Bash batch unless the batch already
has a recorded prompt of its own.
Only the prompt kind is derived
from the recording, not the output or command result. A missing Bash, SSH
host-key or password prompt stops replay with `divergence` in `replay.json`
instead of sending the next reply into a different program. The extra wait
is bounded by 10 seconds per boundary and 120 seconds per trial. A shell
prompt includes the Bash command number and last exit status; `shell_status`
reports that status, not the status of every command in a batch. Nonzero
statuses during agent debugging are not replay failures. Unrecognized
prompts and inputs within a turn retain recorded timing. `executed` means
keys were sent, not that a task was solved. Prompt matching is not authentication.

For a reviewed trace whose last input is a noninteractive Bash batch,
`guest-replay.sh --sync-final-shell` checks only that batch, before any
`mark_task_complete` calls or tmux teardown. It requires a newline and a
recorded shell prompt on the final `bash_command` turn. Confirmation alone
is not evidence. Do not use it for Vim or other foreground input, or combine
it with `--sync-prompts` or `--sync-commands`.

This mode numbers both Bash prompts but keeps all original keys and waits.
After the final delay it allows up to 10 extra seconds for a new primary
prompt. The final Bash entry in `replay.json` records `sync_seconds`,
`shell_status` and `final_shell_check`:

- `command_echo`: for a unique printable single line, require its numbered
  primary prompt and echo followed by the next primary prompt in the pane
  excerpt. Bare queued input or the preceding command's prompt isn't enough.
- `line_count`: otherwise start at a visible numbered primary prompt and
  count the submitted lines, including heredoc continuation prompts.

An unavailable boundary or timeout produces `divergence`, not successful
dispatch. Nonzero exit statuses remain visible and do not fail replay.

For shell-only traces with long foreground jobs, use `--sync-commands`:

```bash
python3 examples/terminal_bench/replay/corpus.py \
  --trial large-scale-text-editing__5Zcr5GZ --sync-commands
```

This includes `--sync-prompts` and keeps the original keys and delays.
Through the last recorded shell boundary, when a newline-terminated batch
starts at a marked Bash prompt, the runner waits
for Bash to process the submitted lines before pasting another batch. Both
primary and continuation prompts advance a counter, so an intermediate
prompt in a multi-line paste cannot finish the wait early. A continuation
prompt permits more input but does not report a command exit status.
The runner does not add a wait before an immediately following control key.
The additional wait is limited to 300 seconds per command batch and 600
seconds per trial, including turn checks. `sync_seconds` measures only
the extra wait, not the command runtime. `command_sync_through` is the
one-based index of the last recorded shell boundary (zero if none).
Beyond it, a foreground program may still need input, so recorded timing
and any interactive prompt checks apply. `dispatch_only: true` identifies
key batches with no completion check; these must not be counted as
successful commands. In the example above, call 101 is the last recorded
shell boundary, not the last input.

For a single noninteractive local probe, `--require-probe-exit` explicitly
requires a fresh Bash prompt and exit status zero after the recorded wait.
This is not inferred for upstream trajectories or interactive commands.

`--pace-heredoc CALL_ID` is for one reviewed `cat > file << 'TAG'` batch
of printable lines. It enables numbered continuation prompts and waits for
a fresh one before each body line and delimiter, so a long paste cannot
echo ahead of Bash between Readline calls. A missing prompt stops dispatch.
The original keys and recorded delay are retained; pacing adds wall time,
not an exit-status check.

Use `--sync-prompts` instead for interactive programs, input consumed by a
foreground process, or traces that change Bash prompts. Such inputs need not
produce a Bash prompt per line. A completed replay does not certify the
recorded Vim macros: compare the transformed CSV with the expected data
separately. Do not pool different synchronization modes for timing.

`--prepare-tools` installs SQLite CLI, `file` and `hexdump` for
`sqlite-db-truncate`, or `sshpass` and `sudo` for `git-multibranch`.
The Git task also gets loopback entries if its `/etc/hosts` is empty or missing.
For `build-cython-ext` it stages the pinned pyknotid 0.5.3 Git source
and a local wheel directory, without installing the target package.
Git redirects that repository URL to the local mirror; pip uses only
the staged wheels. These three prepared images disable apt retries and
shorten resolver timeouts. Other downloads are still unavailable at replay time.
`--prepare-tools` uses Linux firmware for the networked image build only.
RNGK's private WAL cannot install some dpkg symlink ownership and set-ID
metadata. The offline run still uses the selected `PVISOR_GUEST_KERNEL`.
Package versions other than the pinned
inputs may vary; the generated Dockerfile is retained with the trial.
Do not pool these measurements with default timed replay.

The launcher sets `argv[0]` and the Linux controller sets its kernel thread
name to `pvisor-replay`. This keeps the controller out of both `pkill -f python3`
and `pkill -9 python` in recorded input, without filtering signals or changing
worker process names.

Run `python3 -B test_replay.py` in this directory for prompt unit tests.
Set `REPLAY_GUEST_TEST=1` inside a disposable guest with the replay tools
to include the live tmux tests. They use the replay socket exclusively.

The runner checks for 12 GiB of free space before each trial. It uses
trial-private pVisor image, container and cache directories. Inputs are mounted
read-only, and the result is copied out of the stopped container before the
runner removes the container and deletes its private storage. It never prunes
shared caches. Call records, runtime and build logs, and per-trial exit codes
remain under `WORK_ROOT` (default `.work/`).

Nightly uses anonymous Docker Hub pulls by default. To use authenticated pulls,
configure the repository variable `DOCKERHUB_USERNAME` and the repository secret
`DOCKERHUB_TOKEN` with a read-only Docker Hub access token.
Image pull failures are reported separately from replay failures.
