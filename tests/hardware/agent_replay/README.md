# Compare one Agent command trace across three kernels

Run all commands in order without waiting for model reasoning. Compare Docker
on the host, pVisor Linux and pVisor RNGK with a root WAL. The public fixture
needs no original task data or model access. It exercises Git edits, a sparse
file modified through a shared mapping, a copy and a UDP receive into a cold
page. It combines two commands from the corpus with five small controls.

For the 192-VM experiment in #329, see the [nine late traces](late/README.md).
The offline report uses recorded waits and a 60-second tool deadline. Its
optional guest probe accepts the private v1 pack described below.

## Quick check

From the repository root, Python 3.10+ can verify the seven commands and run
the host-only unit tests without Docker, KVM or a network connection.

```sh
python3 -m tests.hardware.agent_replay
python3 -m unittest tests.unit.test_agent_replay tests.unit.test_agent_replay_cleanup
```

For real execution use a disposable x86-64 Linux machine with KVM access,
Docker, working pVisor Linux firmware and the CLI with built-in daemon
commands. Both guests must be available. See the
[kernel build instructions](../../../pvisor-kernel/README.md#experimental-selection).
With the repository build prerequisites installed, a first build can use

```sh
mise run kernel -- build --prepare-toolchain -j4
mise run build
```

Put the resulting binary directory on PATH or pass the absolute CLI path
with `--pvisor`. Use a fresh output path for each run. The following command
pulls `python:3.12-bookworm` for linux/amd64, resolves the digest, starts
each backend in turn and compares the results.

```sh
out=$(mktemp -d)/smoke
python3 -m tests.hardware.agent_replay --execute --out "$out"
cat "$out/comparison.json"
python3 -m tests.hardware.agent_replay --report "$out"
```

Expect `aligned True`, `patch_same True`, zero differences and zero recognized
test steps. The assertions in the fixture use the command exit status. All
seven commands must succeed, outputs must match byte for byte and the final
patch must be nonempty. The report command only reads saved receipts and
streams and regenerates the comparison. A mismatch exits nonzero.

To repeat a run across dates, pass `--image repository@sha256:…` using the
image in `docker/row.json`. The default tag can change. For a local registry,
also pass `--docker-image TAG` to reuse a matching Docker image already on
the host. Both VM pulls must be able to reach that registry. The smoke image
needs Python 3 with ctypes, Git, cp, /bin/sh and an empty /app or clean Git
checkout. Command cleanup uses Linux child subreapers and a mounted /proc.

## What the comparison measures

- Each backend gets a fresh instance with 2 CPUs, 8 GiB and networking
  disabled. No host workspace is mounted. RNGK requires root WAL and uses
  `PVISOR_WAL_SYNC=tree`. Reject a different initial commit, tree, image,
  command sequence, environment digest or unexpected WAL mode.
- Every command gets a new /bin/sh in /app as root. Files and background
  processes persist within the instance. Explicit sleeps in commands remain.
  The outer deadline is 180 seconds per command. The guest helper acts as a child
  subreaper. On timeout it kills the command group and reaps descendants,
  including separate sessions. Cleanup has a 10-second deadline. Background
  jobs from earlier commands are left alone. An inner exit code 124 is distinct
  from a runner timeout.
- Save a unique receipt in the guest before returning it. A lost reply
  triggers reads of that receipt only. If recovery fails, the trace stops.
  Check the partial row and cleanup message before starting a new run.
- Each backend directory contains `row.json` and numbered stdout and stderr
  files. The report checks stream lengths and SHA-256 digests. It lists
  step numbers and values for status, output and test-summary differences.
  Recognized summaries include Go package results, pytest counts, unittest,
  Rust and some JavaScript formats. Missing summaries on every backend give
  no test coverage. Review raw output for unsupported formats.
- Compare the SHA-256 of a binary Git diff against the initial commit using
  a temporary index. This includes tracked and non-ignored untracked changes.
  Ignored files, empty directories and process state are outside the oracle.
  The runner attempts to remove the instance even on failure.

## Replay an original trace with separately supplied inputs

The full command set and task images are separate artifacts. No raw
transcripts, model reasoning, credentials or OCI layers are distributed
here. The [corpus lock](corpus.json) pins the exact manifest and each group
lists its trace count, command count and empty trace count in that order.

| Group | Slots | Commands | Empty |
| --- | ---: | ---: | ---: |
| Original-113 | 113 | 16,697 | 0 |
| Table1-48x4 | 192 | 12,875 | 1 |

Obtain the v1 command pack (`manifest.json` and `traces/*.jsonl`) and the
matching deployment inputs from the experiment owner. Keep these private.
Use only reviewed, trusted commands and non-secret environments on a
disposable host. Commands run as root in guests. Environment values pass
through exec arguments and command output may contain sensitive data.

```sh
pack=/path/to/unpacked-commands
inputs=/path/to/deployment/inputs
python3 -m tests.hardware.agent_replay --pack "$pack"
python3 -m tests.hardware.agent_replay --pack "$pack" --slot 2
```

The first command validates all files. Slots start at 1. The second command
validates a single slot. Empty traces cannot be executed. The input directory
needs `tasks.json`, the task's relative `source_path` JSON and the image
configuration in `oci/blobs/sha256/<config hash>`. The runner verifies the
source and config digests, then applies the task's environment overrides.
Publish the matching OCI image to a registry accessible to both runtimes
with the manifest digest preserved. For example, for Original-113 slot 2
with repositories named after tasks, set REGISTRY to the registry host
and optional namespace, then run

```sh
image="$REGISTRY/adaptix-name-mapping-aliases@sha256:9acaee9ba23537a85ecd4bc68264ac15730accd3c6d605609c7a0921f6a90468"
out=$(mktemp -d)/original-002
python3 -m tests.hardware.agent_replay --pack "$pack" --slot 2 \
  --inputs "$inputs" --image "$image" --execute --out "$out"
python3 -m tests.hardware.agent_replay --pack "$pack" --slot 2 --report "$out"
```

Select candidates with `--group Table1-48x4`. Resolve other images through
`traces[groups[group][slot - 1]]` in the manifest. Use the task's manifest
digest and the original clean /app checkout. Original commands can
intentionally fail. Alignment here requires equal exit codes, timeout flags,
recognized test summaries and final patches. Raw output differences are
reported separately because logs can contain timestamps and paths. Equal
failures count as agreement. Check nonzero exits and timeouts in the report.

This is a serial compatibility experiment. It does not reproduce the paper's
concurrency, timing or memory measurements.

## Validation and limits

The report also lists `recording_status_differences` for each backend. These
steps differ from the recorded exit code or timeout flag. The recording may
use a different command deadline. This comparison is independent of agreement
between backends.

On Linux x86-64 with KVM, a prepared local registry and the slot 2 image,
the public fixture took 64 seconds end to end with the rebuilt runtime.
It produced 21 successful receipts, identical output and identical patches.
The public Docker Hub image pull and initial build time are outside that run.

A development build of the same fixes, before reordering the WAL changes for
merge compatibility, ran all 174 steps of Original-113 slot 2 on each backend.
All 174 statuses, 17 recognized test summaries and final patches agreed.
Only 147 steps had byte-identical output. The first difference was directory
metadata in step 1. Each backend returned 10 nonzero statuses and no timeout.
Step 173 was the sole status difference from the original recording. Git had
no author identity and returned 128 on all three backends. The final diff
still captured the edits.

An earlier integration build including #286 and #290 motivated the fixes.
Five of 113 RNGK traces were incomplete after retries and another three
produced different patches. A targeted rerun with the prototype fixes finished
all six selected cases (040, 044, 045, 052, 056 and 079). It matched 1,193
of 1,218 step statuses and three of six patches. The sparse copy in 044
matched the source. Cases 045, 052 and 079 still lacked 17 generated file
changes in total. Background build completion remains an open question.
These six cases do not establish full-corpus coverage.
