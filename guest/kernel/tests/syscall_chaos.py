# SPDX-License-Identifier: MPL-2.0
"""Compare a seeded AArch64 syscall schedule in fresh Linux FW and RNGK VMs."""

import argparse
import csv
import os
import random
import re
import shutil
import subprocess
import tempfile
from collections import Counter
from pathlib import Path

# Linux FW 6.12, arch/arm64/include/generated/uapi/asm/unistd_64.h
ABI = {}
ABI.update(
    zip(
        range(0, 244),
        """
io_setup io_destroy io_submit io_cancel io_getevents setxattr lsetxattr fsetxattr getxattr
lgetxattr fgetxattr listxattr llistxattr flistxattr removexattr lremovexattr fremovexattr getcwd
lookup_dcookie eventfd2 epoll_create1 epoll_ctl epoll_pwait dup dup3 fcntl inotify_init1
inotify_add_watch inotify_rm_watch ioctl ioprio_set ioprio_get flock mknodat mkdirat unlinkat
symlinkat linkat renameat umount2 mount pivot_root nfsservctl statfs fstatfs truncate ftruncate
fallocate faccessat chdir fchdir chroot fchmod fchmodat fchownat fchown openat close vhangup pipe2
quotactl getdents64 lseek read write readv writev pread64 pwrite64 preadv pwritev sendfile
pselect6 ppoll signalfd4 vmsplice splice tee readlinkat newfstatat fstat sync fsync fdatasync
sync_file_range timerfd_create timerfd_settime timerfd_gettime utimensat acct capget capset
personality exit exit_group waitid set_tid_address unshare futex set_robust_list get_robust_list
nanosleep getitimer setitimer kexec_load init_module delete_module timer_create timer_gettime
timer_getoverrun timer_settime timer_delete clock_settime clock_gettime clock_getres
clock_nanosleep syslog ptrace sched_setparam sched_setscheduler sched_getscheduler sched_getparam
sched_setaffinity sched_getaffinity sched_yield sched_get_priority_max sched_get_priority_min
sched_rr_get_interval restart_syscall kill tkill tgkill sigaltstack rt_sigsuspend rt_sigaction
rt_sigprocmask rt_sigpending rt_sigtimedwait rt_sigqueueinfo rt_sigreturn setpriority getpriority
reboot setregid setgid setreuid setuid setresuid getresuid setresgid getresgid setfsuid setfsgid
times setpgid getpgid getsid setsid getgroups setgroups uname sethostname setdomainname getrlimit
setrlimit getrusage umask prctl getcpu gettimeofday settimeofday adjtimex getpid getppid getuid
geteuid getgid getegid gettid sysinfo mq_open mq_unlink mq_timedsend mq_timedreceive mq_notify
mq_getsetattr msgget msgctl msgrcv msgsnd semget semctl semtimedop semop shmget shmctl shmat shmdt
socket socketpair bind listen accept connect getsockname getpeername sendto recvfrom setsockopt
getsockopt shutdown sendmsg recvmsg readahead brk munmap mremap add_key request_key keyctl clone
execve mmap fadvise64 swapon swapoff mprotect msync mlock munlock mlockall munlockall mincore
madvise remap_file_pages mbind get_mempolicy set_mempolicy migrate_pages move_pages
rt_tgsigqueueinfo perf_event_open accept4 recvmmsg
""".split(),
        strict=True,
    )
)
ABI.update(
    zip(
        range(260, 295),
        """
wait4 prlimit64 fanotify_init fanotify_mark name_to_handle_at open_by_handle_at clock_adjtime
syncfs setns sendmmsg process_vm_readv process_vm_writev kcmp finit_module sched_setattr
sched_getattr renameat2 seccomp getrandom memfd_create bpf execveat userfaultfd membarrier mlock2
copy_file_range preadv2 pwritev2 pkey_mprotect pkey_alloc pkey_free statx io_pgetevents rseq
kexec_file_load
""".split(),
        strict=True,
    )
)
ABI.update(
    zip(
        range(424, 463),
        """
pidfd_send_signal io_uring_setup io_uring_enter io_uring_register open_tree move_mount fsopen
fsconfig fsmount fspick pidfd_open clone3 close_range openat2 pidfd_getfd faccessat2
process_madvise epoll_pwait2 mount_setattr quotactl_fd landlock_create_ruleset landlock_add_rule
landlock_restrict_self memfd_secret process_mrelease futex_waitv set_mempolicy_home_node cachestat
fchmodat2 map_shadow_stack futex_wake futex_wait futex_requeue statmount listmount
lsm_get_self_attr lsm_set_self_attr lsm_list_modules mseal
""".split(),
        strict=True,
    )
)


def dispatch():
    arch = Path(__file__).resolve().parents[1] / "kernel/core/src/syscall/arch"
    numbers = {
        int(n)
        for file in ("generic.rs", "arm.rs")
        for n in re.findall(r"^\s*SYS_\w+\s*=\s*(\d+)\s*=>", (arch / file).read_text(), re.M)
    }
    if not numbers or numbers - ABI.keys():
        raise ValueError(f"check RNGK dispatch table and ABI inventory: {numbers - ABI.keys()}")
    return numbers


def schedule(seed, rounds, selected):
    rng = random.Random(seed)
    for turn in range(rounds):
        batch = []
        for nr, name in ABI.items():
            nonce = rng.randrange(1 << 16)
            mode = turn if turn < 3 else rng.randrange(3)
            batch.append((name, f"{nr}:{mode}:{nonce}"))
        rng.shuffle(batch)
        yield [token for name, token in batch if not selected or name in selected]


def run_vm(runner, probe, kernel, batch, timeout):
    env = {k: v for k, v in os.environ.items() if not k.startswith("PVISOR_")}
    env["PVISOR_GUEST_KERNEL"] = kernel
    if kernel != "rust-native":
        env["PVISOR_VM_FS_WRITEBACK"] = "1"
    with tempfile.TemporaryDirectory() as directory:
        root, stage = Path(directory) / "root", Path(directory) / "stage"
        stage.mkdir()
        for name in ("dev", "proc", "sys", "tmp"):
            (root / name).mkdir(parents=True)
        shutil.copy(probe, root / "probe")
        command = [
            runner,
            "--rootfs",
            root,
            "--stage-workspace",
            stage,
            *(["--require-root-wal"] if kernel == "rust-native" else []),
            "--cpus",
            "1",
            "--memory",
            "256",
            "--task-stdio",
            "--",
            "/probe",
            *batch,
        ]
        return subprocess.run(command, input=b"", capture_output=True, timeout=timeout, env=env)


def parse(output, batch):
    header, *records = output.splitlines()
    if not header.startswith("aarch64 ") or len(records) != len(batch):
        raise ValueError(f"unexpected guest output: {header!r}, {len(records)}/{len(batch)} rows")
    results = {}
    for expected, record in zip(batch, records, strict=True):
        token, result = record.split()
        if token != expected or token in results or not re.fullmatch(r"-?\d+/-?\d+", result):
            raise ValueError(f"expected {expected}, got {record}")
        results[token] = result
    return header, results


def classify(left, right):
    if left == right:
        return "both_enosys" if left == "-38/0" else "same"
    if right == "-38/0":
        return "rngk_enosys"
    if left == "-38/0":
        return "linux_enosys"
    return "different"


def compare(args, label, batch, parse_output=parse):
    pair = []
    for kernel in ("linux", "rust-native"):
        log = args.output / f"{label}-{kernel}"
        try:
            result = run_vm(args.runner, args.probe, kernel, batch, args.timeout)
        except subprocess.TimeoutExpired as error:
            log.with_suffix(".out").write_bytes(error.stdout or b"")
            log.with_suffix(".err").write_bytes(error.stderr or b"")
            raise RuntimeError(f"VM timed out: {log}") from error
        log.with_suffix(".out").write_bytes(result.stdout)
        log.with_suffix(".err").write_bytes(result.stderr)
        if result.returncode:
            raise RuntimeError(f"VM exited {result.returncode}: {log}")
        pair.append(parse_output(result.stdout.decode(), batch))
    (linux, left), (rngk, right) = pair
    if linux == rngk:
        raise ValueError(f"identical kernel identity: {linux}")
    return left, right


def recheck(args, differences):
    changed = 0
    with (args.output / "isolated.csv").open("w", newline="") as file:
        writer = csv.writer(file)
        writer.writerow(
            ("name", "token", "linux", "rngk", "isolated_linux", "isolated_rngk", "reproduced")
        )
        for nr, (token, linux, rngk) in sorted(differences.items()):
            left, right = compare(args, f"isolated-{nr}", [token])
            same = (linux, rngk) == (left[token], right[token])
            changed += not same
            writer.writerow((ABI[nr], token, linux, rngk, left[token], right[token], same))
            file.flush()
    print(f"isolated replay: {len(differences) - changed}/{len(differences)} reproduced")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runner", type=Path, required=True)
    parser.add_argument("--probe", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--seed", type=int, default=291)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--only", nargs="+", choices=list(ABI.values()))
    parser.add_argument("--timeout", type=int, default=45)
    parser.add_argument(
        "--recheck",
        action="store_true",
        help="rerun the first difference per syscall in its own VM pair",
    )
    args = parser.parse_args()
    if not 1 <= args.rounds <= 100 or not 1 <= args.timeout <= 300:
        parser.error("expected 1–100 rounds and 1–300 seconds per VM")
    implemented = dispatch()
    totals = Counter()
    differences = {}
    args.output.mkdir(parents=True, exist_ok=False)
    with (args.output / "results.csv").open("w", newline="") as file:
        writer = csv.writer(file)
        writer.writerow(
            ("seed", "round", "nr", "name", "dispatch", "mode", "nonce", "linux", "rngk", "verdict")
        )
        for turn, batch in enumerate(schedule(args.seed, args.rounds, args.only)):
            left, right = compare(args, turn, batch)
            for token in batch:
                nr, mode, nonce = map(int, token.split(":"))
                verdict = classify(left[token], right[token])
                totals[verdict] += 1
                if left[token] != right[token]:
                    differences.setdefault(nr, (token, left[token], right[token]))
                writer.writerow(
                    (
                        args.seed,
                        turn,
                        nr,
                        ABI[nr],
                        nr in implemented,
                        mode,
                        nonce,
                        left[token],
                        right[token],
                        verdict,
                    )
                )
            file.flush()
            print(f"round {turn}, cumulative {dict(totals)}", flush=True)
    if args.recheck:
        recheck(args, differences)
    return int(bool(differences))


if __name__ == "__main__":
    raise SystemExit(main())
