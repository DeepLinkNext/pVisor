# Startup experiments

Question: with prepared inputs, how long does an environment take to produce
verified Ready output and exit normally? Read [B-STARTUP](../REGISTRY.md#b-startup)
and the [benchmark entry guide](../README.md).

## Prepared-environment measurements

`startup/timing` is one experiment: start a prepared environment and observe
the same command's first correct output and normal exit. Use `--list` to inspect
the selected streams and inputs without creating output, loading images or
requiring KVM:

```sh
mise run benchmark -- startup/timing --list
mise run benchmark -- startup/timing --backend native,docker,pvisor-vm --list
mise run benchmark -- startup/timing --backend native \
  --output benchmark/startup/.data/NEW-native
```

Without a filter the [plan](../criterion/src/startup_plan.rs) selects `native`,
`pvisor-host`, `pvisor-staged`, `pvisor-vm`, `docker`, `fc-system`, `qemu`
and `qemu-microvm` in that order. Repeat `--backend` or use a comma-separated
list. Selection preserves plan order. Unknown or duplicate names fail before
preparation. Only the selected backends need inputs. This is **not** the
[three-path CLI comparison](../suite/paths.md): `pvisor-vm` uses `spawn` with
a prepared rootfs, not `pvisor run` on an OCI image.

Old single-backend identifiers such as `startup/native_timing` and
`startup/pvisor_vm_timing.json` remain CLI aliases, not descriptor files.
`startup/timing "pvisor vm"` and `startup/timing --row "pvisor vm"` also
select `pvisor-vm`. Do not combine a legacy entry with another selector.
Historical publication bindings refer to the original batch names only.

| Variable | Input |
| --- | --- |
| `PVISOR_BENCH_BINARY` | Prebuilt pVisor binary |
| `PVISOR_BENCH_CPUS` | Two distinct available CPUs; defaults to the first two allowed CPUs |
| `PVISOR_BENCHMARK_ASSETS` | Frozen assets with `input-manifest.json`, for non-native conditions |
| `PVISOR_BENCHMARK_DOCKER_IMAGE` | Optional immutable local image ID; otherwise from `assets.json` |
| `PVISOR_BENCHMARK_KERNEL_RECEIPT` | Stock kernel receipt for Firecracker/QEMU, including QEMU initrd |

Never pull images or build subjects during sampling. VM and staged conditions
need KVM/FUSE, matching firmware, prepared userspace and the required permissions.
A live Host listener must match the selected executable digest.

Docker uses the selected CPU pair, a two-CPU quota and 128 MiB of memory
with no additional swap. These container limits exclude the Docker daemon;
the VM settings are two vCPUs and 128 MiB of guest RAM, not a host memory cap.

An untimed preflight and three correctness warmups precede Criterion's adaptive
calibration. Each stream uses flat sampling with 60 statistical samples, a
one-second Criterion warmup and a five-second target measurement budget.
Each operation is a fresh execution. Ready stops at the complete,
exact `REFERENCE_READY` line; Completion requires normal zero exit.
Both clocks start immediately before spawn, and raw records retain both.
Criterion's streams perform separate fresh operations, not reuse cached values.
Input hashing, preparation, validation, logging and cleanup are outside the
returned durations. A controlled VM stop is not normal Completion.

Every invocation validates output ordering, input identities, canary and actual
isolation/Run Bundle where applicable. Pipes are drained concurrently with
bounded output and deadlines. Failure retains evidence and cleans owned process
groups. Disposable disks are removed only after successful validation; Docker
cleanup requires exact cohort ownership labels.

### Reading a batch

After all selected streams pass, `report.md` lists Criterion median estimates
in ms per invocation. `summary.json` stores the same estimates in ns, with
the backend, clock, Criterion ID and path to the batch's copy of `benchmark.json`,
`sample.json` and `estimates.json`. A missing, stale or mismatched stream fails
the batch. See `status.json`, `manifest.json` and the trial directories for
validation and provenance. Callback records include calibration and are not
the statistical sample set.

The [runner](../criterion/src/startup/mod.rs) keeps `startup/<backend>/ready`
and `startup/<backend>/exit` as separate Criterion IDs. For baseline comparisons
pass the same `--criterion-output` directory to both runs and a different
`--output` for each. Do not run two writers concurrently in that directory.
The streams run sequentially, not in paired blocks: these estimates do not
establish a cross-backend speedup or reproduce the published Python cohort.

## Image and same-stage comparisons {#stage-lazy}

Select `startup/image_compare.json`, `startup/image_lazy_compare.json` or
`startup/stage_lazy_compare.json`. These require a dedicated private
[OverlayBD lab](OVERLAYBD_LAB.md), not an arbitrary existing Docker daemon.

- `PVISOR_BENCH_LAB`: owned `.data` lab directory.
- `PVISOR_BENCH_PREPARED_STORE`: verified immutable cache store.
- `PVISOR_BENCH_BINARY_DIR`: matching prepared `pvisor`.
- `PVISOR_BENCH_CPUS` and `PVISOR_BENCH_SERVICE_CPUS`: disjoint available sets,
  defaulting to `12,13` and `14,15`.
- `PVISOR_BENCH_FIRMWARE`: dynamic firmware; default `libkrunfw.so.5` beside binaries.
- `PVISOR_BENCH_RUNTIME_RLIB`: release runtime rlib for same-stage measurements.

The lab requires Linux x86_64 namespaces, pivot-root permission, KVM and matching
dynamic tools/libraries. Same-stage preparation links the Rust owner outside the
clock and records compiler, rlib and command identities.
Both arms read and verify the same four OCI files with the same host probe.
Require real readonly mounts, successful rootless-process Bundle, exact bytes,
empty changeset/upper, cold nonzero/hot zero content and restored object inventory.

Each operation is a randomized paired block. A provider's cold client is
immediately followed by its hot client with fresh execution/mount/stage state.
Source and host page caches are retained; private reset is outside the client
interval. Ready, Completion, mounted-only Completion and transfer bytes are
separate quantities. Raw authentication-bearing evidence uses mode `0700`.

## Evidence and validation

Criterion owns sampling and statistics. Keep raw per-operation clocks, pipe
events, pairing order, source/artifact identities and cleanup results.
Do not infer operation P95/P99 from batch averages, combine incompatible clocks
or interpret independent-arm intervals as paired treatment effects.
Formal publication remains subject to [registry rules](../REGISTRY.md).

```sh
mise run test -- pvisor-benchmarks -- \
  --manifest-path benchmark/criterion/Cargo.toml -E 'test(startup::)'
```

Fixtures do not establish real KVM, FUSE, Docker, stock-kernel or lab capability.
The [TurboOCI protocol](TURBO_OCI.md) does not qualify unprepared entries.
The [Ready/Exit readers](../history/README.md#startup) and
[archived image readers](../history/README.md#按旧版本核验) validate historical
evidence, not current Criterion samples. The live firmware diagnostics and
OverlayBD lab tools stay in this directory.

The [historical KVM experiments](https://github.com/DeepLinkNext/pVisor/blob/492b19957b7acc1e9f0112b62d4c49232cec0418/benchmark/startup/STARTUP_EXPERIMENTS.md)
based on `705ba52d` found no end-to-end startup gain from removing an
intermediate kernel copy. Neither changing SHA-256 optimization nor passing
a sealed file descriptor established a net benefit. Keep full content checks;
phase timings are not Ready times. The single-use warm-init prototype moved
roughly one boot before the request, not application imports or input checks.
It did not eliminate CPU or standby memory costs, measure pool misses or
justify reusing a VM after it ran user code. Measure the daemon pool separately.

## Linux and Rust firmware stage diagnostic (KVM)

Build one release probe with the Rust kernel embedded. Supply the Linux firmware
for a GNU build and a trusted, disposable userspace with a working `/bin/sh`:

```sh
bundle=$(mise run kernel -- build --offline)
PVISOR_BUILD_NATIVE_KERNEL_BUNDLE="$bundle" mise exec -- cargo build \
  --release -p pvisor-vm --example vm_api_case
python3 benchmark/startup/firmware_stages.py --probe target/release/examples/vm_api_case \
  --linux-firmware /prepared/libkrunfw.so --rootfs /prepared/rootfs \
  --output benchmark/startup/.data/NEW-firmware
```

Both arms use 1 vCPU, 256 MiB and a fresh rootfs copy. The host interval starts at
`vm.runtime_configure` and stops when the guest acknowledges the virtio-MMIO console,
not when the console driver or shell is ready. It excludes firmware selection
before VM configuration. The shell must separately write the exact marker into
the shared rootfs and exit normally. `shell_file_median_ms` measures spawn to
host observation of those bytes (1 ms polling plus scheduling and filesystem
visibility); this is not a captured-stdio latency test.
Missing stages, failed shells and timeouts remain in the output; any incomplete
trial fails the command. `diagnostic.json` and the public Ready table are unchanged.

## Daemon VM warm pool {#daemon-vm-warm-pool}

[B-DAEMON-WARM-POOL](../REGISTRY.md#b-daemon-warm-pool) compares the same
optimized native daemon with and without one 4 vCPU / 256 MiB parked slot.
Use a single Ubuntu 24.04 image in an isolated Docker home and bundled or
executable-adjacent Linux firmware. The harness authorizes the frozen image ID.
Prepare the inputs and compile the harness before starting the delegated scope:

```sh
python3 benchmark/startup/ubuntu_fixture.py /prepared/pvisor /prepared/images
cargo build --locked --release --manifest-path benchmark/criterion/Cargo.toml \
  --bin pvisor-benchmarks
systemd-run --user --scope --unit="pvisor-warm-$$" --quiet \
  -p Delegate=yes -p CPUQuota=400% -p MemoryMax=2G -p MemorySwapMax=0 \
  env PVISOR_BENCH_DAEMON_IMAGES=/prepared/images PVISOR_BENCH_DAEMON_IMAGE=ubuntu \
  taskset -c 4,5,6,7 benchmark/criterion/target/release/pvisor-benchmarks \
  startup/daemon_warm_pool.json --binary /prepared/pvisor \
  --output benchmark/startup/.data/NEW-warm-pool \
  --criterion-output benchmark/startup/.data/NEW-criterion
```

Choose four available logical CPUs. Use an otherwise idle KVM host and do not
run unrelated builds or tests on those CPUs. The scope includes both daemons,
VMs, brokers and observer. It must be fresh; the harness creates and cleans only
its own service and instance subtrees. It freezes the executable, Linux
firmware when external, ordinary image catalog and harness for the cohort.

The client times loopback HTTP from create to `Running` and from create to the
completed first shell command. Proof of a hit requires consuming the observed
parked slot, not just enabling pooling. Each burst starts with one slot and
checks two simultaneous matching creates, one hit and one pool-empty fallback.
The measured requests verify the image, command success, private data, actual
cgroup limits and cleanup. The test retains successful and failed evidence.

`pairs.jsonl` stores the individual observations. `summary.json` uses all
valid Criterion operations after the separate preflight and correctness warmups,
including Criterion's adaptive warmup. Its request P50/P95 and paired bootstrap
intervals are computed from the raw observations, not Criterion's batch
averages. The Criterion duration measures the serial pair's summed first-command
times; the burst is analyzed separately. The result is not a production hit
rate or a comparison against other runtimes.
