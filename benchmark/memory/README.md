# Memory experiments

The four active engineering experiments use
[Rust/Criterion](../criterion/src/memory/mod.rs). Read [the registry](../REGISTRY.md)
and [shared entry guide](../README.md). Command duration is not a substitute for
phase memory accounting.

## Configuration

Set `PVISOR_MEMORY_CONFIG` to an absolute JSON file:

```json
{
  "experiment": "pool_compare",
  "inputs": "/short/frozen-inputs",
  "docker_inputs": "/short/frozen-docker-inputs",
  "output": "/short/NEW-batch",
  "metric": "random-shared/firecracker/pvisor-physical/idle-60/charged",
  "seed": 20261018,
  "preflight": true
}
```

Select the matching `memory/EXPERIMENT.json` through `mise run benchmark`.
`PVISOR_BENCH_OUTPUT` overrides `output`. Use a new real-disk directory with a
short absolute path (under 50 bytes). Build/freeze inputs before admission;
the observer rejects concurrent VM/build/test activity.

`preflight: true` performs one randomized correctness matrix, without a Criterion
distribution. Formal sampling requires a different fresh output and
`preflight: false`. Criterion uses Flat sampling, ten samples, 5,000 resamples
and at least a one-second warmup/measurement target. Each operation executes
the complete condition matrix, so an invocation can take much longer.

## Metrics

The custom measurement is signed bytes (`B`). Zero benefit and negative savings
remain valid. The selected observation is the reference-minus-candidate phase
footprint; allocator values are trim-minus-inspect extra host-byte drops.
Neither guest capacity nor whole-command duration represents this quantity.

| Experiment | Matrix | Selector |
| --- | --- | --- |
| `allocator_reclaim` | 64/256 MiB × inspect/trim | `64-phys-footprint-extra-drop`, `256-phys-footprint-extra-drop`, `64-resident-extra-drop`, `256-resident-extra-drop` |
| `scanner_compare` | three patterns × off/KSM/adaptive SDK groups | `PATTERN/REFERENCE/CANDIDATE/PHASE/charged` or `pss` |
| `pool_compare` | three patterns × seven product arms | `PATTERN/REFERENCE/CANDIDATE/PHASE/charged` or `pss` |
| `library_compare` | seven shared-random library variants | `random-shared/REFERENCE/CANDIDATE/PHASE/charged` or `pss` |

Selectors have five slash-separated fields. Pool/library phases include
`idle-0/1/2/5/10/20/40/60`, `readback`, `cow-25`, `cow-100` and
`post-write-1/2/5/10/20/30`; choose one complete phase name.
Scanner uses `ready`, `cow25`, `cow100`. Reference and candidate must differ;
configuration is validated before VM launch.

## Prepared inputs

`pvisor-memory-prepare` owns Rust preparation; `pool`, `scanner`, `allocator`
and `docker` subcommands freeze sources, commands, tool identities and inputs.
Preparation never runs Criterion or grants permission to measure.

```sh
cargo build --locked --manifest-path benchmark/criterion/Cargo.toml \
  --target-dir target/criterion --bin pvisor-memory-prepare
target/criterion/debug/pvisor-memory-prepare pool --output /short/NEW-inputs \
  --firmware /absolute/libkrunfw.so.5 --kernel /absolute/fc-vmlinux \
  --library-rootfs /absolute/common-glibc-userspace
target/criterion/debug/pvisor-memory-prepare docker --inputs /short/NEW-inputs \
  --output /short/NEW-docker-inputs
```

The native library worker uses `dlopen`, STATX DAX and full-byte/SHA-256 checks.
Require `worker_protocol: "native-library-v1"` and a loader/libc-compatible worker.
Scanner inputs include its SDK probe, pool daemon, rootfs, firmware, source
archive and matching build receipt. Allocator inputs include `vmm`, firmware,
payload, reclaim SO and private root. Its receipt must bind every supplied
artifact, actual compiler/commands and source archive. Set
`PVISOR_GUEST_RECLAIM=1`; physical-footprint observation requires Apple Silicon.

Build `pvisor-memory-worker` and `pvisor-memory-guest`; product-linked VM owners
use `vm-probes`. `PVISOR_MEMORY_WORKER` may select a built worker explicitly,
otherwise it must be adjacent to the Criterion executable.

## Evidence and validation

Every operation retains complete randomized order, phase snapshots, full curves,
placement/resource checks, integrity oracles, argv, logs and cleanup evidence.
Worker accounting is inside the owned service; observers and audits are outside.
Integrity, input, budget, interference, timeout or cleanup failure invalidates
the cohort. Never terminate unrelated processes or alter global kernel policies.
Criterion outputs remain separate from operation records and phase highwater
values. Follow registry publication rules before interpreting any confidence
interval or combining cohorts.

```sh
mise run test -- pvisor-benchmarks -- \
  --manifest-path benchmark/criterion/Cargo.toml -E 'test(memory::)'
```

Offline tests do not establish native HVF/KVM, KSM, private Docker, delegated
cgroup, DAX/PTE or whole-VM accounting coverage.

## Container sharing

The [four-instance article](../../docs/src/en/benchmarks/vm-memory/index.md)
uses a static Linux/KVM observation, not the SDK restore protocol, a
`capacity/idle-resume` result or a Criterion distribution. The
[source summary](../../docs/overrides/assets/benchmarks/vm-memory.provenance.json)
identifies the measured artifacts. Keep the original group logs, commands,
phase counters, fixture, oracle and frozen observer together in `.data/`.

Build `pvisor-memory-guest` for `x86_64-unknown-linux-musl` in release mode
without default features. Put the same executable at `/worker` in two local
scratch images, one per engine. Generate expected digests by running the
worker natively for each pattern and instance ID. For example, for ID 1:

```sh
printf 'quarter mutate 25\nall mutate 100\nend exit 100\n' |
  ./worker --native random-shared 1
```

Run `random-shared`, `random-unique`, then `repeated`. The default batch
compares `docker`, `linux`, `linux-pool`. Test `rngk`, `rngk-pool` separately.
Initialize Python `Random(20261018)` once per batch and shuffle a fresh list
for each pattern. No warmup. Start fresh groups sequentially:

- Use a private systemd slice with four CPUs of quota, 2 GiB, swap disabled
  and a 512-task limit. Pin the controller to CPUs 0–3. Include its helpers,
  all four attached clients and either a fresh physical pool or a dedicated
  rootless Docker daemon and its container scopes. Copy the local image store
  before starting each group. Do not change host KSM (off for this run).
- Use `run --rm -i --network=none --cpus=1 --memory=256m memory:static
  /worker --native PATTERN ID` with IDs 1–4. On Docker also disable pulls,
  set `--memory-swap=256m` and specify the slice. On pVisor select `linux`
  or `rust-native` with `PVISOR_GUEST_KERNEL`; only the pool configurations
  add `--memory-pool SOCKET` before the image. Use default physical pool limits.
- Wait for each verified `ready` before launching the next instance. Sample
  the parent slice at 0/1/2/5/10 s from the last ready. Sum `Pss` from
  `/proc/PID/smaps_rollup` across the slice and all child scopes, then divide
  KiB by 1024. Report group PSS in MiB and the change in `cpu.stat` usage
  over the window. Keep `memory.current` separate: the summary's `*_pss_MiB`
  fields are process PSS; the original phase fields without `_pss` are cgroup
  charges, not the article's memory figures. Time sequential
  `read 0` requests through the fourth checked reply. Then mutate each instance
  to 25%, then 100%, checking all four after every change. Record each phase
  and another point five seconds after full writes. Exit in order and verify
  survivors after each exit. Require 58 checked replies per group.
- Stop on mismatched contents, missing replies, failed exits, resource or
  mapping checks, external VM/build interference or missed sample deadlines.
  Require normal exit within 15 seconds of each final reply. Reject a failed
  batch in full. The host Docker service may be idle; do not use it for the experiment.
  Do not select by speed. One group per cell supports no percentile, capacity
  or convergence estimate.

`sharing10-linux-01` is the default comparison (nine groups, 522 checked
replies). The earlier combined attempts are not part of it: `sharing10-01`
and `-02` stopped before launch on image ownership and host service checks.
In `-03` and `-04` a pooled RNGK instance returned its final digest but the
CLI did not exit within 15 seconds. Closing stdin after the final reply
did not eliminate the timeout. Preserve both failures, and never fill in
missing cells from the separate 60-second diagnostic. An external Cargo
process interrupted `sharing10-rngk-01` in the sixth group, invalidating
that entire batch. Do not combine its first five groups with later runs.
`sharing10-rngk-02` repeated all six groups and passed 348 checked replies.
The source summary uses `batch` for Docker and Linux FW and `rngk_batch`
for the two RNGK configurations. Compare pool settings within a batch only.

## Published curves and archived history

The [CLI diagnostic](../../docs/src/en/lab-notes/vm-memory-performance-analysis.md)
uses four instances per group, Linux FW and RNGK with and without a physical
pool, and a private Docker daemon. It is not a `pool_compare` sample.
The [previous curves](https://github.com/DeepLinkNext/pVisor/blob/59e40cc46df45f7c4d808ca78cdfdea1c076a03e/docs/src/en/lab-notes/vm-memory-performance-analysis.md)
and their plotting tools are available at that revision. The remaining
[evidence readers](../history/README.md#memory) check historical mappings,
file identity and container ownership. They are not measurement entry points.
