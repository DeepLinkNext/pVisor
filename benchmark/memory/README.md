# Memory experiments

The active engineering experiments use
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
| `uksm_cow` | four live container groups per kernel | `KERNEL/REFERENCE/CANDIDATE/PHASE/charged` or `pss` |

Selectors have five slash-separated fields. Pool/library/UKSM phases include
`idle-0/1/2/5/10/20/40/60`, `readback`, `cow-25`, `cow-100` and
`post-write-1/2/5/10/20/30`; choose one complete phase name.
Scanner uses `ready`, `cow25`, `cow100`. Reference and candidate must differ;
configuration is validated before VM launch.

## UKSM + CoW

Does a physical pool save additional memory after live fork? This opt-in
experiment is separate from the three-backend `all` and `memory` suites.
UKSM here means pVisor's adaptive userspace physical pool, not a host kernel
patch. No Firecracker, Docker daemon or global KSM changes are needed.

Use Linux x86-64 KVM, a delegated systemd user manager, CPUs 0–3, readable
KSM counters and the `x86_64-unknown-linux-musl` Rust target. Supply a prepared
`pvisor` and its sibling `pvisor-daemon`. Dynamic Linux builds also need
`libkrunfw.so.5` beside the CLI or `PVISOR_BENCH_LINUX_FW` pointing to that
file. RNGK requires an embedded native kernel **and** managed root-WAL fork
support (#281). Unsupported operations fail the batch; there is no fallback.

```sh
export PVISOR_BENCH_BINARY=/prepared/pvisor
PVISOR_GUEST_KERNEL=linux mise run microbench -- uksm-cow --quick
PVISOR_GUEST_KERNEL=rust-native mise run microbench -- uksm-cow --quick
```

`--quick` is one complete randomized correctness preflight, not a shorter
scan or a performance distribution. Allow about ten minutes on an idle host.
Omit `--quick` for Criterion sampling (many complete matrices). The task
prints a new private evidence directory under `/var/tmp` or `PVISOR_MEMORY_ROOT`
(choose a short absolute real-disk path). It copies the binaries and builds
the static Rust guest. Run the two profiles separately, not concurrently.

Each arm runs four 256 MiB, one-vCPU guests within a four-core, 2 GiB,
zero-swap service including owners and pool. `fresh` and `fresh-uksm` boot
independently. `cow` and `cow-uksm` restore four managed children, remove
the source, and never request offload. Every guest initializes half of a
64 MiB deterministic payload before the fork boundary and half afterwards.
After 60 seconds, guests verify the original bytes and overwrite 25% then
100% of **both halves** with instance-specific data. After 30 more seconds
each guest rechecks its bytes and must exit successfully.

The default metric is `linux/cow/cow-uksm/idle-60/charged` (replace `linux`
with `rust-native` for RNGK). Positive means fewer charged bytes with the
pool. To select another comparison, copy the generated config, change the
metric and use:

```sh
PVISOR_MEMORY_CONFIG=/absolute/config.json mise run benchmark -- memory/uksm_cow --output /short/new-run
```

Inspect `run/round-*/result.json` and `samples.json` for the paired result
and arm identities. Each round's `curves.csv` records elapsed nanoseconds
since all-ready, charged and proportional bytes and cumulative group CPU
microseconds since the first idle snapshot. Divide CPU deltas by elapsed
microseconds to plot mean cores. The backing audit checks a common fork
inode and counts cross-VM pool slots at 60 s, including zero. Per-arm
`monitor.jsonl` and `pss.jsonl` retain cgroup and process curves. CPU usage
includes all group work, not just the scanner. PSS, charged bytes and mapped
pool bytes are different quantities. Fixed windows do not prove convergence.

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

## Retained evidence readers

`plot_pool.py` and `analyze_pool.py` read saved curves through `pool_evidence.py`,
`scanner_evidence.py` and `tree_evidence.py`. Those modules contain no sampling,
process launch or preparation loops. Exact schema names describe saved records,
not selectable engines. `library_protocol.py`, `library_evidence.py` and
`docker_support.py` retain the independent page-identity, container ownership and
userspace verification used by these readers; they are not called by Criterion.
New input preparation is `pvisor-memory-prepare`, not a Python coordinator.
