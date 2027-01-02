# pvisor-kernel: Rust native kernel

An experimental second guest kernel alongside the Linux firmware in `../fw`.
The selected kernel is compiled directly from the trimmed source in this
directory. No kernel repository is cloned or downloaded during a build.
The pVisor VMM, virtio-MMIO devices, virtio-fs root filesystem and guest
supervisor remain the execution architecture. Linux remains the low-level VM
default. Eligible Linux x86-64 image containers prefer RNGK when the binary
includes the typed workspace WAL profile. Automatic selection keeps live binds
and managed volumes on Linux for remote file lock negotiation. See the
[image and storage selection rules](../../apps/cli/README.md#staged-container-binds-linux-only).

The [rootfs WAL roadmap](WAL-ROADMAP.md) covers correctness, data ownership,
publication and recovery in four phases.

## Source layout

- `kernel/`: kernel assembler, syscall/VFS/process implementation and selected drivers.
- `ostd/`: low-level Rust CPU, memory and interrupt framework.
- `osdk/`: local kernel build tooling and allocators.
- `vdso/`: the patched x86_64 and pinned aarch64 userspace ABI helpers.
- `IMPORT.md`, `IMPORT-files.json`, `provenance.json`: original source attribution,
  imported-file hashes and local changes.

ext2/exFAT disk filesystems, DRM/simpledrm, i8042, NVMe, MLS disk,
virtio block/input drivers, RISC-V/LoongArch
architectures, upstream CI/distribution and upstream branding assets are not
imported. The kernel does not scan partitions or register block devices.
Legacy PCI probing is disabled on this MMIO profile.
Confidential-guest default features are disabled.
Root filesystem boot accepts only the `/dev/root` virtio-fs tag and `virtiofs`
filesystem type; other root devices or unsupported filesystem candidates fail.
External initramfs images are rejected. PID 1 is selected by `init=` on the
mounted root, or by the usual rootfs init search when `init=` is absent.
All registered filesystem types are `nodev` in `/proc/filesystems`: a virtio-fs
mount source is a tag, not a path to a block device. Pseudo-filesystems and the
in-memory bootstrap filesystem remain available.

Upstream dependency names, URLs, copyright and license notices retain their
real attribution. The kernel package, runtime selection and diagnostics use
the Rust native kernel identity.

## Build

On Linux or macOS, selecting the host architecture by default:

```sh
mise run kernel -- build --prepare-toolchain -j4
# Cross-build the ARM64 guest on either host architecture:
mise run kernel -- build --architecture aarch64 --prepare-toolchain -j4
```

The kernel shares the main workspace's dated Rust nightly and selected Rustup
home (`RUSTUP_HOME`, when set). `--prepare-toolchain` installs the additional
kernel components and bare-metal target there; toolchain installation is not
stored inside Cargo's `target/` cache. Later builds can omit this flag.
Rust and Cargo dependency acquisition still
need network access on the first build. `--offline` requires those dependencies
to be available locally.
The builder resolves that nightly's executables and places them before host
tools for OSDK and its child processes; a stable Cargo from mise or `PATH`
cannot select the kernel compiler.

Inputs are snapshotted into a fresh content-addressed build directory.
The command prints a bundle directory containing `kernel.bin`, `kernel.json`
and `pvisor-kernel.SOURCE`. The receipt includes source, toolchain, dependency
lock and artifact hashes. Compilation is independent of the main Rust workspace.

## Experimental selection

Linux x86_64/aarch64 and Apple Silicon macOS product builds (CLI, daemon and wheels) compile
and embed this payload alongside Linux firmware. Both use the
existing compressed in-executable kernel storage. No separate kernel files
are installed or needed at runtime.

```sh
export PVISOR_GUEST_KERNEL=rust-native
```

Selection applies to the existing Docker-compatible and Agent VM workflows,
not a separate public execution command. `PVISOR_GUEST_KERNEL=linux` selects
the compatibility path explicitly. See [staged container binds](../../apps/cli/README.md#staged-container-binds-linux-only)
for the automatic workspace selection and its limitations.

Thread creation accepts `CLONE_SYSVSEM` for libc compatibility. No semaphore
undo state is shared: operations that request `SEM_UNDO` fail with `EINVAL`.
`set_tid_address` replaces the current thread's clear-on-exit address, or
cancels the clear when passed null. `clone3` rejects explicit TID selection
and `CLONE_INTO_CGROUP` with `EOPNOTSUPP` before creating a child.
`pipe2`, `socketpair` and `CLONE_PIDFD` reserve descriptor numbers during
user-memory copyout and install the files only after it succeeds. Uninstalled descriptors
cannot be used, closed, overwritten by `dup2`, or inherited by a copied table.
`dup` and `F_DUPFD` reuse the lowest available slot in their allowed range.
Closing the highest descriptor or rolling back a reservation trims trailing
holes; large tables shrink opportunistically below one-quarter occupancy
of the allocated span. The [Linux compatibility kit](../../crates/pvisor-linux-compat/README.md)
checks sparse duplication, `EMFILE` rollback for descriptor pairs, failed
opens without creation or truncation, and partial `SCM_RIGHTS` delivery
with and without `MSG_CMSG_CLOEXEC`.

The guest returns `ENOSYS` for libc's `rseq` registration probe without a
warning. Unknown syscall numbers also return `ENOSYS`, with a warning.
Legacy `clone` ignores `CLONE_DETACHED` unless combined with
`CLONE_PIDFD`. That combination and any `clone3` request with
`CLONE_DETACHED` fail with `EINVAL`. `waitid` reports exits only with
`WEXITED` and preserves them for a later wait when given `WNOWAIT`.
`wait4` always waits for exits and rejects both explicit flags.

An unreaped zombie cannot satisfy a stop-only or continue-only `waitid`.
If there are no other eligible children, the result is `ECHILD`.
Run `mise run linux-compat -- check --filter syscall/waitid`.

### Syscall counts

Set `PVISOR_RNGK_SYSCALL_PROFILE=1` on the host before starting a fresh
Rust native guest. Guest root can then read `/proc/rngk_syscalls`. With the
option off, the file is absent and no counter arrays are allocated.
Each row is a dispatch name and a cumulative decimal count; `OTHER` groups
unknown numbers. Counts include failures, retries and the observer's own
syscalls. They exclude calls completed entirely in user space. The per-CPU
sums are live, not an atomic snapshot. Compare deltas in an otherwise idle VM
and disable profiling for timing runs.

Build `tests/syscall_profile.c` with `cc -static -O2 -Wall -Wextra -Werror`
against glibc. Run `/probe off` without profiling and `/probe` with profiling.
Expect `PROFILE_OFF_OK` and `SYSCALL_PROFILE_OK` respectively. The probe
compares known libc call counts with kernel entries and checks the results
against explicit syscalls. Linux vDSO code reads `CLOCK_MONOTONIC_RAW` from
the second clock data block; RNGK uses the same cycle conversion as monotonic.

### Experimental x86-64 vDSO redirection

The pVisor launcher enables redirection by default for fresh x86-64
Rust native guests with one vCPU. Only `test_utils` builds accept `PVISOR_RNGK_VDSO_REDIRECT=0` to
disable it. SMP uses ordinary entry even with `PVISOR_RNGK_VDSO_REDIRECT=1`. Other explicit
values disable redirection. Ordinary libc vDSO calls are unchanged. Eligible
raw `getpid`, `gettid`, `getuid`, `geteuid`, `getgid`, `getegid` and
`time(NULL)` calls enter the kernel, but return through
stackless Ring 3 continuations in the unused tail of the vDSO text page
instead of invoking the syscall handlers. Everything else keeps normal
dispatch. The hardware transition and both `SWAPGS` instructions remain.

`IA32_LSTAR` initially selects an ordinary entry that never reads gateway
state. Only successful redirect installation on a single vCPU selects
the gateway entry. The kernel restores that choice when restoring the
syscall MSRs. With the ordinary entry, returning to user mode skips
gateway preparation and counter collection.

On one vCPU, after an eligible syscall, the kernel can authorize up to 64
calls from that set for one uninterrupted user run. With interrupts masked,
it checks mapping validity, tracing, stop state, signal queues and saved
signal mask. No peer can change those conditions before the next full trap.
The assembly entry switches RSP to kernel-owned context storage, uses
scratch slots without pushing a frame, and returns directly to the selected
vDSO continuation. An interrupt, exception, miss or exhausted budget returns
through the normal register save and Rust loop. Each user entry rechecks
eligibility. SMP, filesystem tracing and info-level syscall logging retain
the full entry path.

With execution-clock accounting, the gateway uses the same initial KVM
steal version as the enclosing user interval; setup needs no extra TSC
read. Two TSC samples per hit still bracket the entry checks.
Their accumulated cycles are deducted from the user interval before runtime
publication. A KVM steal version change discards the current sample and
forces full entry; previously completed samples still count. This measures
the sampled body, not every cycle at the privilege boundary. Wall-only
guests retain their existing periodic accounting.

The kernel maps a read-only, non-executable identity page in the reserved
gap one page below `AT_SYSINFO_EHDR`. The upper 16 bits of RAX now carry
a byte-swapped offset, not a truncated PID. The lower 48 bits carry the
user continuation. A single stackless stub reads the selected 32-bit word
and jumps back. No user memory supplies credentials to the kernel.

Each thread lazily publishes six words in syscall order above. Records
are readable by everyone sharing that address space, including `CLONE_VM`
peers. They are snapshots, not an authoritative table of live threads.
Issuing writable credentials invalidates that thread's selector, not the
old record: a signal handler can interrupt a pending user load. Fork
installs a fresh page in the child; exec starts a new address space.
There are 170 records per 4 KiB page. When exhausted, new queries needing
a record use normal dispatch until exec; existing records remain usable.
Neither PID nor TID is restricted to 16 bits.

`time(NULL)` computes seconds from the sequence-protected VVAR clock base
and TSC. Both realtime bases include the full fractional boot epoch, just
like the kernel clocks used for file timestamps. Monotonic bases exclude it.
Non-null pointers keep kernel copyout and `EFAULT`. The prototype requires
long-mode SAHF, a low canonical continuation and a clean return context.
Traced callers and pending signals use normal dispatch. Seccomp filters
run before redirection; filtered threads cannot use the repeat gateway. VMAR
changes to the vDSO range revoke redirection until exec. As with direct
vDSO calls, do not concurrently replace mappings while a continuation is
in flight. Signals and sampling can observe an intermediate user PC.

With syscall profiling enabled, `REDIRECT_*` counts are subsets of their
corresponding `SYS_*` entries, not additional syscalls. `GATEWAY_HITS`
counts the subset completed without a full frame. Counts are folded into
the profile on the next full trap, before syscall dispatch. In a fresh
disposable root containing `/etc/hosts`, install the following probe. Build
`vm_api_case` with `--features test_utils` for the off/on comparison:

```sh
cc -static -pthread -O2 -mno-red-zone -Wall -Wextra -Werror \
  guest/kernel/tests/vdso_redirect.c -o "$root/probe"
for mode in off on; do
  PVISOR_GUEST_KERNEL=rust-native PVISOR_RNGK_SYSCALL_PROFILE=1 \
    PVISOR_RNGK_VDSO_REDIRECT=$([ "$mode" = on ] && echo 1 || echo 0) \
    timeout 20 /path/to/vm_api_case --rootfs "$root" --cpus 1 --memory 256 \
    --task-stdio -- /probe "$mode" </dev/null >"$root/../$mode.log" 2>&1
done
```

Expect `VDSO_REDIRECT_OK` in both logs. With profiling and the selector set to `1`,
run `/probe gateway` on one vCPU and `/probe no-gateway` on four vCPUs.
Both must print `GATEWAY_OK`. For timings use `/probe bench`
without profiling, with and without redirection. The probe uses the same
binary for libc `time`, raw `SYS_time`, all six raw identity queries,
alternating PID/TID and an ineligible `getppid` control.

### Measuring syscall entry costs

On Linux x86-64 with KVM, use the same source snapshot for the native
`vm_api_case` and `bundle` below. The test needs the matching build tree's
`source/vdso/redirect.bin`, a static glibc toolchain and Linux KVM headers.
Choose four allowed physical cores and a fresh output directory.

```sh
taskset -c 2-5 python3 guest/kernel/tests/syscall_cost.py \
  --binary /path/to/vm_api_case --bundle /path/to/bundle \
  --output target/syscall-cost
```

The first table comes from a separate one-vCPU KVM fixture. It checks CS
at the beginning of each run and the result of every iteration. A and B
measure a function and a hot read-only load. C contains a fixed-return-PC
and flags check. D adds a SWAPGS pair. E adds a stack switch and register
spills/reloads. F adds two TSC samples and local accumulation, **not** the
RNGK accounting implementation. A separate stackless model uses the actual
identity continuation with a fixed kernel-owned target and slot. The fixture
has no competing tasks, asynchronous work, tracing or mapping changes.
Its entry points cannot be selected by an RNGK application. Times include
loop overhead; a hot load can overlap the loop. Each of 16 balanced rounds
uses 131072 iterations per case after warmup.

The second table uses the actual RNGK entry code and 256 MiB single-vCPU
VMs. The same binary runs with redirection on (G) or off (H), and either
wall-only or tickless timers. Each arm first checks redirect counts in a
separate profiled VM, then warms up without profiling. All 24 permutations
of the four arms run in fresh VMs. `samples.json` stores the measurements.
The tickless contrast includes timer policy as well as accounting. Do not
subtract fixture times from RNGK measurements to attribute individual
kernel functions, or treat the stackless model as a safe production path.

### Root filesystem trace

Set `PVISOR_RNGK_FS_TRACE=1` on the host for a fresh native VM. This is
independent of syscall counts and `PVISOR_FS_PROFILE`. Capture host stderr
to `host.log` (prefer a regular file). At the end of a short workload,
copy `/proc/rngk_fs_trace` as guest root to `guest.bin` without text
conversion. Its first read seals the per-CPU buffers, not an atomic cut
across CPUs. Let the VM exit normally to flush the host record. Use one
VM per directory. Run `python3 guest/kernel/tests/fs_trace.py DIRECTORY`
to produce `joined.json` and a per-opcode summary.

Guest records are four little-endian u64 words: monotonic ns, request ID,
TID, and `(cpu << 48) | (kind << 32) | detail`. Kinds 1/2 mark syscall
dispatch entry/return, 3/4/5 FUSE submission/completion/waiter return,
6 interrupt drain, 7/8 switch out/in and 9 wake enqueue. Detail holds
the syscall number, opcode or wake target where applicable. A kind-0
trailer stores the CPU's dropped count in the request ID word. Each CPU
gets `min(8192, 32768 / vcpus)` records including its trailer. The host
retains the first 32768 handled requests and counts overflow separately.
Only `/dev/root` FUSE IDs are joined. No paths, data or syscall arguments
are recorded. Disable tracing for throughput measurements.

Host service time covers request handling, not queue wait or used-ring
publication. Host and guest have independent time origins: compare
durations; never subtract absolute timestamps across clocks. A waiter
return need not follow a context switch. Async requests may have no
waiter, and a snapshot may split a syscall or request. Inspect dropped
counts before interpreting missing events.

To verify correlation and metadata requests on Linux x86_64/KVM:

```sh
out=$(mktemp -d "$PWD/target/fs-trace.XXXXXX")
cc -static -O2 -Wall -Wextra -Werror guest/kernel/tests/fs_trace.c -o "$out/probe"
for n in 1 4; do
  python3 guest/kernel/tests/fs_trace.py --binary /path/to/vm_api_case \
    --probe "$out/probe" --cpus "$n" "$out/run-$n"
done
```

### Native guest devices

On Linux x86_64/KVM, pVisor enables the Rust guest's virtio-MMIO balloon
reporting queue by default. Set `PVISOR_DIAG_NATIVE_FREE_PAGE_REPORTING=0` to
disable it. The allocator offers
newly coalesced, aligned 2 MiB blocks when at least 8 MiB appears free.
Boots without a WAL window reserve one block at a time. With `pvisor_wal_window=1`
the allocator can hold up to 24 reservations, including producers and
all blocks in the one in-flight chain. Each additional immediate offer
charges 2 MiB per reservation against one twelfth of the current free
estimate. A full queue skips new offers. Returning a completed block
does not enqueue it again.

On x86_64 WAL fork boots with multiple CPUs, the kernel tracks frame
references held by pending TLB reclamation callbacks. At 1,024 references
(4 MiB at 4 KiB per page), each CPU entering user mode reports a quiescent
state after the normal atomic-context check. Remote flushes can hold
duplicate references, so this threshold estimates pressure rather than
unique resident bytes. The extra reports stop below the threshold.
The TLB flush order and RCU grace-period requirements are unchanged.

Both independent and fork-enabled root WAL boots record candidates in
a bitmap indexed by guest physical address, one bit per 256 KiB. The
reporting worker allocates it once from the boot memory map. A 10 GiB
address span uses 5 KiB, including holes. If allocation fails, immediate
reporting remains available.

With at least 16 pending regions the worker waits for 5 ms of quiet and
admits up to 40 MiB per slice. Smaller backlogs use 200 ms and 4 MiB.
Below 8 MiB free the worker waits 200 ms before rechecking pressure.
Each failed 256 KiB reservation can be tried in 64 KiB quarters, each
failed quarter in 32 KiB halves. Attempts and successful reservations
are bounded as described in the [frame allocator](osdk/deps/frame-allocator/README.md).

Budget exhaustion, new activity, runnable work, pressure or an immediate
reservation pauses the scan. The next quiet interval resumes at the
unfinished piece, even if no new hints arrive. The worker sleeps
without a timer once the backlog drains.

Hints can become stale. The reporter first tries to reserve
the entire aligned block from one pool. On SMP it can also try two
CPU-local locks without waiting. It skips busy pairs, gaps and blocks
requiring more than two pools. Up to eight reserved idle blocks share a
single virtio request. All remain unavailable to the allocator until
the device returns the chain. Immediate reports still use a single
2 MiB descriptor and a separate byte budget. The existing freeze protocol
covers both kinds of requests. Reported bytes need not equal host PSS
savings.
The allocator defers the reporter wake to a softirq: waking a task can use
the heap, including when the freed frame came from a heap slab.
Linux firmware does not receive this setting.

For a KVM check, build `vm_api_case` with the native bundle as described under
[KVM memory acceptance](#kvm-memory-acceptance), then run:

```sh
cc -O2 -static guest/kernel/tests/free_report_guest.c -o target/native-report-guest
python3 guest/kernel/tests/free_report.py \
  --binary target/debug/examples/vm_api_case --guest target/native-report-guest \
  --require-reclaim
```

The probe checks that reallocated anonymous memory is zero and a separate
live mapping keeps its contents. `--require-reclaim` checks for an incremental
PSS drop on the single-vCPU fixture with THP disabled for that child via
`PR_SET_THP_DISABLE`. Both arms retain the same guest RAM layout. Host PSS and anonymous
huge-page residency are not a guaranteed discard quota.

Selection never downloads, compiles or reads an external kernel at runtime.
Set `PVISOR_GUEST_KERNEL=linux` to return to Linux. If a standalone Cargo
build did not embed this payload, explicit Rust selection fails rather than reading a bundle
or falling back to Linux.

The build script validates the metadata, boot addresses, size and SHA-256
before embedding bytes. Product builds always prepare both kernels; there is
no user-facing bundle-path configuration and no build-time kernel choice.
The runtime selector does not affect which payloads are included in a product.
The combined product firmware receipt retains both payloads' source identities.
`--firmware` cannot override the Rust native payload; it is rejected for this
selection instead of loading a file or falling back to Linux.

The profile excludes EFI, TEE and durable snapshots. Linux x86_64 KVM also
supports [experimental OCI live fork](../../crates/pvisor/README.md#experimental-rust-root-wal-live-fork)
with a synchronized WAL root and one or two vCPUs. The checkpoint encoding
is host-only. The guest keeps its existing WAL offsets and wire format.
Linux x86_64/KVM accepts **1–64 vCPUs**, with at least **16 MiB**
or **1.5 MiB per vCPU rounded up**, whichever is larger. That is 16 MiB for
1–10 vCPUs, 17 MiB for 11, 24 MiB for 16, 48 MiB for 32 and 96 MiB for 64.
These are launch limits, not a guarantee that an arbitrary workload fits.
The MADT lists each configured vCPU; the kernel reports the scheduling CPU
through both `getcpu(2)` and the Linux vDSO.
New processes and threads inherit the creator's CPU affinity mask. A mask
change moves an excluded queued task, redirects a sleeper's next wake,
or forces a running task through a context switch before migration.
Normal user threads can wake on an allowed idle CPU when the previous CPU
is busy. On entry to idle a CPU can pull one eligible fair task from an
overloaded peer. Neither path automatically moves RT or kernel threads.
Policy changes update queue membership and weight under the owning queue
lock; only the previous CPU's switch completion releases a running task
for migration. Equal virtual runtimes are ordered by enqueue ticket.
A fair task that voluntarily yields with a queued peer gives up any lead
over the first peer. A local wake can request a reschedule for a sibling
thread of equal non-idle weight if it is not ahead in virtual runtime and
no other non-idle contender is queued. Equal-weight wakeup preemption applies
only to user threads; background kernel workers remain behind an equal-weight
running task. Selection still uses the runqueue;
this does not transfer the caller's remaining time slice.
Remote affinity callers join the target thread's current handoff and are
woken after the destination is committed or the task has gone to sleep.
On x86 KVM the BSP sends INIT and one SIPI, then waits for all configured
CPUs to report online. A missing CPU fails startup rather than reducing the
guest's CPU count. Other x86 APIC platforms retain the timed startup sequence.
In x2APIC mode an IPI is one ICR write, without error-status or delivery
polling.
Remote calls notify on an empty-to-nonempty queue transition. Each interrupt
detaches up to 16 callbacks, executes them outside the queue lock and publishes
each FIFO completion before running the next callback. Waiters track their
last ticket per CPU. Remote rescheduling uses a separate coalesced flag.
Linux aarch64/KVM and macOS aarch64/HVF still require one vCPU and at least 256 MiB.
ARM64 uses the existing RAM base `0x80000000`, an Image/header entry at
`0x80200000`, FDT in `x0`, GICv3, the architectural timer and PSCI.
The Image header branches to `_start`; entering the ELF `_start` directly
does not establish the link register required by its load-address check.
The VMM copies the image into ordinary guest RAM and reserves the FDT tail.
Linux ARM KVM hosts without GICv3 fail explicitly for this kernel.
Captured task streams use raw virtio-serial character devices, separate from
the primary TTY. PID 1 discovers their names under `/sys/class/virtio-ports`.
Control sends poll the completion cursor and only synchronize with the device
when consuming a completion.
The separate AF_VSOCK stream transport returns `EPIPE` without raising
`SIGPIPE`. It accepts `MSG_NOSIGNAL` on sends without logging a warning for
each supervisor reply. Other unsupported send flags still trigger a warning.
The default console is `hvc0`; `console=ttyS0` selects a serial console when
available. `/dev/console`, `/dev/tty` and PTYs remain available. Graphical VTs,
framebuffer devices and evdev are not built. An unsupported or unavailable
console fails initialization.

After the system console is registered, warnings and less severe log records
go only to that device. Earlier records, errors and more severe messages
still reach all registered consoles, with early output as the fallback
when none are registered. The default warning threshold is unchanged.

The guest supervisor can configure the virtio Ethernet device's IPv4 address,
netmask and on-link default gateway through socket ioctls. These operations
require `CAP_NET_ADMIN`; arbitrary route entries and device selection via
`SIOCADDRT` are unsupported.
`/proc/net/tcp` exposes IPv4 listeners; it does not enumerate established
connections or provide real queue and timer statistics.

IPv4 TCP and UDP wildcard binds reserve the same port on loopback and
the optional virtio NIC. A conflict releases all partial reservations.
Calling `listen` without `bind` reserves a wildcard ephemeral port. A single
TCP backlog accepts both interfaces; each connection uses its ingress NIC
and reports the destination address. UDP queues are per interface, share
readiness notifications and use the route to the peer for replies.
Run `tests/inet_wildcard.py <guest-ipv4>` inside a bridged Python guest
to exercise both interfaces, conflicts, rollback and mapped TCP clients.
If a UDP packet queue cannot be allocated, bind (including an implicit
bind on connect or send) returns `ENOBUFS` and releases the port on all
interfaces. Run `python tests/udp_pressure.py` inside a disposable 64 MiB
RNGK guest to exhaust the queues, retry the same bind and exchange a datagram.

TCP `IPV6_V6ONLY` must be set before binding. An IPv6-only wildcard
listens on `::1`, the sole IPv6 interface address, independently of IPv4.
Without that option, `::` provides an IPv4 wildcard listener, not a
simultaneous native IPv6 listener. IPv4-mapped TCP destinations use IPv4
routing and port reservations; the IPv6 caller sees mapped addresses.
IPv6 UDP wildcard binds remain unsupported.
A zero-length write to an open TCP stream returns zero even in nonblocking
mode. Socket errors such as `EPIPE` after write shutdown still take precedence.
`FIONREAD` returns the unread TCP payload length without consuming it,
including on mapped connections. Listeners return `EINVAL`; experimental
direct vsock/ring streams do not implement this ioctl.
TCP connections inherit `SO_REUSEADDR` when they enter the listener backlog.
After the listener closes, a new reusable bind can coexist with reusable
accepted connections, including those in TIME_WAIT. Address reuse does not
allow a second bind over a live listener or overlapping listeners.
An empty UDP datagram is a queued packet even when no payload bytes are
pending. It is readable without a subsequent send. See the
[socket lifecycle probes](../../crates/pvisor-linux-compat/src/linux/syscall/socket/lifecycle.rs).
TCP and UDP port zero request an ephemeral port without requiring
`CAP_NET_BIND_SERVICE`. The IP privilege threshold defaults to 1024.
Guest administrators can set `/proc/sys/net/ipv4/ip_unprivileged_port_start`
between 0 and 32768. The Docker runtime sets it to 0 for named networks;
this does not change vsock or host port permissions.
If local unicast delivery finds no receiver for a connected UDP peer, the
send succeeds and `poll` reports `POLLERR`. The next `SO_ERROR`, receive
or send consumes `ECONNREFUSED`. This lets resolvers fail promptly when
no local DNS server exists. This path does not process remote ICMP errors.

Child exit notifications carry PID, real UID, `CLD_EXITED` or `CLD_KILLED`,
and exit status or signal number through `SIGCHLD` and `signalfd`. This lets
util-linux `script` reap the inner shell and return control to its caller.
Closing the last PTY master reference detaches the controlling session
and sends its leader `SIGHUP` and `SIGCONT`. A blocked slave read wakes
with `EIO`; subsequent reads see EOF. This lets PTY wrappers finish when
the child is still waiting for terminal input.
`poll` and `ppoll` combine wakeup interests for repeated references to
one endpoint, including duplicated descriptors. Each entry still returns
only its own requested events and mandatory error or hangup flags.
Connected UNIX stream and sequenced-packet pairs support unprivileged
`SCM_RIGHTS` handoff to a different pair. A pair holding socket rights
cannot itself be in flight. Nested transfers, unconnected sockets and
datagram carriers still require `CAP_SYS_ADMIN` for passing these sockets.
The kit's `syscall/sendmsg` cycle and `MSG_PEEK` checks run after dropping
privileges in an isolated RNGK child.
UNIX sockets expose `SO_DOMAIN` and `SO_PROTOCOL` for applications
reconstructing a socket from a received descriptor. `/proc/<pid>/task`
reports two directory links plus one per thread, so applications can
check for a single thread before forking.
`MSG_DONTWAIT` on receive makes one attempt without changing the
descriptor's blocking mode, including when draining route netlink events.
Run `mise run linux-compat -- check` for port conflicts, TCP round trips,
unprivileged binds, `signalfd` versus `waitid` and PTY hangup.
`ShellCompatibility.test_bash_readline_and_interrupt` needs Python,
Bash and `/proc`. It checks job control, Ctrl+C, cursor editing and Ctrl+D in a PTY.

For application-level comparisons, run `python3 -B /probes/interactive_apps.py -v`
under a 45-second host timeout in each disposable Docker, Linux FW and RNGK
environment. Use matching Bash, tmux (3.4 tested), Vim, less, util-linux `script`, coreutils and
terminfo, a `C.UTF-8` locale and writable `/dev/shm`. No host TTY is required.
The tmux cases create a private server and check the rendered pane and
the shell's `stty -g` state after the interaction. Cases cover Vim resize
and saved bytes, less search and navigation, tmux split and resize, and
background jobs stopped by terminal reads or `stty tostop` writes.

For byte-level PTY comparisons run `mise run linux-compat -- check --filter devfs/ptmx`.
Each case creates its
own PTY and checks bytes in both directions, canonical editing and EOF,
mode changes, nonblocking reads, `SIGINT`, `SIGTSTP`, `SIGWINCH`, `SIGTTIN`
and `SIGTTOU`. In packet mode a slave `TCSAFLUSH` reports `TIOCPKT_FLUSHREAD`
to the master, including when no settings change. See the
[terminal lifecycle probes](../../crates/pvisor-linux-compat/src/linux/tty/lifecycle.rs).
It checks that stopped reads and writes resume without lost or duplicated
bytes and that blocked or ignored job-control signals do not stop the job.
It covers nonzero `VTIME` deadlines but not host CLI forwarding.

The [direct IPv4 stream probe](../../crates/pvisor-vm/README.md#experimental-direct-ipv4-stream)
exercises one host-paired IPv4 tuple over an internal virtio stream. It leaves
the application socket family and addresses unchanged and does not enable
direct routing for ordinary workloads.

The virtio stream driver notifies the device once per ready send burst and
once after replenishing a receive burst. It does not wait for additional
payload to fill a burst. Standalone control submissions still notify
immediately, subject to the device's notification suppression flag.

### Single-vCPU idle handoff

On Linux x86_64/KVM, opt in through `VmConfiguration::guest_idle_handoff`.
The embedded guest uses ABI v2 only with one vCPU; Linux-specific compaction
policy and SMP are unsupported for this guest. In idle, the APIC uses a
one-shot for the earliest pending guest timer. Host offers are capped at five
seconds. Elapsed time still advances from the TSC. Device interrupts can wake
the guest earlier. The handoff is independent of [tickless](#single-vcpu-tickless).
Clock reads on x86 interpolate from the TSC, including both coarse clocks
at millisecond resolution. Clock maintenance adds no idle deadline. Pending
guest timers still shorten offers, including the load-average timer at about
five seconds. Offload requires more than one second remaining by default.

On KVM with MSI injection, the guest registers a dedicated APIC wake vector
before enabling event-driven acquisition. The host sends one interrupt on arm
so a guest already in `HLT` can offer promptly; the interrupt grants no lease.
Steady-state unarmed idle needs neither probe-only wakeups nor PIO probes.
Without the negotiated extension, ABI v2 retains a
50 ms probe retry. Without opt-in, the guest does not offer a host lease.
The VMM parks the vCPU on an accepted offer until wake or claim. A claimed
pause requires explicit Host resume; the offer does not reclaim RAM.

The hardware fixture exercises arming after the guest blocks, claiming the
lease, revoking on virtio input while explicitly paused, and resuming on the
guest timer. It verifies both monotonic clocks advance across that wait and checks that a
long idle offer admits file-backed RAM offload at the default threshold.
Build with the native bundle embedded and run:

```sh
mkdir -p target
cc -static -O2 -Wall -Wextra -Werror guest/kernel/tests/idle_handoff.c \
  -o target/pvisor-native-idle-guest
export PVISOR_BUILD_NATIVE_KERNEL_BUNDLE="$(mise run kernel -- build -j4)"
PVISOR_CASE_IDLE_GUEST="$PWD/target/pvisor-native-idle-guest" \
  mise run test -- pvisor-vm -- --test native_idle_handoff --run-ignored only
```

### Filesystem transport

On writable passthrough volumes `fallocate` with mode 0 or `KEEP_SIZE`
uses the open FUSE handle, including for `O_DIRECT`. Allocation does not
overwrite existing bytes. A server without this operation or a staged WAL
file returns `EOPNOTSUPP`; the guest does not simulate allocation with
`truncate`. Run `tests/volume_allocate.py /data` inside a disposable Python
guest with a writable managed volume at `/data`.

Each VirtioFS instance holds its anonymous device ID until the filesystem
is dropped. This keeps WAL upper files distinct from lower files even when
their published inode numbers overlap. Run `mise run linux-compat -- check
--filter virtiofs/root` to compare the root and an independent read-only share.

The immutable Image Pack index accounts regular files in 4 KiB units and
reports zero data sectors for directories and inline symlinks, matching the
host projection. A live merged overlay directory reports one link rather
than exposing the upper layer's partial subdirectory count.

For the experimental unpacked OCI lower (PVIOCIM1), the 32-bit field at byte 56 holds the
imported sector count and the field at byte 60 must be zero. An unmapped immutable
object can satisfy read and readv through reusable FUSE reply buffers
without instantiating a page cache per file. Short initial ranges can use
the mount's reclaimable 8 MiB prefix cache. A mapping still faults through
the normal VMO and later reads reuse it. The old PVIMETA1 path retains
its original caching and packed frame rules.

Linux Rust native writable passthrough devices can negotiate two independent
optimizations. Neither changes queue topology, mutation ordering requirements
or the caller's metadata TTL. Managed filesystems, shared memory windows,
read-only attachments, OverlayFS and WAL retain their existing paths.

- Only `test_utils` builds accept `PVISOR_VM_FS_ADAPTIVE_METADATA=1` for LOOKUP routing (device bit 9).
  A path walk across parents prefers the submitting TID's lane. Repeated
  lookups in one parent prefer its inode lane. The last parent is a lane
  hint, not an identity check. At most four queues are probed without
  waiting for locks; busy queues and queued descriptor waiters are skipped.
  With no idle candidate, the inode lane handles normal descriptor admission.
  GETATTR remains on the data lane. No in-flight request is migrated.
- The private data grant (bit 10) requires a caller-declared private writable attachment with
  nonzero metadata TTL, guest cache, no virtual directories, no host
  writeback and `AUTO_INVAL_DATA`. A successful GETATTR can certify clean
  buffered reads and `SEEK_END` across TTL expiry, never `stat`, permission
  checks or path resolution. A device-wide generation advances before
  OPEN, CREATE, SETATTR, WRITE, FALLOCATE or COPY_FILE_RANGE. Grants cannot
  be issued or reused during these requests, including failed operations.
  Exposing a file VMO permanently excludes it from this fast path.

Ordinary shared roots retain synchronous validation. For clean, unexposed
pages a changed ctime also invalidates data when an outside writer restores
mtime. This is a change detector, not a writer lease: it cannot distinguish
changes that leave all timestamps and size identical. It does not add
coherence for concurrent mapped writers.

The [inline metadata path](../../crates/pvisor-vm/README.md#virtio-fs-并发与冻结契约)
negotiates device feature bit 23. An idle ordinary queue can use bit 31 in its
MMIO notification value for `LOOKUP` or `GETATTR`. The guest checks the used
ring on return and waits for the ordinary IRQ if the worker owns the request.
On eligible Linux x86_64/KVM shares it defaults on for single-vCPU guests
or a single ordinary queue. On SMP, bit 25 enables synchronous foreground
`GETATTR`; bit 26 also enables `LOOKUP`. Other operations keep parallel workers.

Eligible mutable passthrough roots use bounded polling on both single-vCPU
and SMP boots. Only `test_utils` builds read `PVISOR_VM_FS_QUEUE_HANDOFF`
for the comparisons below. SMP snapshot
profiles retain ordinary notifications. The queue lock serializes admission,
polling and interrupt rearming. A busy queue, hiprio request or `FSYNC` keeps
the interrupt path. The host must have at least two distinct physical cores
available. With `auto`, a request after an idle gap still uses inline metadata
when available, or ordinary worker notification. Closely spaced requests on
the same queue can instead poll the used ring briefly; repeated misses back
off. The poll samples only the used cursor. The guest rearms interrupts before
the synchronized completion read. On an `auto` miss, eligible metadata can
still complete inline if no worker has claimed it. `0` disables handoff; `1`
forces the bounded polling policy, not hardware eligibility. Neither mode
buffers writes across syscalls. See the
[transport contract and measurements](../../benchmark/evidence/README.md#queue-handoff).

When descriptors run out, submitters queue in FIFO order. A completion
wakes only the head if its full descriptor chain fits. Submission or a
WAL admission timeout hands remaining space to the next waiter. A small
request can therefore wait behind a larger one that needs more descriptors.

Ordinary FUSE descriptor admission and completion waits each have a
120-second deadline. An admission timeout removes the unsubmitted waiter
and reports `ETIMEDOUT`. A completion timeout invokes guest failure
poweroff: the device may still own DMA into locked pages, and the driver
has no reset acknowledgement. This is not a retry or a final filesystem
sync. These deadlines cover guest waits, not time spent inside a synchronous
Host MMIO handler. WAL transport uses its own deadline and generation rules.

**IRQ read-to-ack.** For a Rust native guest on Linux x86_64/KVM, the VMM
offers private virtio-fs feature bit 22 under the MMIO vendor ID `pVis`
(little endian). Without negotiation, the guest uses ordinary IRQ handling.
Only a modern x86 MMIO filesystem
driver that selects the bit and completes `FEATURES_OK` and `DRIVER_OK` uses
the private register. Other devices, PCI, and older hosts/guests keep their
normal interrupt protocol. [Linux firmware](../firmware/README.md#linux-virtio-fs-notifications)
negotiates the same transport. Native-kernel snapshots remain unsupported.

One aligned 32-bit read at MMIO offset `0x1fc` atomically takes the pending
causes before callbacks: bit 0 drains used rings, bit 1 signals a config
change, both dispatch both, and zero dispatches neither. The ordinary
`InterruptStatus` read remains observational and `InterruptACK` still works.
The private read does not clear causes before activation, after failure or
after reset; reset requires fresh negotiation. The producer still publishes
the used entry, sets the cause and signals irqfd. A cause arriving after the
take remains pending for its IRQ; a delayed pulse can find nothing to do.
Interrupt-controller EOI, queue notification suppression and FUSE replies
are unchanged. This removes one synchronous MMIO access per handled fs IRQ,
not one IRQ per write. It does not buffer writes or poll the CPU.

Path-based `stat`, `lstat`, `newfstatat` and default-sync `statx` can reuse
attributes obtained for the final inode during that lookup. If none were
obtained, or `statx` specifies `AT_STATX_FORCE_SYNC` or `AT_STATX_DONT_SYNC`,
the kernel uses the resolved path's normal metadata operation. Mount IDs
still come from the resolved mount. This does not extend TTLs, change
directory search checks or change descriptor-only queries.

In directories that revalidate positive entries, inserting a cached name
above a soft target of 1,024 entries checks at most two candidates for
reclamation. A successful removal moves the newest name into the vacated
slot. The next insertion probes that slot again, advancing after 32 removals
or immediately past a protected entry. A stream of one-use names therefore
does not cycle through the entire resident set on every pass.
Virtio-fs drops negative entries or unused metadata-only entries
with expired entry TTLs; it does not issue sibling `LOOKUP`s to prune.
Live paths, mountpoints, page caches and inode extensions such as watches
can keep a directory above the target. Lookup of the requested name still
uses the filesystem's normal revalidation rules. Dropped inodes release
their full lookup counts outside VFS locks: a mount queues the first
release immediately and groups pending releases into batches of up to 128.
The [directory-cache
comparison](../../benchmark/evidence/README.md#filesystem-workloads) separates
first traversal from repeated scans of a working set larger than the cache.

`getcwd()` follows a renamed working directory. Removing it or replacing
it with another directory makes `getcwd()` return `ENOENT`, even if the
same name is recreated. The VFS records removal on the directory entry
without a new lookup or metadata request on each `getcwd()`.

With explicitly immutable lowers and a guest-exclusive upper, virtio-fs can
import positive entries with `READINDEX` when DAX and host writeback are off.
Fresh Linux-hosted overlays can also qualify through [stable namespace
leases](../../crates/pvisor-vm/README.md#guest-目录镜像).
Four distinct successful host lookups in a directory
admit a 16 KiB page. A hit and at least three quarters consumption can admit
one continuation of up to 512 KiB. Each mount retains at most one such image.
Already imported entries can revalidate matching live dentries in the same
directory, credential context and request generation. Guest requests that
may change names or attributes invalidate that generation. Directory search
permissions still run through VFS; unimported names, negative lookups and
userspace enumeration use ordinary FUSE. Imported attributes do not extend
ordinary inode TTLs. Test builds with `test_utils` can disable the protocol with `PVISOR_VM_GUEST_CACHE=0`.
Rust native virtio-fs selects the existing READINDEX (24) and immutable lazy
OPEN (27) wire bits in its device allowlist, not as generic legacy features.

An eligible rootfs WAL stage targets `guest usable RAM / 32` of clean pages
and can borrow up to a total of `guest usable RAM / 8`. Admissions and
buffered reads trim borrowed pages when free memory falls below
`guest usable RAM / 8`. These budgets scale with the guest memory size rather
than a fixed byte ceiling. Reclaim is bounded and skips busy pages; this is not
an allocator guarantee or a periodic scan. The transfer window is separate.

With free memory above the reserve, ordinary trimming gives frames with
references outside the cache slot a second chance while the tracked queue
fits in one quarter of guest usable RAM. This threshold allocates no memory
up front. A reference can also belong to a transient reader. Each admission
in this mode checks at most the number of new pages plus one, avoiding
repeated scans of mapped pages. At or below the reserve, or over the queue
limit, ordinary trimming can evict mapped pages again. Fault-driven reclaim
and explicit discard retain their existing behavior.

Dropping a WAL mapping schedules a per-mount pass after 250 ms. This batches
teardown of many mappings without taking the cache lock during unmap. A
worker checks at most one queue length in batches of 128 pages, skips busy
and referenced frames, and stops at the ordinary clean-page ceiling. Splits,
other mappings and pending TLB flushes can leave references, so the delay
does not guarantee reclamation by a particular deadline.

To check private mappings across fork and reclaim without a subsequent WAL
write, run `python3 wal_mapped_reclaim.py` from a writable WAL directory in
a quiet disposable RNGK guest with at least 2 GiB of RAM. The script is in
`guest/kernel/tests/`. It checks page contents after reclaim and samples
`MemAvailable`, which includes unrelated guest activity.

Refaults read released bytes in the shared prefix locally and outstanding
bytes from the guest queue. Within one read batch, adjacent file extents in
forward log order can share a request of at most 64 KiB including up to 12.5%
extra framing or intervening bytes relative to the payload. Only payload bytes
reach the file pages.

After two consecutive single-page refaults on the same file, a mount-local
window can fetch 2, 4, then up to 8 pages of staged spool data in one request.
This is synchronous read-ahead, not a background worker. The window holds raw
immutable journal bytes, not file pages. Each miss resolves the current extent
before using it, including after truncate, overwrite or unlink. The window
does not grow on fragmented pages, holes, low free memory or lock contention.
An unsuccessful speculative read falls back to demand I/O; an unconfirmed
DMA timeout still stalls the generation.

For the WAL root's pinned lower, OverlayFS reuses lookup attributes while
checking whiteouts. A nonempty, single-link regular file from a single lower
can store its projected inode number in the merged directory snapshot.
Resuming an invalidated snapshot retains its cookies and resolves projected
identities again. Upper entries, hard links and mutable layers keep their
ordinary identity rules.

When an internal scan of that lower fits in one nonempty `READDIR` page,
the mount remembers the last such directory in its request scope and avoids
opening a new `READINDEX` window there. Wider scans and unscanned directories
retain demand-based admission. This hint neither caches names nor changes TTLs.

### Versioned workspace

`mapped_stage` advertises support for the `pvisor-stage` virtio-fs tag
and the `pvisor_stage_index` length parameter. The device uses the existing
read-only index slot instead of a root WAL image. Ordinary views use `PVIOCIM1`.
`stage_inodes` adds `PVSTGIM1` for FIFO and socket nodes and regular-file
user attributes. Only the stage tag accepts it. Regular records use bytes
48–55 for a string-relative offset and length. Each attribute contains two
little-endian u16 lengths followed by the name and binary value. FIFO buffers
and socket connections are not part of the index.
A pinned view uses local metadata, directory, negative lookup
and symlink operations. Object reads use the reserved read handle. No guest
operation selects a host path or a different revision. See the `rngk_stage`
probe in `crates/pvisor/README.md` for the guest acceptance workflow.

`stage_wal` also permits `PVISOR_STAGE_WAL=1` with the same versioned
WAL ABI. A fresh guest can mount the pinned view under a private OverlayFS
upper without entering a new root. The guest's WAL stream and host-side
durable store are separate: a local write is not a durable acknowledgement.
`tests/stage_stress.py` checks fresh writer, reader and original view VMs
in sequence. It bounds runtime, checks host memory, disk, load and PSI, and
stops on the first failure. It does not measure steady-state device IOPS.

### Immutable lower data in the Rust guest

Linux-hosted Rust guests automatically use the
[immutable-data OPEN protocol](../../crates/pvisor-vm/README.md#independent-immutable-lower-data-objects)
on eligible overlay files. Neither an immutable rootfs nor an entirely immutable
workspace is required: read-only files from an immutable physical layer or a
pinned stable content provider qualify even when another layer is live.
Every open still resolves the merged name on the host. Only a read-only handle
with an immutable object receipt gets a separate fixed-size guest page cache.
Reads and file-backed faults use that backing even after copy-up, truncation,
replacement or unlink. Shared writable mappings are denied; private mappings
use copy-on-write. Adjacent misses in the existing read-fault window can share
one FUSE request. A fallback open uses the ordinary inode path, not previously
retained immutable pages. The option does not change shared-directory TTLs,
write acknowledgement, stage recording, or who may apply changes.

Buffered reads of an immutable object can submit two 62-page requests
before waiting for the batch, subject to descriptor availability. The
object's fixed EOF bounds the last request. A short success is an I/O
error, not a zero-filled hole. Ordinary files retain variable-length reads.

After the last open or mapping closes, each mount may retain up to 1024
objects, with a resident-page budget of `guest usable RAM / 8`, scaling with
the guest memory size rather than a fixed byte ceiling.
Empty caches and objects larger than the budget in resident bytes are not
retained. Reopening an evicted object refetches bytes through the new handle.
This is a bound on **idle data pages per mount**, not on active mappings or
total VM memory. Only `test_utils` builds accept `PVISOR_VM_GUEST_CACHE=0` to disable the guest data protocol.
Plain mutable passthrough and unqualified bind mounts are unchanged.

### Wall-clock deadline diagnostic

Wall-clock timer queues request their earliest APIC deadline instead of
being scanned by the scheduler tick. The idle loop uses that same hardware
deadline. Runqueue changes arm a one-shot preemption deadline when there is
competition. Work queues wake local workers first, then eligible idle peers.
Unrestricted normal work requests parallel execution up to the pool CPU count.
High-priority signal bursts notify one worker and request a stall check rather
than waking a worker on every CPU for the same receiver.
The monitor starts missing workers according to queued demand and checks
for stalls every 100 ms while work remains. Each activated CPU retains one
worker per pool without an idle timer. Extra workers retire after one second
of inactivity if no eligible work remains.
The wall-only diagnostic
keeps the 1 kHz tick while busy for CPU-time accounting and POSIX CPU-time timers.

To compare the periodic and wall-only modes, use the same native-enabled
`vm_api_case` on Linux x86_64/KVM:

```sh
root=$(mktemp -d "$PWD/target/wall-deadline.XXXXXX")
cc -static -pthread -O2 -Wall -Wextra -Werror guest/kernel/tests/wall_deadline.c -o "$root/probe"
for mode in periodic deadline; do
    mkdir "$root/$mode"
    cp "$root/probe" "$root/$mode/probe"
    PVISOR_GUEST_KERNEL=rust-native PVISOR_DIAG_NATIVE_TIMER="$mode" \
        timeout 20 target/release/examples/vm_api_case \
        --rootfs "$root/$mode" --cpus 1 --memory 256 -- /probe "$mode"
done
```

The fixture verifies deadline replacement, cancellation, periodic timerfd
and futex timeouts. It checks that idle hardware interrupts and busy timer
softirqs decrease without removing the busy-time tick. The final 256 samples
measure wake lateness relative to a 200 µs timerfd deadline, not throughput.

Timer queues remove cancelled callbacks by heap index, including timers
behind an earlier live deadline. Run `wall_deadline.c` with `cancel-churn`
and a 15 s timeout to check repeated replacement, close and cancellation of
one of two equal deadlines. Expect `TIMER_CANCEL_OK` and exit zero.

To check preemption without voluntary yields and alarm delivery through
the worker pool, also build `tests/deadline_scheduler.c` with
`cc -static -pthread -O2 -Wall -Wextra -Werror`. Run the resulting probe with
no arguments and the same VM settings as the `deadline` arm.
Expect `DEADLINE_SCHEDULER_OK` and an authenticated exit of zero.
This probe also checks FIFO/RR inheritance and `SCHED_RESET_ON_FORK`
for both pthreads and forked children.

Run `mise run linux-compat -- check --filter syscall` with `--cpus 1` and `--cpus 4`.
It checks wake-free futex requeue, bitset filtering, cancellation by timeout
and signal, signed wake operations, and per-thread nice inheritance. One thread
alternates untimed waits between addresses, interleaves expired and mismatched
waits, then waits again after signal cancellation. Untimed waits reuse one
registration per task only when no previous wake still owns it; timer callbacks
use separate registrations. Two threads pinned to one CPU check that voluntary
yields make progress without spinning for whole time slices. The probe also
distinguishes `SCHED_OTHER` at nice 19 from the fixed-weight `SCHED_IDLE`.

### Multi-vCPU idle tickless

Multi-vCPU Rust native guests on Linux x86_64/KVM default to per-vCPU idle
tick suppression and one-shot preemption. The boot CPU owns the shared wall
timer deadlines; remote changes request a rearm without waiting.
Busy vCPUs retain the 1 kHz CPU accounting tick so process timers continue to
include work done by threads running on different vCPUs. Empty timer queues
skip the heap lock, not the accounting update. To restore periodic
mode, set `PVISOR_DIAG_NATIVE_TIMER=periodic`. Host idle handoff remains single-vCPU.

To validate, run `wall_deadline.c` with four vCPUs, once with
`PVISOR_DIAG_NATIVE_TIMER=periodic` and `/probe smp-periodic`, then with
`auto` and `/probe smp-deadline`. Both runs must report `SMP_DEADLINE_OK` after
validating an earlier wall deadline on an AP and a process CPU timer that
expires while a peer thread runs on a different vCPU. The second run must
also observe the reduction in idle IRQs.

### Single-vCPU tickless

The pVisor VMM defaults to tickless for single-vCPU Rust native guests on
Linux x86_64/KVM, independently of idle handoff. On aarch64, the Rust guest
uses the architectural counter for interval accounting and delivers CPU
timer events on the existing periodic interrupt. Set
`PVISOR_DIAG_NATIVE_TIMER=periodic` for the sampled-accounting control on ARM.
With KVM steal time the execution clock deducts host scheduling delay. Without
that facility it charges elapsed TSC time, including host preemption during
a running task’s interval.

Set `PVISOR_DIAG_NATIVE_TIMER=periodic` to restore the periodic path when idle
handoff is disabled. With handoff enabled, the guest still uses one-shots while
idle. On Linux x86-64 `PVISOR_DIAG_NATIVE_TIMER=deadline` selects wall and
preemption deadlines with a busy-time accounting tick. `auto` is the default.

The APIC wakes for wall timers, CPU-runtime timers, and scheduler deadlines.
Explicitly recurring workload and load-average timers still run.

Set `PVISOR_DIAG_NATIVE_TIMER_STATS=1` to append one
`pvisor_tsc_deadline_writes <cpu> <writes>` row per vCPU to guest
`/proc/stat`. Subtract readings around the workload. The count includes
periodic rearms, one-shot arms, and writes of zero to disarm. A count-mode
APIC reports zero. Run the static `tests/wall_deadline.c` probe with
`timer-stats` in the instrumented guest or `timer-stats-off` in a default
guest to check the rows around a sleep. With timer stats enabled on a
single tickless vCPU, `cpu-timer-switch` checks that 1,024 pipe round
trips with a profiling timer do not reprogram the APIC on every switch.
`wall-rearm` checks 1,024 deadline changes interleaved with disarms, then
replaces a short timeout with a later one and verifies delivery. Run
`wall-same` with timer stats on one and four vCPUs to check that repeatedly
setting a live absolute timerfd deadline does not trigger a rearm per call.
It also changes the interval without moving the first deadline and verifies
that disarming and reusing the same deadline still works.
Host KVM exit counts require
separate host measurements.

On single-vCPU x86, each user run starts with a KVM execution-clock
snapshot. Syscalls, exceptions and interrupts from user space sample the
ending TSC after saving the user registers and before restoring the kernel
registers. Periodic and SMP guests skip this read. If the steal version
is still the same on return, the guest
accumulates user cycles without converting them to nanoseconds. Otherwise
it deducts the reported scheduling delay from that run. A switch or clock
read publishes user time and charges the remainder of total execution
time to the kernel. Both charges use the same cgroup hierarchy snapshot.
Single-CPU interval updates exclude other writers with the existing IRQ
guard; concurrent periodic ticks use atomic saturating updates.
If all CPU timer queues are empty, switch-in skips
the deadline scan. Wall timers, CPU timers and preemption can reuse an
earlier APIC interrupt while busy. An earlier request still advances the
hardware deadline immediately. Idle entry recomputes the next required wakeup.
Kernel time can postpone virtual expiry, so the first estimate survives
syscalls. An early IRQ rechecks charged runtime and defers the next virtual
estimate until user return. Profiling clocks advance in both modes. KVM
steal time does not distinguish time spent in host exit handling or a
deliberate pause of a busy vCPU; this mode does not provide exact accounting
for those intervals. HVF includes time spent handling an exit and host descheduling
in the active interval. A blocked or idle task accrues no CPU time.

With both diagnostic variables unset, run `wall_deadline.c` with `tickless`
to check that a lone busy task no longer sees the periodic tick. Build
`tests/cpu_runtime.c` with `cc -static -O2 -Wall -Wextra -Werror` and run it with `ordinary`, or
with `contended` while a CPU-bound host process competes on the same logical
CPU. It verifies that sleeping does not advance thread CPU time, and that
process and thread CPU timers wait for execution time, not just wall time.
On x86 it checks RAX and RDX across a syscall and timer interrupt.
The probe checks unarmed syscall loops before and after timer use and
cancels a virtual timer while a profiling timer remains armed. It also checks
virtual expiry across sleep and a syscall loop with both timers active.
The profiling timer checks total CPU time and compares it with the enclosing
`getrusage` deltas; the workload does not require a fixed system-time share.
The `burst` case schedules 250 half-millisecond bursts two milliseconds apart.
It checks the process clock, `getrusage`, task stat ticks and root cgroup CPU usage.

## Tests and hardware acceptance

Use the [Rust Linux compatibility kit](../../crates/pvisor-linux-compat/README.md)
for fixed syscall and filesystem contracts. It runs a single static executable
in three disposable VMs, not on the host. `mise run linux-compat -- list` shows
every `category/subject/case` and its scope. `mise run linux-compat -- check`
compares Linux FW and RNGK independently with a stock Linux kernel.

RNGK's VFS uses UTF-8 path components. Until the VFS and backing filesystems
support byte paths end to end, invalid UTF-8 path arguments return `EINVAL`
instead of aliasing a literal U+FFFD. This includes symlink targets and pathname
Unix sockets, not abstract socket addresses. Build `tests/byte_names.c` with
`cc -static -O2 -Wall -Wextra -Werror` and run it in a fresh writable directory
with argument `rngk` (or `linux` for the Linux byte-preserving control).
Expect `BYTE_NAMES_OK` and no remaining names.

`openat2` accepts `resolve=0`, `RESOLVE_BENEATH`, `RESOLVE_NO_SYMLINKS` and
their combination. Other resolution flags return `EINVAL`. With
`RESOLVE_NO_SYMLINKS`, following any link returns `ELOOP`. A final link can
still be opened with `O_PATH | O_NOFOLLOW` without a trailing slash.
`RESOLVE_BENEATH` rejects absolute
paths, absolute link targets, magic links and `..` above the starting directory
with `EXDEV`. A changed parent or lost reachability returns `EAGAIN`.
Run `mise run linux-compat -- check --filter syscall/openat2`.

`syscall/mincore` checks anonymous pages and holes. `virtiofs/mincore`
requires `--staged` for the write/evict/read cycle of a new file with root
WAL on RNGK and writeback on Linux FW. RNGK queries present mappings and initialized
VMO pages without faulting them in. `POSIX_FADV_DONTNEED` is best effort:
new WAL files can discard clean pages covered by the range (including a
partial last page at EOF); other backing types can ignore the hint.
`/proc/meminfo` reports `Buffers` and `Cached` as zero rather than estimating
reclaimable memory from the total allocated page count.

`syscall/execve` checks the shared `RLIMIT_STACK`-derived argument
and environment budget, individual string and vector boundaries, and the
ELF `AT_EXECFN` string. It retains the original invocation path across
shebang handling, independent of `argv[0]`. `/proc/self/exe` names the
loaded interpreter. Descriptor-relative `execveat`
uses `/dev/fd/N` with the relative path appended when nonempty.

`syscall/pipe2/reopen-as-owner` checks that anonymous pipes use the
creator's filesystem IDs. Reopening through `/proc/self/fd` still checks
permissions after a change of credentials.

`syscall/bind/unix-dgram-path` checks pathname binding and delivery. Run it
with `--staged` too: creating a socket in a filesystem-backed directory
can sleep during lookup, unlike binding an abstract name.

`syscall/membarrier/private` checks the private expedited barrier and its
registration. Registration belongs to the address space and resets on exec.
On SMP the caller waits for a full barrier on every guest CPU. No global,
sync-core or rseq barrier commands are advertised.

`syscall/seccomp` checks filter installation through `seccomp` and `prctl`,
argument matching, denial, termination, stacking, thread synchronization
and inheritance across clone, fork and exec. Installation requires
`no_new_privs` or `CAP_SYS_ADMIN` in the caller's user namespace. `TSYNC`
rejects divergent filter chains without changing any thread. The classic
BPF subset accepts aligned absolute word loads from `seccomp_data`, immediate
AND, forward jumps (JA, JEQ, JGT, JGE, JSET) and constant returns for ALLOW,
ERRNO, KILL_THREAD and KILL_PROCESS. Unsupported programs and flags fail
installation; strict mode, tracing and user notifications are not supported.

`/proc/<pid>/status` includes blocked, ignored and caught signal masks,
`NoNewPrivs`, `Seccomp` and `Seccomp_filters`. `/proc/<pid>/coredump_filter`
stores the address space's nine-bit dump selection, inherited across fork
and exec. This does not enable core file generation.

`syscall/shmget`, `syscall/shmat` and `syscall/shmdt` exercise System V
shared memory in the IPC namespace. The guest supports private or keyed
segments, `IPC_CREAT | IPC_EXCL`, `IPC_STAT`, `IPC_RMID`, read-only or
writable attachment, fork inheritance and detach after partial unmap.
Removal releases the key immediately; mappings keep pages alive until the
last unmap. The limit is 4096 segments per namespace. `IPC_SET`, huge pages,
locking, `SHM_RND`, `SHM_REMAP` and executable attachment are not implemented.

`sysfs/cpu/masks` checks `possible`, `online` and `present` against the
guest's fixed vCPU set; CPU hotplug is not supported.

On Linux x86_64/KVM `vm_api_case` runs the guest supervisor and a static
workload on a writable virtio-fs root. The workload checks the boot ID, reads
back its write, rejects forged exit ioctls, and exits with code 7.
On Apple Silicon use one vCPU and 256 MiB with HVF. ARM KVM workload
acceptance remains pending.

`tests/clock_refresh.c` calls both coarse clocks directly through the guest
vDSO after a 1.25 s sleep and during a 400 ms userspace loop. It checks the
coarse values against raw clock syscalls. Build it as a static Linux binary
for the guest architecture and run it as `/probe` with a 15 s host timeout.
Expect `CLOCK_REFRESH_OK` and exit code zero.

To repeat the clock probe on Apple Silicon, run from the repository root
with the development toolchain, Zig and Python 3. Set `PVISOR_KRUNFW_PATH`
to the host-loadable firmware library if the runner also needs embedded
Linux firmware.

```sh
export PVISOR_BUILD_NATIVE_KERNEL_BUNDLE="$(mise run kernel -- build --architecture aarch64)"
mise exec -- cargo build --locked -p pvisor-vm --features init-blob --example vm_api_case
run_dir=$(mktemp -d)
cp target/debug/examples/vm_api_case "$run_dir/runner"
codesign --force --sign - --entitlements crates/pvisor/macos-hypervisor.entitlements "$run_dir/runner"
mkdir -p "$run_dir/root"/{dev,proc,sys,tmp}
zig cc -target aarch64-linux-musl -O2 -static guest/kernel/tests/clock_refresh.c -o "$run_dir/root/probe"
PVISOR_GUEST_KERNEL=rust-native python3 - "$run_dir" <<'PYTHON'
import pathlib, subprocess, sys
work = pathlib.Path(sys.argv[1])
subprocess.run([work / "runner", "--rootfs", work / "root", "--cpus", "1",
                "--memory", "256", "--task-stdio", "--", "/probe"],
               stdin=subprocess.DEVNULL, timeout=15, check=True)
PYTHON
```

```sh
mise run kernel -- test
mise run test -- pvisor-vm
mise run test-doc -- pvisor-vm
```

Tests cover source trimming, local build inputs, ELF layout, selector
validation and bundle integrity. They also check that repository ignore rules
do not exclude build inputs, including the OSDK's source directory named `build`.
Clean-source build validation must use a Git export rather than local untracked files.
Real VM acceptance additionally requires
shared-rootfs reads/writes, the unmodified guest supervisor and authenticated
exit codes. A boot or successful compilation alone does not meet that bar.

An ARM64 boot-only diagnostic can run on an x86 host with `qemu-system-aarch64`:

```sh
python3 guest/kernel/tests/boot_arm.py --qemu /path/to/qemu-system-aarch64 \
  --bundle /absolute/path/printed/by/the/aarch64/build
```

It checks CPU/MMU/FDT/GICv3 initialization, the first kernel thread and PSCI
shutdown after the expected missing-virtio-fs-root error. It uses QEMU's FDT
and an entry trampoline, not the pVisor VMM. It supplies no rootfs, does not
execute a workload and does not establish KVM/HVF compatibility.

A static hardware workload is provided in `tests/guest.rs`:

```sh
mise exec -- rustc --edition=2021 --target x86_64-unknown-linux-musl \
  -C linker=rust-lld guest/kernel/tests/guest.rs -o target/native-kernel-smoke-guest
```

Copy it to a fresh disposable rootfs as `/probe` and use the test-only
`vm_api_case` example with argument `7` under a caller-owned deadline.
The probe must be built with the native payload embedded for native selection.
It checks file write/read,
stdout/stderr emission and rejection of forged supervisor ioctls from a
non-PID-1 process. The expected authenticated exit code is 7.
For the buffered-read regression, prepare a 4 MiB `/read-fixture` with
byte `i` equal to `(i / 4096 + i % 251) % 256` (integer division) and
append `--check-read-fixture` after `7`. The workload warms one page,
verifies an unaligned multi-batch read spanning it, and checks the short
read at EOF. See the [filesystem A/B](../../benchmark/evidence/README.md#filesystem-workloads).

On a mutable virtio-fs root, a buffered `readv` or `preadv` validates the open
file once for the whole syscall, not once per nonempty destination. It applies
the same size/mtime invalidation as `pread`, then copies the contiguous file
range under the inode read lock. This benefits callers scattering records into
separate buffers. It does not establish a snapshot against concurrent host
writes, extend a TTL, batch discontiguous file offsets, or remove validation
from a loop of independent `pread` calls. Direct I/O still reads from the host.
`lseek(SEEK_SET)` and `lseek(SEEK_CUR)` do not need the file length and no
longer issue an EOF query. `SEEK_END` still validates live EOF.
On host-certified immutable shares (bit 27), read-only buffered handles
reuse the inode size for reads and `SEEK_END`. Ordinary read-only mounts
and mutable shares do not gain this guarantee.

On a pVisor mount, direct reads split the caller's buffer at the server's
common payload limit and honor a smaller negotiated page limit. A short
reply ends the read. A fault after a successful copy returns the copied
prefix. To test these cases in a Linux native guest, run
`python3 tests/image_read.py /path/to/image-file` with a regular file of
at least 4 MiB + 17 bytes on the original image layer. Copying the file
to the writable upper changes the read path.

The standalone scatter probe checks contents, file position, short reads, EOF,
and a fault after a completed segment. Run it in a fresh writable root:

```sh
root=$(mktemp -d "$PWD/target/readv.XXXXXX")
cc -static -O2 guest/kernel/tests/readv.c -o "$root/probe"
PVISOR_GUEST_KERNEL=rust-native timeout 30 /path/to/vm_api_case \
  --rootfs "$root" --cpus 1 --memory 256 -- /probe check /records
```

For request counts only, run with `PVISOR_FS_PROFILE=1` and `profile` instead
of `check`. After warming all pages it issues 128 `preadv` calls, each with
eight nonempty fields. `SCATTER_BEGIN` / `SCATTER_END` bracket just this loop.
Compare the same protocol instance's cumulative checkpoints across it; the
trailing `fstat` adds one `GETATTR`. With a zero attribute TTL, expect 129
`GETATTR` versus 1,025 on #212, and no data `READ` in either delta. Neither
the diagnostic pauses nor these request counts are throughput measurements.
`profile-seek` uses the same shuffled offsets and checkpoints, with 128 pairs
of `lseek(SEEK_SET)` and scalar `read`. Expect 129 versus 257 `GETATTR`,
including the checkpoint, and zero `READ`.

`7 --check-tmpfs-read` needs only a fresh root and the guest's `/dev/shm`.
It checks that sparse reads return zeros and leave the destination past EOF
untouched, including with two readers racing a truncate/regrow loop. Run on
two vCPUs with 64 MiB under a 30-second deadline. Reading every page of a
96 MiB hole must complete with authenticated exit 7.

`--check-write-cache` instead tests sparse write-only I/O, a subsequent
buffered read or shared mapping, and truncate/regrow. After exit, `/mapped`
and `/buffered` must each contain 8192 zero bytes followed by `78 00 00`
(hex). On two vCPUs it also races first mapping against a write to a warmed
file, dirties a byte through that mapping and unmaps before `fsync`; verify
`/write-map-race` contains exactly `WM` on the host. The guest also tests
set-ID bits and file-capability removal on its own tmpfs before and after
dropping effective `CAP_FSETID`.

To check full, short and failed host write acknowledgments on Linux x86_64/KVM,
run the following in Bash with `vm_api_case` built against the candidate kernel.
The file-size limit applies to the host runner, not the guest application.
The fixture creates a sparse file on a fresh passthrough root.

```sh
root=$(mktemp -d "$PWD/target/write-ack.XXXXXX")
mise exec -- rustc --edition=2021 --target x86_64-unknown-linux-musl \
  -C linker=rust-lld guest/kernel/tests/write_ack.rs -o "$root/probe"
(
  trap '' XFSZ
  PVISOR_GUEST_KERNEL=rust-native timeout 30 prlimit --fsize=1073741824 \
    target/release/examples/vm_api_case --rootfs "$root" --cpus 1 --memory 256 \
    -- /probe write /subject
) && "$root/probe" verify "$root/subject"
python3 guest/kernel/tests/warm_write.py --binary target/release/examples/vm_api_case \
  --guest "$root/probe"
```

The second probe warms two pages through a reader, changes neighboring bytes
on the host, then issues a short write and a failing write on a guest writer.
The host checks the accepted prefix, untouched neighbors and length **before**
the guest calls `fsync` and again after exit.
Pass `--mapped` to the same runner to check shared mappings. It verifies the
exact short-write prefix, errors from both `fsync` and `syncfs`, retry after
restoring the host write limit, and the host contents before closing the
dirty mapping.

On virtio-fs, buffered reads alone use a private clean page cache. A write
invalidates overlapping pages under the inode lock and sends only the caller's
bytes on its own file handle. It returns the host's accepted count or error;
subsequent buffered reads refill invalidated pages from the server. For a
write within one page, an exclusively owned clean cache can keep the frame
uninitialized instead of retiring the slot through RCU. The frame remains
eligible for reclaim. `fsync` does
not scan this clean cache, but still sends and waits for the server `FSYNC`.
Handing out the cache VMO (including for `mmap`) switches the inode to its
mapped write-through and flush path under the same lock. This transition is
permanent: a dirty page can remain after a mapping ends.
See the [write-path experiment](../../benchmark/evidence/README.md#filesystem-workloads).

When the server returns `FOPEN_KEEP_CACHE`, closing a cached file still
flushes dirty pages but retains clean pages. Opens without the flag still
invalidate cached data. To verify copy-up across this boundary, start the
smoke guest with `7 --check-keep-cache-copy-up` on a staged OverlayFS root
whose immutable lower contains `/keep-cache-source` (8192 `a` bytes).
Expect exit 7, an unchanged lower, and an upper with `new` at offset 4095.

For ordinary writes, virtio-fs can reuse the absence of set-ID bits until
the server's original attribute deadline. Writes expire general attributes
without extending that deadline. A mode change refreshes or invalidates the
cached result; an expired result and files with set-ID bits keep the normal
privilege checks.

On ordinary virtio-fs mounts, `syncfs` flushes exposed page caches before
sending `FUSE_SYNCFS`. A short or failed mapped writeback returns `EIO` and
keeps the page dirty for retry. A legacy server's `ENOSYS` is not a durable
host acknowledgement.
The mount indexes an inode when its cache VMO first escapes and keeps it
eligible until inode destruction. A clean pass cannot retire the entry:
an existing shared mapping may dirty it again without calling `write`.

On an RNGK WAL root, `fsync` and `fdatasync` on WAL-backed files and directories
wait for the ordered prefix and the host backing-filesystem barrier. A lower-only
handle does not flush unrelated upper writes. `syncfs` on the merged mount and
PID 1's final sync cover the whole root prefix. Nonempty `O_SYNC` and `O_DSYNC`
writes wait for the same barrier after releasing the file lock and queue credit.
`writev`, `pwritev` and `pwritev2` combine descriptor and per-call sync flags
and sync the accepted prefix once. A data fault can still produce a short
write, but a failed barrier returns its error, not a length to resume from.
Retry the sync, not the append.

A journal write to a page dirtied by a shared overlay mapping keeps the
page dirty. Replaying just the logged bytes cannot reconstruct unrelated
mapped stores. Run `python3 tests/wal_mapped_write.py` in a disposable
native guest with a WAL upper and a temporary directory on that overlay.
It checks the live guest's file contents after cache pressure and reopen.
It does not test recovery of mapped stores after VM shutdown.

Each sync seals a complete frame prefix. When the queue is idle, the caller
stages its own final segment (at most 64 KiB) before publication. It uses the
same bounded DMA wait as the transfer worker. A fatal signal may have to wait
for this transfer to finish or time out. The background worker owns backlogs,
concurrent suffixes and retries. Only one transfer runs at a time and a sync
caller publishes only after its prefix has arrived.
Only one caller can advance the shared cursor and wait for the host barrier at
a time. Later transfers neither move that cursor nor acknowledge a sync.
WAL `SYNCFS` uses request lane 0, separate from root `WAL_APPEND` and `WAL_READ`
on lane 1 when at least two request queues are available. With one queue,
correctness is unchanged but a host barrier still blocks transport.

Publication failure leaves the prior upper in place. Barrier failure after
exchange leaves the new upper visible but unacknowledged; retrying the same
prefix retries the barrier without another exchange. Only the publishing
caller receives its barrier error; another waiter can retry. A failed
transfer affects only prefixes beyond the staged end. A failed write sync does
not roll back staged bytes. A failed final sync fails container completion.
Queue or checkpoint wait timeouts return `ETIMEDOUT` without cancelling the
worker. If a SYNCFS caller times out or receives SIGKILL, the journal retains
the submitted barrier and its fixed cursor. A later sync waits for the same
reply before advancing the cursor. No credit is granted on timeout or failure.
An unconfirmed append keeps the immutable front segment charged and its
request pinned. A later sync resumes the same wait before any suffix transfer.
A read DMA timeout still stalls the generation. SIGKILL interrupts the
wait without freeing queue-owned buffers. An outstanding release hint blocks
further hints until its reply arrives, without revoking a committed prefix. Unpublished WAL is not crash-recoverable.

WAL ABI 10 supports regular-file user attributes (opcode 22) and
no-follow timestamp updates on symbolic links. The host and guest must
use the same ABI. Names in `user.pvisor.*`, `user.overlay.*`,
`user.fuseoverlayfs.*` and `user.containers.override_stat` are reserved.
Each value fits one frame with a 255-byte name. Values above 16,129 bytes
return `E2BIG`. The journal records changes to writable regular objects.
Removing the last link leaves open handles with private attributes until
the inode is released. Directory overlay markers keep their existing limits.

For named pipes in the root upper, the guest owns the pipe and
its data; only the FIFO inode and permissions are journaled. Modes are limited
to `0777` and hard links to FIFOs are unsupported. Run
`mise run linux-compat -- check --staged --filter vfs/fifo` to check fork, token exchange, rename,
unlink and reuse of a path while the old descriptor remains open.

For pathname Unix sockets in the root upper, the guest owns the
endpoint; only the socket inode and guest metadata are published. Unlinking
the path permits a new bind without disconnecting existing peers. To check
this, build `tests/socket_path.rs` like `tests/guest.rs` and run the static
probe under a 30-second deadline in a fresh image with writable `/tmp` and
`/app`. Set `PVISOR_GUEST_KERNEL=rust-native` and use the `vm_api_case` probe
with `--stage-workspace DIR --require-root-wal`. Expect `SOCKET_PATH_OK` and exit zero.

The window reserves bytes 16 through 47 for a private restore seed.
The root mask length starts at byte 48. On x86-64 WAL fork boots,
the first random request after restore consumes and clears this seed
under the kernel generator lock. It mixes the seed with prior generator
output before serving the request. This does not alter userspace state
inherited in RAM. The VMM supplies the launch epoch on WAL boots.
Whiteouts use `.wh.` on the host: hiding a lower name longer than 251 bytes
fails with `ENAMETOOLONG` before promotion. Literal `.wh.*` names are reserved.
The guest and host must agree on the WAL ABI before enabling the path.
An incompatible embedded bundle uses the ordinary root rather than attempting
WAL replay. An RNGK live fork or a builder with `require_root_wal()` rejects
an unavailable WAL root instead of falling back.
The guest uses at most 64 KiB per transfer and at most 2 MiB of outstanding
payload. If a transfer buffer cannot grow, the guest can seal its existing
bytes and start a smaller segment after reserving the complete next frame.
Up to 256 MiB of frames, including metadata, may be outstanding
after the last successful host barrier. A complete data or metadata frame starts background
writeback once 128 MiB is outstanding and no earlier checkpoint is pending.
When the next frame would exceed the limit, writers wait for any pending
checkpoint. If that prefix was insufficient, they synchronously checkpoint
the current end once before retrying admission. A successful host barrier
restores only its acknowledged budget without changing logical offsets.
Transfer and barrier failures do not grant credit.

Data writes reserve transient WAL space in batches of at most 256 KiB.
Concurrent reservations leave room for an unsealed tail and a metadata
frame. Credits do not move the checkpoint cursor. The file's page lock
serializes reads, writes and truncation across batches. User copy, page
preparation and cache installation run outside the stage lock; link state
is rechecked under that lock before each frame. Metadata queries and
checkpoints can observe completed prefixes. Synchronous writes issue one
barrier after the last accepted batch.
Consecutive exact overwrites of the same named object, offset and length reuse the last
WRITE frame only while it is entirely inside the private, unsealed tail.
Sealing, transfer splits and intervening records prevent reuse. Published
and staged segments remain immutable, including data for private refaults.

After a further 64 MiB of successful checkpoints the guest scans complete
64 KiB spool blocks. It pins both ends of each file edit before append and
keeps the pins through splits and page refaults. Only unreferenced blocks
outside the first mapped MiB can be released. The host waits for replica
refresh and retains a private recovery tree before punching holes in the spool.
Live data may exceed the outstanding-write budget. The spool's logical
length continues to grow. Use allocated blocks for its physical footprint.

**Optional checkpoint reads after sync**

A matching host advertises `pvisor_wal_handoff=1` to independent native
guests. No change is made to the existing WAL frames. The publisher
tracks each surviving portion of a write separately. A partial overwrite or
truncate splits pending slices at the file edit boundaries. The old and new
pieces have independent lifetimes, including writes that cross a 64 KiB
boundary. A private payload or an overfull block stays in the WAL.
The first 1 MiB and incomplete trailing blocks keep their existing sources.

After a successful barrier the publisher sends `WAL_APPEND` at `u64::MAX - 1`.
The little-endian u64 header holds the acknowledged end and half-open block
range. Each entry holds logical start, byte length, object ID and file offset.
A batch covers at most 16 adjacent blocks and 16 KiB of request data. On
ESTALE for a multi-block batch, retry each block once at the same cursor.
Stop on interruption or timeout. Only acknowledged blocks switch to
checkpoint reads. Bit 63 of the WAL read
offset selects the checkpoint and the remaining bits identify a versioned
range. Readers split requests at block boundaries. A lost reply keeps the
untagged read path usable. Once the last extent disappears, the normal block
release protocol retires its checkpoint token. See the [host implementation
notes](../../crates/pvisor-vm/README.md#guest-checkpoint-handoff-experimental).

`PVISOR_FS_PROFILE=1` reports the outstanding limit, newly appended spool
bytes, successful release hints in bytes and release errors. Retransmissions
do not count as appends. A failed release can be retried at a later scan.
A stalled append returns `ETIMEDOUT` without advancing the staged end. A slow
barrier retains its request until the completion is known.

Pipes and Unix stream and sequenced-packet sockets use individual pages for
each 64 KiB ring. Admission checks preserve the kernel page reserve. Pipe
handles are reserved before publishing readers or writers. Pipes keep the
4 KiB atomic write limit. Page-cache
invalidation and writeback keep range-wide mapping synchronization and
store page lists in blocks of up to 64 entries. RCU queues preserve the
grace-period boundary and dequeue callbacks in FIFO order.
TLB flushes collect up to 128 references in a private batch before sharing
it with remote queues. After all flushes and RCU grace periods complete,
each frame still drops its own metadata on its last reference. Adjacent
released pages return to the allocator in one contiguous range.
Total memory still depends on the number of pages and pending callbacks.

On a root WAL upper, a regular file's copy-up writes the temporary data
and metadata to the same ordered journal as the publishing rename. No
implicit host barrier is needed between them. A checkpoint ending before
the rename cannot publish the new name. Explicit file and filesystem
syncs still wait for the host, and other uppers retain the pre-rename sync.
To check each boundary in a disposable native WAL guest, run
[`python3 tests/wal_copyup.py MODE FILE`](tests/wal_copyup.py) with
`fsync`, `fdatasync` or `syncfs` and a fresh, nonempty, single-link image
file. The probe changes the file and renames it in the `syncfs` case.
Compare the printed digest with the named host upper file immediately
after each run, before issuing another sync.

In a disposable native WAL guest, run
`python3 tests/wal_copyup_writes.py FILE1 FILE2 FILE3` with three distinct, writable,
single-link regular files from the image (1 to 65536 bytes each). The
[probe](tests/wal_copyup_writes.py) overwrites them. It checks truncation, partial
writes, `fsync`, `fdatasync` and `O_SYNC`. It also creates `vector-dsync` and
`vector-sync` next to FILE3, appending `A` and `B` in one `writev` to each.
Expect `WAL_COPYUP_OK`. In a separate fault run, inject one `EIO` in the host
barrier's `finish` when `vector-sync` first contains `AB`. Pass
`--vector-barrier-error`: `writev` must fail, then `fsync` alone must succeed.
After reopening the published upper, verify both files contain exactly `AB`.

To reproduce a slow host, use a test build that delays the first call to
`finish` in [barrier.rs](../../crates/pvisor-vm/src/root_stage/barrier.rs)
by 34 seconds after the guest is ready. Arm the delay once immediately
before running the probe with `--delayed-barrier` in an idle guest. Both
ordinary opens must succeed. The first explicit `fsync` must return
`ETIMEDOUT` and a retry must succeed.

Overlayfs copy-up reserves up to 64 KiB of scratch space, limited by the
file size. If that allocation fails, it retries with smaller chunks down
to one page. Empty files skip the allocation. If no suitable buffer fits,
copy-up returns `ENOMEM` before publishing the temporary file.
When an unprivileged process first writes to an image directory such as
`/tmp`, the private WAL workdir copy inherits the pinned directory's UID,
GID and mode. The new child uses normal creation credentials; user-initiated
ownership changes still require the usual permissions.
Wait queues track FIFO registrations by slot and ticket. Dropping a
registration removes its unconsumed entry without waiting for a wake.
Timer queues use a tree keyed by deadline and callback identity. Cancelling
or replacing a timer removes its queued entry immediately.
TCP retains 128 KiB per direction. If either buffer cannot be allocated,
connect and listen return `ENOBUFS`. An incoming handshake leaves the
listener available for retransmission when no replacement buffers fit.

Demand allocation for anonymous, copy-on-write and cache pages leaves
an estimated 1/64 of usable RAM, capped at 8 MiB, for kernel work such as
signal delivery and teardown. Concurrent allocations can still exhaust
this reserve. Under pressure, a user-mode page fault that returns
`ENOMEM` can retry once after waiting up to 20 ms for teardown outside
the VMAR locks. Kernel copies skip this wait. Persistent failures can
still terminate the faulting process.

The lower image and ordinary virtio-fs mounts track read pages in separate
per-mount queues. Each targets one eighth of usable guest RAM and starts
trimming earlier when free memory falls below one sixteenth. Each admission
examines at most the incoming page count plus 32 candidates, in batches of
up to 32. The queues store references in 128-entry blocks. Reclaim checks
that the frame still matches the slot. Busy pages rotate to the tail and
may temporarily exceed the target. Dirty pages and pages undergoing
writeback on writable mounts are skipped. The root WAL clean-page budget
and writeback protocol are independent.

Task stacks are contiguous in virtual memory, with unmapped guard pages. Their
backing frames can be discontiguous. If a child stack cannot be allocated,
`clone` returns the allocation error without publishing a new TID.

After the last name is removed, a live file or private mapping still owns the
guest inode. The guest keeps subsequent write payloads in the ordered WAL for
cache refaults, without a host object ID; detached size and attribute changes
stay guest-local. Guest and host namespace models forget the object at its last
link, so neither retains a history of removed inodes.

The [write-path probe](tests/write_path.rs) runs as UID/GID 1000 without
effective capabilities. It tests set-ID clearing after `chmod`, then writes
4 MiB in 1 KiB calls. `shared` writes and publishes on virtio-fs; `local`
writes on guest tmpfs and exports one new file to virtio-fs in larger chunks.
The probe reports separate write, local completion and publication times.
It does not provide an overlay importer or crash recovery for guest RAM.

```sh
root=$(mktemp -d "$PWD/target/write-path-root.XXXXXX")
mkdir -m 0777 "$root/output"
mise exec -- rustc --edition=2021 --target x86_64-unknown-linux-musl \
  -C linker=rust-lld -O guest/kernel/tests/write_path.rs -o "$root/probe"
PVISOR_GUEST_KERNEL=rust-native timeout 30 /path/to/vm_api_case \
  --rootfs "$root" --cpus 1 --memory 512 -- /probe shared
"$root/probe" --verify "$root/output/ready"
```

Use a new root with `local` for the comparison. Neither arm counts VM
startup, exit or the separate host byte verification in its phase times.

The [directory probe](tests/readdir.rs) checks short buffers, retry after
`EINVAL`, resume from a directory cookie, rewind, EOF and exact names across
several buffer sizes. Rust native virtio-fs sizes `READDIR` from the caller's
buffer, between one page and 32 KiB, without caching directory entries across
calls. Guest copyout groups up to 32 records and resumes at the last
fully copied server cookie. To run it with a native-enabled `vm_api_case`:

```sh
root=$(mktemp -d "$PWD/target/readdir-root.XXXXXX")
mkdir "$root/readdir-fixture"
python3 - "$root/readdir-fixture" <<'PY'
from pathlib import Path
import sys

directory = Path(sys.argv[1])
for index in range(8192):
    (directory / f"entry-{index:05}").touch()
PY
mise exec -- rustc --edition=2021 --target x86_64-unknown-linux-musl \
  -C linker=rust-lld -O guest/kernel/tests/readdir.rs -o "$root/probe"
PVISOR_GUEST_KERNEL=rust-native timeout 30 /path/to/vm_api_case \
  --rootfs "$root" --cpus 1 --memory 512 -- /probe
```

Expect exit 0 and four `READDIR_OK` records. The reported time covers one
resident scan and decoding, not VM startup, close or exit.

The [reader-fanout probe](tests/read_handles.rs) opens one regular file
1, 32 or 256 times, then reads 1,024 shuffled pages through the first fd.
Create `/subject` with 1,027 × 4,096 bytes, byte `i` equal to
`(i / 4096 + i % 251) % 256` (integer division). Use the same static
probe build and fresh-root VM recipe above, passing the handle count as
its only argument. Each run verifies the bytes, continued reads with
mixed-access and closed handles, and EOF before printing `READ_HANDLES_OK`.
See the [paired results and limits](../../benchmark/evidence/README.md#filesystem-workloads).

To verify captured streams on Linux x86_64/KVM, run the same static workload
with the embedded-kernel probe:

```sh
python3 guest/kernel/tests/task_stdio.py --binary /path/to/vm_api_case \
  --guest target/native-kernel-smoke-guest
```

This checks immediate EOF and a multi-page binary input, byte-exact stdout,
separate stderr, shared-rootfs contents and exit status in fresh two-vCPU VMs.
It also checks that graphical devices are absent, a PTY pair can transfer data,
and a block-special inode can be created but cannot open a character device
with the same major and minor numbers.

### Signal delivery on syscall return

The syscall dispatcher translates errors to negative errno values before
returning to the user loop. `NoReturn` leaves the restored context intact,
including the return register after `rt_sigreturn`. On x86_64, the user
entry check and IRQ guard share one RFLAGS read. If an RCU report is due,
the kernel checks for atomic context separately before running callbacks.

When both the thread and process pending queues are empty, the return path
skips locking the process signal dispositions. It still converts internal
restart errors and restores temporary signal masks. A nonempty queue uses
the normal locked selection path, even if its signals are masked or ignored.
Process-group and all-process SIGKILL broadcasts exclude concurrent forks
from escaping the signal. A caller already targeted by the broadcast fails
child publication with EAGAIN, returning any reserved pidfd slot. Run
`mise run linux-compat -- check --cpus 2 --filter syscall/kill/fork-group-race`
in a guest with a PID 1 reaper. Each of the 100 trials requires pipe
EOF after the first group kill, before reaping the leader.

The [KVM regression probe](../../crates/pvisor-linux-compat/src/linux/signal.rs) checks mask restoration,
interrupted versus restarted pipe reads, concurrent process- and
thread-directed delivery, and both `SIGCONT` and `SIGKILL` after a confirmed
`SIGSTOP`. On x86_64 it also checks `PTRACE_SYSCALL` entry
and exit stops, the original syscall number and the returned PID. It edits
RCX and R11 at the exit stop and checks that the child observes both edits
via the IRET fallback. The task checks for tracing on both sides of the
syscall, including after blocking.
The `syscall/ptrace/unprivileged-exec` case
checks that a child without `CAP_SYS_PTRACE` can request tracing by
its parent, stop on exec and resume to exit under relational Yama policy.
On x86-64, exec also randomizes the position of the initial stack tables
below the argument strings, independently of the page-aligned mapping.
`syscall/execve/stack-randomization` checks repeated execs with identical
arguments and environment in guests with address randomization enabled.
See the [syscall and pipe comparison](../../benchmark/evidence/README.md#startup-and-scheduling).

### KVM metadata acceptance

On Linux x86_64/KVM, validate `newfstatat` against host mutations with inline
metadata negotiated and with an emulated worker-only device. This probe
disables handoff to isolate inline dispatch. Build the fixture runners
with the native bundle selected as above:

```sh
mise exec -- cargo build --locked --release -p pvisor-vm --features test_utils \
  --example vm_api_case --example guest_metadata_case
cc -static -O2 guest/kernel/tests/stat_visibility.c -o target/native-stat-visibility
python3 guest/kernel/tests/stat_visibility.py --binary target/release/examples/vm_api_case \
  --guest target/native-stat-visibility
python3 guest/kernel/tests/cache_routing.py --binary target/release/examples/vm_api_case \
  --guest target/native-stat-visibility
```

`cache_routing.py` exercises one and four vCPUs with four request queues.
It compares host trace counts across a 1 ms private TTL, checks updates via
another descriptor and a forked child, and verifies live rewrites, grow,
truncate and pathname replacement on the zero-TTL control. Its request
counts include startup and shutdown; trace runs are not timing samples.

CI runs the same checks and verifies that the default and disabled modes
use different paths. To reproduce the full check with native-enabled
`vm_api_case` and `guest_metadata_case`:

```sh
mise exec -- rustc --edition=2021 --target x86_64-unknown-linux-musl -C linker=rust-lld -O \
  crates/pvisor-vm/src/probes/guest_metadata_guest.rs -o target/metadata-guest
python3 guest/kernel/tests/fs_metadata.py \
  --vm-api target/release/examples/vm_api_case --stat-guest target/native-stat-visibility \
  --metadata-case target/release/examples/guest_metadata_case --metadata-guest target/metadata-guest \
  --output target/native-fs-metadata --seed 1 --seed 314159 --seed 57596
```

Use a fresh output directory per run. The staged probe checks paged lookup,
rename over an existing entry, an open fd across rename, deletion and recreation,
copy-up, and non-root directory search. Each `--seed` adds a fresh two-vCPU VM
with two request queues, concurrent stats and seeded namespace changes. It
checks old descriptors and final file state. The seed controls the operations,
not thread scheduling.
On a mutable root the wide-directory probe adds 3,072 positive and 3,072
negative lookups and checks the increase in host `LOOKUP` requests. It also
checks an open fd across rename, an inotify watch, and a nested tmpfs mount
while the directory cache is under pressure. A separate 512-name scan compares
`LOOKUP` and `GETATTR` counts for `newfstatat`, default `statx` and its two
explicit synchronization modes at zero TTL.
The nested scan also checks that walking one extra directory costs a `LOOKUP`
but not a second `GETATTR` per file: the same walk uses the directory lookup
reply for its search-permission check. No observation crosses a mount change
or is retained for a later syscall.
The exclusive-create probe checks that `open(O_CREAT | O_EXCL)` uses FUSE
`CREATE` rather than separate `MKNOD` and `OPEN` calls, and verifies mode,
content, and an existing file's non-truncation. `ENOSYS` falls back to the
separate operations; other server errors propagate.
Exclusive create reuses the parent attributes from the same walk and lets
atomic `CREATE` decide absence when no positive dentry appeared. The fallback
still checks absence before creating separately.
With negotiated virtio-fs bit 11, eligible Linux writable passthrough
directories below root can omit the preliminary negative leaf `LOOKUP`.
Cached positives, denied parents, special components and trailing slashes
retain the normal walk. On these mounts `UNLINK_NLINK` returns the pinned
child's post-unlink link count for notifications. An unavailable count
falls back to a metadata query, not a second mutation. Neither optimization
extends a cache lifetime.
The removal probe checks trailing-slash errors and a non-writable parent.
`unlink` and `rmdir` can use attributes from the same parent path walk for
the permission check; post-unlink link count and notification behavior are unchanged.
The open probe compares buffered, direct and truncating open request counts,
symlink following, and permission denial after a mode change. Ordinary buffered
regular-file opens use the terminal lookup's observation for the access check;
truncation and direct I/O still use the ordinary permission lookup.
These are correctness checks, not timing gates.

### ARM64 syscall differential test

Run on Apple Silicon with HVF, Zig and Python 3.10+. Build both kernels from the
same checkout. Use a new output directory per run.

```sh
export PVISOR_KRUNFW_PATH="$(mise run fw -- build -j4)"
export PVISOR_BUILD_NATIVE_KERNEL_BUNDLE="$(mise run kernel -- build --architecture aarch64 -j4)"
mise exec -- cargo build --locked -p pvisor-vm --features init-blob --example vm_api_case
work=$(mktemp -d)
cp target/debug/examples/vm_api_case "$work/runner"
codesign --force --sign - --entitlements crates/pvisor/macos-hypervisor.entitlements "$work/runner"
zig cc -target aarch64-linux-musl -static -O2 -Wall -Wextra -Werror \
  guest/kernel/tests/syscall_chaos.c -o "$work/chaos"
python3 guest/kernel/tests/syscall_chaos.py --runner "$work/runner" --probe "$work/chaos" \
  --seed 291 --rounds 12 --recheck --output "$work/results"
```

The runner uses the 318 named syscall numbers in Linux FW 6.12's arm64
`unistd_64.h`. Each round shuffles the calls and boots two fresh 1-vCPU,
256 MiB VMs with staged roots, Linux guest writeback and RNGK root WAL.
Each case runs in a separate child with a private working directory.
The first three rounds select modes 0, 1 and 2 in order. Additional rounds
randomize the mode. The mode chooses a syscall-specific scenario, and the
nonce perturbs inputs such as lengths, file offsets, descriptor reuse,
socket binding and page residency. Some calls only test one safe request or
error path. Signal return uses a real handler. Run this payload only inside
the disposable test VM.

`results.csv` records the seed, round, number, name, RNGK dispatch membership,
mode, nonce and both observations. Each observation is `return/state` with
negative Linux errno on failure. The probe normalizes variable IDs and
addresses, records exit status for successful exec and exit, and checks
selected effects such as read bytes, file content and residency. State is
zero when unused. A match only covers the tested observations. Both sides
returning `ENOSYS` is reported separately. A one-sided `ENOSYS` may be an
intentional fallback, as for RNGK `rseq`.

Use `--only listen fchown` with the same seed and round count to retain their
original inputs. `--recheck` repeats the first difference per number in a
fresh VM pair and records both observations in `isolated.csv`. A completed
run exits 1 for any difference and 0 for agreement. VM errors, timeouts
and missing or malformed records abort the comparison. Check the per-VM
`.out` and `.err` files for partial runs.

`syscall/execve/musl-argv-scan` exercises musl `sscanf` on the final
argument `172:0:22072` and checks the exact output and exit status.

### Stateful syscall comparisons

Reuse the signed ARM64 runner above. Run the probe inside disposable VMs only.

```sh
zig cc -target aarch64-linux-musl -static -O2 -Wall -Wextra -Werror \
  guest/kernel/tests/syscall_sequences.c -o "$work/sequences"
python3 guest/kernel/tests/syscall_sequences.py --runner "$work/runner" \
  --probe "$work/sequences" --seed 291 --rounds 12 --recheck --output "$work/traces"
```

The first four file sequences cover fixed operation orders. Later rounds mix
reads, writes, seeks, descriptor flags and truncation with link, rename and
unlink. The same sequence runs on the staged root under `/tmp` and on
`/dev/shm`. Each step records shared and independent offsets, append and
close-on-exec flags, link count, size, read bytes and file contents.
Other scenarios exercise attributes, timestamps, memory mappings, process
state, Unix sockets, pipes, epoll with eventfd, and memfd seals.

Use `--only root.file shm.file stream dgram seqpacket listener` to filter
without changing the inputs. Each `results.csv` row compares one step.
The numeric columns hold return values, negative errno or a named predicate
such as `lstat.link_changed`. The state columns hold additional output.
One failure can affect many later rows. Start with the first differing
step for each token. `--recheck` replays the first failing token per scenario
in fresh VMs and checks both complete traces against the original run.
The exit codes and per-VM logs follow the syscall differential test above.

For deterministic regressions use the Rust kit's `syscall`, `procfs`,
`sysfs`, `devfs`, `tmpfs` and `cgroupfs` selectors. Use `--staged --filter vfs`
for hard links, descriptor access after name reuse and dangling links on
the staged root. The `syscall/ioprio_set` case changes UID 0 I/O priorities
only inside the guest. The `syscall/prctl` case checks dumpable state;
this does not enable core file generation.

RNGK models the UID 0 kernel worker contribution to I/O priority as a shared
value because kernel workers have no POSIX task IDs. These checks cover the
syscall state, not block device scheduling. Time namespaces have distinct
nsfs identities and zero clock offsets. Writing `/proc/self/timens_offsets`
to shift the clocks is unsupported.

### ARM64 ENOSYS comparisons

Build each probe with the Zig flags above. Run each as `/probe` in a fresh
1-vCPU VM pair. Require exit status 0 and the marker on both kernels.

| Probe | Marker | Checks |
| --- | --- | --- |
| `tests/runtime_edges.c` | `RUNTIME_EDGES_OK` | Clock resolution and ticks, RR interval, robust owner death, queued signal payloads and default protection key |

See the [ARM64 syscall triage](tests/ENOSYS.md) for the tested Linux FW
configuration, implementation limits and the remaining calls by priority.

### KVM memory acceptance

Run on Linux x86_64 with KVM, host KSM advice support, and permission to
read `/proc/<child>/mem` and `/proc/<child>/pagemap` for child runners.
Use a directory on a disk filesystem for `--backing-dir`; tmpfs cannot
demonstrate a reduction in file-backed residency.

```sh
# Set to the bundle directory printed by `mise run kernel -- build`.
export PVISOR_BUILD_NATIVE_KERNEL_BUNDLE=/absolute/path/to/bundle
mise exec -- cargo build --locked -p pvisor --example native_memory_case
mise exec -- rustc --edition=2024 --target x86_64-unknown-linux-musl \
  -C linker=rust-lld -C opt-level=2 guest/kernel/tests/memory_guest.rs \
  -o target/native-memory-guest
python3 guest/kernel/tests/memory.py --binary target/debug/examples/native_memory_case \
  --guest target/native-memory-guest --backing-dir target
```

Repeat with `--firmware /absolute/path/to/libkrunfw.so.5` to run the same
memory checks on the Linux guest. Use the path printed by `mise run fw -- build`.

The probe checks KSM advice and guest readback without claiming KSM merges or
changing the host scanner. It measures host residency before and after manual
file-backed offload, then verifies the same workload's bytes after resume. Two
separate VMs must map identical workload pages to the same physical-pool file
slots before one writes. The writer verifies its changes, the other VM verifies
the original bytes, and both must exit through the guest supervisor.

These are host memory mechanisms. The memory probe does not exercise
cooperative idle offload. Snapshot/restore COW is unsupported; the physical
pool tests live sharing, not snapshot-backed cloning.

### x86_64 vCPU/RAM matrix

Build the native payload and the VM API probe, then run the matrix on a host
with `/dev/kvm`. Use the static guest compiled above:

```sh
export PVISOR_BUILD_NATIVE_KERNEL_BUNDLE="$(mise run kernel -- build -j4)"
mise exec -- cargo build --locked -p pvisor-vm --example vm_api_case
python3 guest/kernel/tests/resource_matrix.py \
  --binary target/debug/examples/vm_api_case \
  --guest target/native-kernel-smoke-guest --repeat 3
```

The matrix covers odd CPU counts, the 16→17 MiB admission step, and up to
64 vCPUs. Each case checks that the initial affinity mask contains exactly the
configured CPUs and that concurrent userspace threads actually execute on
every vCPU. It also checks named stdio, shared-rootfs contents and authenticated
exit status. Use `--case VCPUS:MIB` (repeatable) to target particular pairs.
Each run gets a fresh rootfs and has a 30-second deadline; increase `--timeout`
on hosts with fewer physical CPUs.

`syscall/sched_setaffinity` checks that `fork` and `pthread_create` inherit a singleton
CPU mask, run on that CPU, and keep the inherited mask after the creator
changes its own. It also checks exec inheritance, partial input words,
failed updates, repeated remote mask changes and waking a fair peer on
an idle CPU. See the [scheduling probes](../../crates/pvisor-linux-compat/src/linux/scheduler.rs).
Run `mise run linux-compat -- check --cpus 2 --filter syscall/sched_setaffinity`.

The `syscall/fork/concurrent-cow` and `syscall/madvise/remote-discard`
probes need at least three vCPUs. They check
parent/child private writes with active sibling threads, remote visibility
after `MADV_DONTNEED` across 96 alternating protection ranges, and partial
discard across a hole. `tests/rcu_idle.c` checks anonymous memory
reclamation while another vCPU stays idle. Its single-vCPU `discard` mode
checks reclamation across repeated 64 KiB `MADV_DONTNEED` calls without
an intervening sleep or yield and verifies zero-fill on reuse.
A new RCU grace period wakes
halted x86 vCPUs to report from task context, not from the interrupt handler.
Each CPU reports once per generation. Task switches, idle transitions and
eligible returns to user mode drain at most 32 callbacks each. This allows
a syscall loop to release evicted pages without waiting for another runnable
task. A CPU cannot halt while ready callbacks remain.
`procfs/maps/concurrent-copyout` reads `/proc/self/maps` into untouched
buffers while another thread changes mappings.

The x86 image starts at 2 MiB. The guest uses 64 KiB task
stacks. Virtio-fs small DMA pools grow on demand per device. Each direction
retains at most one control buffer of up to one page for the next request of
the same length. Reuse requires exclusive ownership: neither an in-flight
descriptor nor a caller parsing a reply may still hold the buffer.
Each direction's large arena is shared across devices and reserved on its first allocation over
one page. Together the arenas use at most one eighth of usable RAM (up to
16 MiB total); requests that do not fit use per-request DMA. Network pools
are created only for a discovered NIC: RX pages are posted at device start,
and TX pages are allocated on use. Each AP releases its boot stack
after switching to its first task. Startup still needs all of those stacks
and the per-CPU kernel workers still consume RAM as vCPU count rises.

For a footprint comparison, build `tests/boot_memory.rs` like `tests/guest.rs`
and run it with `vm_api_case --task-stdio` in a fresh root. Keep stdin open.
At `BOOT_MEMORY_READY`, record the guest's `MemFree` and the runner's
`/proc/<pid>/smaps_rollup` `Pss`, then write `!` to stdin and require exit 0.
Compare identical guest binaries, vCPU/RAM and shares. Guest free pages and
host residency are different measurements; neither is a VM density limit.

## License

This imported source is primarily MPL-2.0, not Apache-2.0. See `LICENSE-MPL`,
`.licenserc.yaml`, per-file notices and `IMPORT.md`. Keep modified source and
applicable license notices with redistributed kernels. See `IMPORT.md` for
the matching Linux vDSO sources and rebuild procedure.
