# Verifying Linux compatibility

Use the [kit prerequisites](../README.md#run) and a stock distribution
kernel, not the host process environment. Check the
[Linux man-pages](https://man7.org/linux/man-pages/) and the relevant
kernel version when an observation may depend on configuration or timing.
Never run the internal `probe` action on the host.

## Select a reproducible run

Filters match one, two or three complete components of `category/subject/case`.
Check `list` before choosing CPUs: scheduling order needs one CPU, while
`syscall/fork/concurrent-cow` runs with four. Eligibility is not proof that
firmware supports every CPU count. The [CI gate](../../../.github/workflows/linux-compat.yml)
checks 1, 2 and 4 CPUs plus staged filesystem runs. Its `linux-compat`
artifact contains the JSON reports.

Each case gets a child with a 10-second alarm; each VM has a 45-second
host deadline. Children isolate credentials, descriptors, signals, limits
and working directories, not global kernel state. Release mounts and
shared resources before returning.

## Read a report

1. Verify kernel identities, CPU count, [fixture mode and scope](profile.md),
   and selected IDs. Unknown filters, duplicate IDs, wrong identities,
   missing, reordered or extra rows and VM errors invalidate a run.
2. Check `contract_failures` against fixed expectations, including on
   stock Linux. Three identical wrong answers still fail.
3. Inspect `differs_from_linux` where a stock comparison applies.
   Stateful probes check relationships within each guest. Matching `Ok`
   observations do not mean unreported PIDs, timestamps or UUIDs matched.
   Check [known differences](deviations.md) before changing an assertion.

Inventory and runner tests are not guest acceptance. A reference-only run
cannot establish either pVisor guest's behavior.

## Concurrent outcomes

The procfs CPU checks bracket each `stat` read with counters of the same scope.
`/proc/self/stat` uses process-wide `times()`. `/proc/thread-self/stat` uses
`getrusage(RUSAGE_THREAD)`, truncating microseconds to 100 Hz ticks. Linux
adjusts the two sets of counters independently even for a single-threaded
process. Both user and system ticks must lie within their own inclusive bounds.

Compare related observations together. For the private futex race
(FUTEX-005), the allowed `(wake count, wait result)` pairs depend on
whether the waker changed the word:

| Action | Allowed pairs |
| --- | --- |
| Store one before waking a waiter expecting zero | `(1, success)` or `(0, EAGAIN)` |
| Wake without a store against a timed wait | `(1, success)` or `(0, ETIMEDOUT)` |

A timeout after the store indicates lost progress. Without a store, the
wake can precede registration or follow expiry. A final wake after joining
must find no waiter. Varying delays samples schedules; it does not require
both outcomes in one run. See Linux
[futex wait/wake ordering](https://kernel.googlesource.com/pub/scm/linux/kernel/git/torvalds/linux/+/refs/tags/v6.14/kernel/futex/waitwake.c).
