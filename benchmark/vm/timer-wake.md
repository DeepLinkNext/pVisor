# Firecracker timer wake diagnostic

Benchmark: B-VM-GUEST-ENG ([registry](../REGISTRY.md#b-vm-guest-eng)), standalone
diagnostic. This hardware probe does not run the Criterion gate or measure
maximum density. It separates the cost of idle ticks from the concentration
of application deadlines. See [design analysis](../../docs/src/en/design/tickless.md#firecracker).

## Prepare a bounded run

Linux x86_64, KVM, cgroup v2 with CPU, memory, swap and task controls delegated
to the systemd user manager, `/usr/bin/firecracker` v1.13.1, Rust 2024, a static
C toolchain and `mkfs.ext4` are required. Use the verified Linux 6.1.141 ELF from
the [CI workflow](../../.github/workflows/pvisor-benchmark.yml), not pVisor firmware.
Use a quiet test host and two allowed logical CPUs on different physical cores.
This fixture uses an unprivileged VMM without a network device, not a production jail.

From the repository root, in Bash, with `PVISOR_BENCH_FC_KERNEL` set:

```bash
set -euo pipefail
mkdir -p benchmark/vm/.data
batch=$(mktemp -d "$PWD/benchmark/vm/.data/timer-wake.XXXXXX")
cp benchmark/vm/timer_wake{.rs,_probe.c} "$batch/"
cp "$PVISOR_BENCH_FC_KERNEL" "$batch/vmlinux"
cd "$batch"
echo 'b36a4a1b10f33b9cfdcde3d1a787d9c090556a3edb211cd06d1f3f9a6c7e8724  vmlinux' | sha256sum -c -
mkdir -p root/{dev,proc}
cc -O2 -static -s -Wall -Wextra -Werror timer_wake_probe.c -o root/probe
truncate -s 16M root.ext4
mkfs.ext4 -q -F -O ^has_journal -d root root.ext4
rustc --edition 2024 -Dwarnings -O timer_wake.rs -o controller
{ date -Is; uname -srmo; lscpu; rustc --version; cc --version; firecracker --version
  cat /sys/module/kvm/parameters/halt_poll_ns
  sha256sum /usr/bin/firecracker controller vmlinux root.ext4 timer_wake*
} > manifest 2>&1
```

## Run one step, then inspect

Run in the batch directory. Start at `n=1`. Check `pressure.tsv`, `cpu.stat`,
`memory.events`, `memory.peak`, `memory.swap.current` and the shutdown markers
before manually choosing the next step (2, 4, 8, 16). Use a separate batch
for the optional extended sweep. Stop on any failure, throttling, pressure
or loss of host headroom. Do not increase a step's limits to make it pass.
The scope includes the controller and VMMs. The controller checks for at least
8 GiB available in addition to the entire memory quota before launch.
During execution it requires at least 8 GiB available, group charge below
85% of the quota (rounded down in MiB), one-minute load below 8,
less than 4,096 host pages swapped out since step start, and CPU/memory/I/O
PSI `some avg10` below 10/0.5/5 percent respectively. The outer timeout
also bounds console stalls. Keep failed runs; never reuse their directories.

```bash
n=1
case "$n" in
  1|2|4|8|16) mem=2304; tasks=96 ;;
  32) mem=2304; tasks=192 ;;
  64) mem=4096; tasks=352 ;;
  128) mem=8192; tasks=672 ;;
  *) exit 1 ;;
esac
mkdir "n$n"
(
  cd "n$n"
  for mode in default periodic; do
    option=''
    if [ "$mode" = periodic ]; then option=' nohz=off'; fi
    cat > "$mode.json" <<EOF
{"boot-source":{"kernel_image_path":"../vmlinux","boot_args":"console=ttyS0 reboot=k panic=1 quiet pci=off ro root=/dev/vda init=/probe$option"},"machine-config":{"vcpu_count":1,"mem_size_mib":96},"drives":[{"drive_id":"rootfs","path_on_host":"../root.ext4","is_root_device":true,"is_read_only":true}]}
EOF
  done
  systemd-run --user --scope --quiet -p MemoryMax="${mem}M" -p MemorySwapMax=0 \
    -p CPUQuota=180% -p TasksMax="$tasks" taskset -c 4,5 nice -n 10 timeout -k 2 240 ../controller "$n"
  cat memory.peak memory.events memory.swap.current cpu.stat
) 2>&1 | tee "step$n.log"
```

## Interpret the records

Two fresh cohorts per step: default Linux first, then `nohz=off`. The first
rotates `idle`, `sync`, `spread` through three orders. The second runs three
`periodic` idle windows. Boot is serial, with a ready marker per VM and a
one-second settling period after the last launch. Each VM must return the
expected result length and `DONE`, and Firecracker must exit successfully.
No post-hoc discards. A count of one has identical sync and spread deadlines.

`samples.tsv` uses whitespace-separated fields: mode, zero-based round, VM
index, host window ns, Firecracker process CPU ns, vCPU runqueue wait ns,
vCPU timeslices, pre/post clock calibration RTT ns, post-minus-pre offset ns,
guest `LOC` count, then 200 lateness values in µs for active modes only.
`pressure.tsv` records monotonic ns, load, available and charged MiB, host
swap-out pages and the three PSI readings. Per-VM `.out` and `.err` retain
the serial and VMM logs.

- Sum each host counter across the cohort, divide by the common window
  duration, then take the median of three windows. CPU comes from the Linux
  process CPU clock; wait and timeslices are `/proc/PID/task/TID/schedstat`
  fields 2 and 3 for `fc_vcpu`. The observer is excluded. Guest `LOC` deltas
  bracket the two-second window by 20 ms on each side; divide by 2.04 s.
- The shortest of seven serial timestamp round trips estimates the guest
  monotonic offset from the host midpoint. Repeat after collection as a
  check. Per 10 ms period, add each lateness to its phase (5,000 µs or
  `(index + 0.5) × 10,000 / n` µs). Count the most distinct guests returning
  within any half-open 1,000 µs interval in that period. Take the median
  over 200 periods and then the median over three windows. These are
  reconstructed application returns, not host wakeup tracepoints.
- For the extended sweep count delays of at least 1,000 and 10,000 µs
  across all `600 × n` scheduled waits per phase. A late absolute wait can
  return immediately when catching up. Do not count it as a new interrupt.
  The controller syncs samples and pressure records after each window.
  Verify and save each step's records and documentation before proceeding.

## Evidence identity: 1–16 VMs

2026-12-13, Ryzen 7 9700X, Linux `7.3.3-300.fc45.x86_64`, CPUs 4 and 5,
`halt_poll_ns=200000`, Rust `1.99.0-nightly (87e5904f5 2026-07-20)`, GCC 16.2.1.
Local batch `benchmark/vm/.data/timer-wake.S1Ij5t/`. All 62 VMs exited
successfully. There were 60 host windows, 372 per-VM rows and 37,200
application deadlines. No windows discarded, no cgroup throttling or OOM.
Peak group charge 748 MiB, minimum host available memory 18,707 MiB, no
host swap-out observed. One 2-VM default idle window recorded 162 ms/s
of vCPU wait; the other two were near zero. The short, fixed-order idle
comparisons do not establish causal speedups. The original controller had
a 1,950 MiB charge cutoff and a 90 s outer timeout.

| Artifact | SHA-256 |
| --- | --- |
| Firecracker | `c41309a2452e05149c5183e867c4d34b9b8d07e2885673d465714e238ad57d98` |
| Guest kernel | `b36a4a1b10f33b9cfdcde3d1a787d9c090556a3edb211cd06d1f3f9a6c7e8724` |
| Read-only ext4 | `f2a80286a77f6457ea68578adb5f62c8a158264a3ecd765c9ffe7470347bf41c` |
| Guest probe source | `17274b59864bb864fb8594de9b0b20be7770464b62abfba4734c1057f368c77c` |
| Controller source | `851fd029eadd6dbf01f0fe5fb4b861aa46fc6ff4d489ae4b18f255184ea15dc5` |
| Controller binary | `eac1aab2a757654db24412c5f60692d688d8df76d9125a6428522806c34a0b3c` |
| `cat n{1,2,4,8,16}/samples.tsv` | `7db4515effc47258888eda846637d50570e28f1f8d20709c2be6aa1ac27ed133` |

## Extended sweep

Separate 2026-12-13 batch `benchmark/vm/.data/timer-expand.0WjDb8/`, same
machine, affinity, VMM, guest kernel, disk and guest probe as above. The
controller adds headroom checks and window-level syncs. Controller source
SHA-256 `7dc881bade00394071f732776575e537e0cb775ef0f31836c039193f9c545c81`,
binary `947071946e10c0da7bfd86b03fcb099b790321673507340f899dd053bb5610c7`.
For each phase, sort all `600 × n` guest delays in µs; P95 is the
one-based rank `ceil(0.95 × 600 × n)`. No cross-step pooling.

| VMs | Clean exits | Cap / peak MiB | Minimum available MiB | Max half RTT / offset change (µs) | `samples.tsv` SHA-256 |
| ---: | ---: | ---: | ---: | ---: | --- |
| 32 | 64/64 | 2,304 / 1,495 | 18,680 | 133.5 / 54.5 | `a1ddc7d560905aad19873dc9f9ba7eaac1062089864a3a15e64acec1f64ec9b1` |
| 64 | 128/128 | 4,096 / 2,991 | 17,207 | 148.8 / 63.3 | `c08ae95a774ed90f8fcdeb739df4857b56a13efb0c5cf1641f60c7f5a46c67a0` |
| 128 (default only) | 128/128 | 8,192 / 5,993 sampled | 14,055 across both groups | 135.0 / 77.0 | `846c73a068561c5cb61572e80e4c476074cc3e83f92dc77d6ec9a12f684f2dc6` |

The 32 and 64 steps completed all 12 windows each, without throttling,
OOM or swap-out. At 128, the default group completed all nine windows
and exited before the periodic group started. Its digest covers
`grep -v '^periodic ' n128/samples.tsv` (1,152 rows). All 128 periodic
guests reached `READY`; host CPU PSI `some avg10` reached 10.56% after
two windows. The guard stopped the cohort, leaving zero Firecracker
processes. The partial windows are excluded from the comparison. The
complete file including the 256 partial-cohort rows has SHA-256
`ceb0d459246c4b873f5ffdfdee45b0ed8913d581b7f32de9f78cd1923b7bb369`.
No host swap-out was observed. The final cgroup counters are unavailable
for this step; the charge shown is the maximum sampled `memory.current`.

The design chart uses only the completed 128-VM aligned and staggered
windows. For each return, bin `floor(((phase_us + lateness_us) % 10000) / 1000)`
and divide each bin count by 600. Returns after the period boundary wrap
to the beginning of the plotted period. The 1 ms sliding peak in the table
is computed separately without wrapping.

## pVisor kernel comparison

Separate B-VM-GUEST-ENG diagnostic, 2026-12-13, batch
`benchmark/vm/.data/guest-timer.fNyQ0P/`. Same host, logical CPUs 4 and 5,
1.8-core quota, zero group swap and pressure thresholds as above. One release
VM runner, fresh writable virtio-fs roots, named stdio, one vCPU and 96 MiB
per VM. Only the kernel selector and Linux firmware path differ. No idle
handoff or tickless override. Linux FW has `CONFIG_NO_HZ_IDLE=y`,
`CONFIG_HZ=250` and `CONFIG_TICK_CPU_ACCOUNTING=y`. Verify the release at
readiness (`6.12.109`, or RNGK's Linux-compatible `5.13.0`).

Prepare from the repo root on Linux x86_64 with a GNU host target:

```bash
set -euo pipefail
mkdir -p benchmark/vm/.data
batch=$(mktemp -d "$PWD/benchmark/vm/.data/guest-timer.XXXXXX")
mise run fw -- build -j4 --source-output "$batch/linux.SOURCE"
# Copy the firmware path printed by the build to "$batch/libkrunfw.so".
bundle=$(mise run kernel -- build --prepare-toolchain)
cp "$bundle/pvisor-kernel.SOURCE" "$batch/"
PVISOR_BUILD_NATIVE_KERNEL_BUNDLE="$bundle" mise exec -- cargo build \
  --release --locked -p pvisor-vm --features init-blob --example vm_api_case
cp target/release/examples/vm_api_case benchmark/vm/timer_wake{.rs,_probe.c} "$batch/"
cd "$batch"
cc -O2 -static -Wall -Wextra -Werror -s timer_wake_probe.c -o probe
rustc --edition 2024 -Dwarnings -O timer_wake.rs -o controller
sha256sum controller probe vm_api_case libkrunfw.so timer_wake* > hashes
```

Run one step at a time. Review both arms, sync evidence and recheck host
headroom before proceeding. The higher task budget covers device workers.

```bash
n=1
case "$n" in
  1|2|4|8|16) mem=2304 ;;
  32) mem=4096 ;;
  64) mem=8192 ;;
  128) mem=11264 ;;
  *) exit 1 ;;
esac
case "$n" in
  2|8|32|128) order='rust-native linux' ;;
  *) order='linux rust-native' ;;
esac
for kernel in $order; do
  mkdir "n$n-$kernel"
  (
    cd "n$n-$kernel"
    systemd-run --user --scope --quiet -p MemoryMax="${mem}M" -p MemorySwapMax=0 \
      -p CPUQuota=180% -p TasksMax="$((32+24*n))" taskset -c 4,5 nice -n 10 \
      timeout -k 2 210 ../controller "$n" "$kernel"
    grep -qx 'nr_throttled 0' cpu.stat
  )
done
```

`ready.tsv` contains VM index, runner PSS in KiB and thread count. Sum PSS
and divide by `1024 × n` for mean MiB per VM. `samples.tsv` follows the
format above but counts guest `/proc/stat` total interrupts, not `LOC`.
At one VM, each rotation adds a continuous monotonic clock read loop.
Use no busy loop at higher counts. The two kernel cohorts run sequentially,
with first kernel alternating by step. Each arm has one boot cohort and
three windows per condition. No inference of causal speedup, maximum
capacity or equivalence to the Firecracker cohort.

| Input | SHA-256 |
| --- | --- |
| VM API runner (revision `058bc7c4`) | `e0c0ab071fbfe98ffdb52892298d71bc9bd3a2cc58b5f0430a29d73b0d7ba675` |
| Linux firmware | `665c8292faaf114c9ed2cd27cf810bc413a986cc2f96e66e22df59550542facc` |
| RNGK image | `4ef48253edc5db8a20f64b836b3d11a9667342ff92800c3dad24e65ad3ed6b27` |
| Guest probe | `d6d9b20c03b891b038e94f1496dc21aa82c05738e66a9ccb211aeaaba53d35f1` |
| Controller | `704e4884142678fc19936a261cdd4b8b3e07071b82a787650867b27df90e93fe` |

The [paired tables](../../docs/src/en/design/tickless.md#guest-density) cover
1–32 VMs (126 clean launches). Across those windows the largest half-RTT
of a selected calibration was 68 µs rounded up; the largest absolute change
in offset estimate was below 67 µs. These affect alignment, not lateness
measured against each guest's own deadline. Use nearest-rank P95.

| VMs | Aligned vCPU schedules/s | Aligned summed vCPU wait (ms/s) | Staggered summed wait (ms/s) | Aligned ≥1 ms late |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 204 / 100 | 0.036 / 0 | 0.021 / 0 | 0 / 0 |
| 2 | 413 / 203 | 0.265 / 0.067 | 0.005 / 0 | 1 / 0 |
| 4 | 845 / 432 | 27.129 / 150.764 | 0.180 / 0.002 | 4 / 0 |
| 8 | 1,648 / 822 | 54.180 / 36.280 | 2.043 / 5.021 | 0 / 0 |
| 16 | 3,292 / 1,624 | 162.693 / 203.832 | 9.844 / 20.352 | 6 / 0 |
| 32 | 6,606 / 3,247 | 753.498 / 597.788 | 54.146 / 6.673 | 92 / 21 |

Pairs are Linux FW / RNGK. No staggered wait was 1 ms late and neither
phase missed a full 10 ms period in the paired steps. Summed run-queue
wait covers the whole window, not just application returns; at 4 and 16
VMs it was higher for aligned RNGK despite lower application P95.

### Host work per scheduled wait at 32 VMs

Divide the sum across all three windows by 19,200 scheduled waits per
condition, without subtracting background activity. These ratios are not
event traces: they do not identify which interrupt caused a scheduling
decision. CPU includes all runner threads. Lateness uses nearest ranks
over the same waits, not a median of window percentiles.

| Phase | Kernel | vCPU schedules/wait | Guest IRQs/wait | Host CPU µs/wait | P99 late (µs) | P99.9 late (µs) | ≥500 µs late |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Aligned | Linux FW | 2.07 | 2.07 | 57.42 | 706 | 2,594 | 1,222 |
| Aligned | RNGK | 1.01 | 1.01 | 34.06 | 555 | 1,025 | 300 |
| Staggered | Linux FW | 2.07 | 2.07 | 55.84 | 92 | 111 | 0 |
| Staggered | RNGK | 1.01 | 1.01 | 33.42 | 34 | 59 | 0 |

The probe leaves timer slack at each kernel's default. Linux 6.12.109
`hrtimer_nanosleep` passes `current->timer_slack_ns` to the timer.
RNGK's [sleep path](../../pvisor-kernel/kernel/core/src/syscall/nanosleep.rs)
sets a managed timeout without explicitly applying that allowance. The
observed latency difference can include timer coalescing policy. Neither
the extra schedules nor the tail differences isolate the accounting tick.

**Unpaired stop:** at 64 VMs Linux FW completed nine windows (idle CPU
64.62 ms/s, aligned/staggered P95 971/88 µs). RNGK reached 61 ready
markers before host memory PSI crossed the stop threshold (0.69%, 19,646
MiB available, no sampled swap-out). No RNGK window started. Retain both
logs separately; do not impute 64 or extrapolate 128.

## Host idle worker follow-up

Local batch `idle-p0.gJNsQW` under `benchmark/vm/.data/`. Same Linux host, release
build command, guest images, static probe and CPU limits as the pVisor
comparison. Only the VMM changed: baseline `e0c0ab07` above versus
`5020957a5a21b2b5157fa2b680fe70919e255d8ca42e10bada879134cff089cc`.
The original tables describe the baseline, not the updated VMM.

One second after `READY`, leave stdin open and sample every runner thread's
`/proc/PID/task/TID/schedstat` fields 1 and 3 over five seconds. Send `Q`
and check `DONE` and normal exit. One VM per build and kernel:

| Thread | RNGK schedules/s before → after | Linux FW schedules/s before → after |
| --- | ---: | ---: |
| `fs worker` | 485.2 → 0 | 485.6 → 0 |
| `vsock reaper` | 10 → 0 | 10 → 0 |
| `fc_vcpu 0` | 0.2 → 0.2 | 5.2 → 6.2 |

The filesystem control thread polled for rescue every 2 ms even with no
second request queue. The vsock reaper checked for stop every 100 ms even
without reservations. Neither poll was a guest tick.

A separate single-VM diagnostic used 100 absolute monotonic sleeps at each
of 2, 6, 10 and 20 ms, first with default slack (50,000 ns), then with
`PR_SET_TIMERSLACK` set to 1 ns. At 10 ms, Linux FW recorded 207 and 208
local timer interrupts (`LOC`), out of 212 and 211 total IRQs respectively.
RNGK recorded 101 total IRQs and 101 timer softirqs in both runs. Counts
include a final wait and 20 ms margins around the window. The extra Linux
interrupts persist under tight slack and are predominantly local timers;
these counters cannot identify the kernel callback that armed them.

For the density check run the unchanged controller with `rust-native` once
per binary in separate directories. Each row compares fresh cohorts, not
the historical results above. Rates use medians of three two-second windows;
P95 pools 600 waits per VM per phase. Pairs are **before → after**.

| VMs | Idle CPU ms/s | Idle vCPU schedules/s | Aligned P95 µs | Staggered P95 µs |
| ---: | ---: | ---: | ---: | ---: |
| 8 | 6.184 → 0.143 | 3 → 3 | 136 → 505 | 25 → 47 |
| 8 (reverse order) | 5.878 → 0.125 | 2.5 → 3 | 316 → 230 | 90 → 50 |
| 32 | 22.924 → 0.329 | 6.5 → 6 | 686 → 894 | 42 → 58 |

The first 8-VM pair ran baseline first. Host I/O PSI `some avg10` peaked
at 4.94% and 2.22% respectively. Retain the higher candidate wake latencies
alongside the reduction in idle CPU. Reversing the order reproduced the
idle improvement but reversed the direction of both latency differences.
At 32 VMs the three idle windows were 25.016, 22.924, 21.533 ms/s
before and 0.253, 0.418, 0.329 after. Under aligned waits host CPU rose
from 108.708 to 123.513 ms/s and 466 → 544 waits were ≥1 ms late.
Staggered CPU rose from 101.932 to 108.682 ms/s and 40 → 3 waits were
≥1 ms late. No wait missed a full period. The idle reduction is consistent;
this is not evidence of an active-workload speedup or latency equivalence.
The host swapped out five pages during the 32-VM candidate run; group swap
and CPU throttling were zero. No larger steps were attempted.
