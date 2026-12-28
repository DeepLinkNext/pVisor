# Why did nine VMs stay alive near the replay cutoff?

At 1,198.86 s, 56 RNGK VMs and 47 AgentENV VMs were still alive. All 47
AgentENV slots were also live on RNGK. This diagnostic for
[#329](https://github.com/DeepLinkNext/pVisor/issues/329) asks how much of
the delay on the other nine slots occurred inside guest commands.

## Recompute the result offline

Run from the repository root with Python 3.10+ and the standard library.
The default command reads the public data only. It needs no VM, model,
network or private inputs.

```sh
python3 -m tests.hardware.agent_replay.late
python3 -m tests.hardware.agent_replay.late --json
python3 -m unittest tests.unit.test_agent_replay_late
```

| Paired steps on the nine slots | Steps | RNGK guest seconds | AgentENV guest seconds |
| --- | ---: | ---: | ---: |
| Both receipts arrived before 1,200 s | 765 | 4,631.84 | 2,658.73 |
| Both returned the recorded status without timing out | 699 | 1,974.02 | 1,190.96 |
| Same condition, stopping before the first deviation on either side | 428 | 498.71 | 389.61 |

For the 765 pairs, guest time was 1,973.10 VM-seconds higher on RNGK.
Other time from dispatch to receipt was 38.15 VM-seconds lower, and time
between calls was 2.53 VM-seconds higher. RNGK timed out on 42 paired
steps and AgentENV on 15. For eight slots, just the observed RNGK guest
time on the paired steps plus all prescribed waits already exceeds 1,200 s.
The remaining slot, 89, received step 88 after cutoff.

These nine slots were selected **by their outcome**. Across all 192 slots,
the 8,426 steps before the first timeout or status deviation per slot
took 6,077.09 and 6,117.20 guest seconds respectively. This shorter
comparison also excludes difficult steps. Neither subset estimates a
general slowdown. One run per backend cannot determine whether memory
pressure slowed commands or prolonged execution kept memory resident.

Two useful starting points for a follow-up are slot 85 steps 72–74
(Prometheus) and slot 92 step 64 (GoReleaser). The former had three
RNGK timeouts and three AgentENV exits with status 2 against a reference
of 0. The latter returned 0 on both sides but took 58.10 and 5.54 guest
seconds. Earlier steps had already diverged. Check actual work and output
before treating matching shell statuses as equivalent progress.

## What was measured

- One synchronized 20-minute replay per backend on the same SSD host,
  32 physical cores / 64 logical CPUs. Each backend used 48 parents with
  four forked children each, 2 vCPUs and 8 GiB per child. The group limit
  was 128 GiB with swap disabled. Both arms preserved recorded waits,
  started after a 120 s cache preparation period and released VMs on
  completion. Initial file cache differed. No OOM or offload was recorded.
- RNGK was a local instrumented r101 build based on
  [492b1995](https://github.com/DeepLinkNext/pVisor/commit/492b19957b7acc1e9f0112b62d4c49232cec0418),
  with unpublished changes, OCI prefix reuse, an 8 GiB pool and file-backed
  root WAL with tree sync. The 120 GiB offload threshold used
  `memory.current - max(0, file - shmem)`. The comparison used
  [AgentENV 0.2.7](https://github.com/kvcache-ai/AgentENV/commit/7930fd0f36ed461dc9e5f1bc80bb83acd19e6dbd).
  Current main can be used for a follow-up. It differs from r101.
- [run.json](run.json) pins the CSV files, one-based Table1-48x4 slots,
  candidates, base revisions, ordered command hashes and terminal waits.
  [steps.csv](steps.csv) contains all 833 planned steps. Times are relative
  to each arm's own barrier. Blank cells mean no observation. Two late
  receipts (85/84 and 89/88) remain visible but fall outside the half-open
  window. No missing time is imputed.
- For each slot and step, guest time spans output-file setup, shell
  execution, scheduling, I/O and timeout cleanup. Other time equals
  `end_s - begin_s - guest_s` and includes wrappers and transport.
  Between-call time runs from the previous receipt or the barrier to
  dispatch. It includes the recorded wait. All totals sum VM-seconds
  across concurrent VMs. The reference and observed timeout flags
  distinguish a deadline (normalized to −1) from an ordinary exit 124.
- [cohort.csv](cohort.csv) gives VMM exit times and pre-deviation totals
  per slot. Only the nine have public step rows and leaf memory counters.
  At the last leaf sample they accounted for 33.03 GiB of
  `anon + file + kernel`. File already includes shmem. The nearest group
  samples differed by 41.83 GiB. Shared costs and file cache may survive
  VM exit. These charges do not predict immediate savings from faster tools.

## Probe a trace with private inputs

Use the owner's private nine-slot directory or the unpacked
[locked v1 command pack](../README.md#replay-an-original-trace-with-separately-supplied-inputs).
Keep all private material outside the checkout. The preparation command
checks order, SHA-256, status, base and candidate before writing nine
private Python archives. It never runs the commands.

```sh
pack=/path/to/private/pack
out=$(mktemp -d)/guests
python3 -m tests.hardware.agent_replay.late --pack "$pack" --prepare "$out"
python3 -I "$out/T085.pyz"
```

The last command checks the embedded command sequence without executing it.
Each archive contains private command text. Never upload it or commit it.

1. Use a fresh disposable Linux x86-64 guest for each slot and arm, with
   no network, credentials or host mounts. Review the commands before use.
   They can edit files, commit changes and start processes. Use the matching
   digest-pinned task image and original non-secret task environment from the
   private deployment, with Python 3, Git, a clean `/app` and mounted `/proc`.
   Enable root WAL on RNGK. Verify the image digest during provisioning.
2. Copy the selected archive to `/tmp` using the backend's file API.
   Run one of the following commands as root **inside the guest**.
   Allow at least 1,350 s for the outer call. Collect the JSON lines
   and discard the entire guest even after a failure.

```sh
python3 -I /tmp/T085.pyz --execute-in-guest rngk
python3 -I /tmp/T085.pyz --execute-in-guest agentenv
```

The probe checks the checkout and WAL mode, fills missing local Git identity,
starts at step 1 and preserves edits and waits. Each shell gets 60 s and a
timed-out process group gets up to 60 s for cleanup. A cleanup error stops
the run. A command started before cutoff can finish late. Compare only
in-window guest durations, timeout flags and exit statuses. The final
`finished` flag includes any terminal wait and does not imply test success.

This probe runs the loop inside one guest. It omits the original per-step
host transport, competing traces, synchronized fork pressure and host memory
sampling. The public files reproduce the archived comparison. Repeating the
full hardware experiment requires the original private deployment and build.
