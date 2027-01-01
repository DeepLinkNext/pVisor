# Criterion experiments

This Rust tool is the measurement entry for the registered pVisor experiments.
Criterion **0.7.0** owns adaptive calibration, sampling, estimates and baseline comparisons.
The modules own fixture preparation, operation boundaries, correctness and cleanup.
No Python measurement process is used.

`src/registry.rs` resolves both historical entries and the `layer/workload`
names in [registry.csv](../registry.csv). `micro`, `runtime`, `e2e` and
`capacity` alone are discovery filters: use `--list`, never a batch run.
`--list --gates` filters by comparison policy, not by publication role.
`benchmark-compare ROOT --entry NAME --output NEW` uses the same registration.
It rejects non-gates, including engineering studies sharing an ID with a gate.
The `--suite` interface and the existing default process smoke policy remain
available; `process-nightly` reads only `process_nightly` estimates.

For [container paths](../suite/paths.md) and [VM mechanisms](../suite/vm-micro.md),
`suite --list` and `vm-micro --list` show the plan without running a subject.
`src/suite/` owns local selection, probe compilation and evidence setup.
`src/blocks.rs` owns balanced order, pairing and sign intervals for these suites
and the VM kernel comparison; shared-path experiments reuse the ordering with
their independent 18-block protocol. These fixed-block runs
do not use Criterion baselines or its adaptive sample counts.

For [prepared startup](../startup/README.md), `startup/timing --list` shows the
two Criterion streams for each selected backend. `src/startup_plan.rs` defines
the backend inventory, filters and protocol. `src/startup/subjects.rs` owns
the actual commands, `prepared.rs` owns checks and resource lifetime, and
`report.rs` snapshots the selected Criterion estimates. A new backend for the
same workload and protocol needs no extra registry row or JSON locator.

The Criterion CLI, memory input preparer and dedicated workers share the
memory and storage modules through `src/lib.rs`. The CLI owns sampling;
worker executables dispatch only their own protocols.

The default `storage-tls` feature supplies host-only private HTTPS registry
support. Build static guest fixtures with `--no-default-features` so their
compilation does not require a cross-built OpenSSL. This does not disable any
default host experiment; optional product-linked probes use `vm-probes`.
The prepared startup/image, filesystem, network and storage adapters require
Linux. The independent macOS allocator adapter remains in the memory family;
Unix process/replay capability is separate. Unsupported families return an
explicit error rather than preventing the host tool from compiling.

`cargo run --release --locked --manifest-path benchmark/criterion/Cargo.toml --
smoke --binary /absolute/path/to/pvisor` runs the process suite. `--smoke` runs
the small, tool-independent harness regression benchmark instead; it is not a
product performance result. Pass Criterion baseline options after `--`, for
example `-- --save-baseline candidate`. `--list` lists registry entries without executing.
An entry marked unprepared still fails before any experiment starts.

Each `iter_custom` returns the sum of the durations of exactly the operations
requested by Criterion. Fixture generation, parsing, validation and evidence
writes are outside that duration. Each invocation, including warmup and
calibration, must validate; failure stops the run, not a zero or skipped sample.
Operation observations are separate from Criterion's batch estimates. Do not
calculate operation P95/P99 from Criterion batch averages.

The Criterion cohort is a **new statistical protocol**: a sample contains one
or more operations, and calibration/warmup also invoke operations. Legacy
fixed command counts are not Criterion sample counts. Flat sampling and the
registered minimum sample sizes avoid quadratic iteration growth, but do not
promise an exact operation count. Never merge these results with historical
Python/hyperfine cohorts or publish using a legacy binding.

Evidence is retained in a fresh `--output` directory, including failed runs;
without that option the tool chooses a new `.data/` directory. Product artifacts
must already be built and provisioned. The tool never publishes documentation.
Existing Python scripts that read historical evidence or draw figures are a
display/archive layer, not this measurement path.

The process suite records host pressure, swap counters, boot identity and observer
cgroup limits/counters before and after each operation, outside its timer.
Unavailable observations are explicit errors, not zero pressure. These boundaries
do not attribute an individual thread's wait or capture intervening pressure peaks.
Measurements disable startup profiling and persistence timing. Separate diagnostics
enable both in separate invocations and retain their own resource boundaries.

For lazy VM, stage and remote storage experiments, build the cache client probe
with the product toolchain and profile (`cargo build --locked --release -p pvisor
--example cache_probe`). Leave it under `examples/` beside the product binaries.
The harness freezes it for setup outside the measured interval.
