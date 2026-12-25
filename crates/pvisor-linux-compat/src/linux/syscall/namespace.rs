// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::{
    os::unix::{fs::MetadataExt, process::CommandExt},
    thread,
};

const TIME: &str = "/proc/self/ns/time";
const PENDING: &str = "/proc/self/ns/time_for_children";
const NEWTIME: i32 = 0x80;
const MIXED: i32 = NEWTIME | libc::CLONE_FILES | libc::CLONE_FS;

pub(super) fn register(s: &mut Suite) {
    s.contract("syscall/unshare/time-and-files", Scope::Portable, mixed);
    s.contract("syscall/setns/time-inheritance", Scope::Portable, time);
    s.contract("syscall/ptrace/child-resume", Scope::Portable, trace);
    s.contract(
        "syscall/ioprio_set/group-and-clone",
        Scope::Portable,
        priority,
    );
}

fn id(path: &str) -> Result<u64> {
    Ok(fs::metadata(path)?.ino())
}

fn mixed() -> Result<()> {
    let file = File::open(TIME)?;
    let fd = file.as_raw_fd();
    // SAFETY: the worker closes its private copy, not the parent's descriptor.
    unsafe {
        libc::umask(0o022);
        thread::spawn(move || -> Result<()> {
            ensure!(rc(libc::setns(fd, NEWTIME).into()) == -i64::from(libc::EUSERS));
            ok(libc::unshare(MIXED))?;
            ok(libc::close(fd))?;
            libc::umask(0o077);
            Ok(())
        })
        .join()
        .unwrap()?;
        ensure!(libc::umask(0o022) == 0o022 && libc::fcntl(fd, libc::F_GETFD) >= 0);
        drop(file);
        let mnt = id("/proc/self/ns/mnt")?;
        let time = id(TIME)?;
        ok(libc::unshare(libc::CLONE_NEWNS | NEWTIME))?;
        ensure!(id("/proc/self/ns/mnt")? != mnt && id(TIME)? == time && id(PENDING)? != time);
    }
    Ok(())
}

fn time() -> Result<()> {
    let original = id(TIME)?;
    ensure!(id(PENDING)? == original);
    ok(unsafe { libc::unshare(NEWTIME) })?;
    let next = id(PENDING)?;
    ensure!(next != original && id(TIME)? == original);
    thread::spawn(move || -> Result<()> {
        ensure!(id(TIME)? == original && id(PENDING)? != original);
        Ok(())
    })
    .join()
    .unwrap()?;
    let pid = child(|| {
        ensure!(id(TIME)? == next && id(PENDING)? == next);
        ok(unsafe { libc::unshare(NEWTIME) })?;
        Err(Command::new("/probe")
            .arg0("compat-time-ns")
            .arg(id(PENDING)?.to_string())
            .exec()
            .into())
    })?;
    ensure!(wait(pid, 0)? == 0 && id(TIME)? == original && id(PENDING)? == next);
    let pending = File::open(PENDING)?;
    // SAFETY: namespace operations affect only this child and its worker.
    unsafe {
        ok(libc::unshare(NEWTIME))?;
        ensure!(id(PENDING)? != next && id(TIME)? == original);
        ok(libc::setns(pending.as_raw_fd(), NEWTIME))?;
        ensure!(id(TIME)? == next && id(PENDING)? == next);
        ok(libc::setuid(23456))?;
        ensure!(rc(libc::unshare(NEWTIME).into()) == -i64::from(libc::EPERM));
        ensure!(id(TIME)? == next && id(PENDING)? == next);
        let fd = ok(libc::dup(1))?;
        libc::umask(0o022);
        thread::spawn(move || -> Result<()> {
            ensure!(rc(libc::unshare(MIXED).into()) == -i64::from(libc::EPERM));
            ok(libc::close(fd))?;
            libc::umask(0o077);
            Ok(())
        })
        .join()
        .unwrap()?;
        ensure!(rc(libc::fcntl(fd, libc::F_GETFD).into()) == -i64::from(libc::EBADF));
        ensure!(libc::umask(0o022) == 0o077);
    }
    Ok(())
}

fn trace() -> Result<()> {
    // SAFETY: the sole tracee is this case's own child. No memory is accessed.
    unsafe {
        let request =
            |op: i64, pid: i32, arg: i32| rc(libc::syscall(libc::SYS_ptrace, op, pid, 0, arg));
        for pid in [0, libc::getpid()] {
            ensure!(request(-1, pid, 0) == -i64::from(libc::ESRCH));
        }
        ensure!(request(libc::PTRACE_CONT as _, 0, -1) == -i64::from(libc::ESRCH));
        let pid = child(|| {
            ensure!(request(libc::PTRACE_TRACEME as _, 0, 0) == 0);
            ok(libc::raise(libc::SIGSTOP))?;
            Ok(())
        })?;
        ensure!(libc::WIFSTOPPED(wait(pid, 0)?));
        ensure!(request(-1, pid, 0) == -i64::from(libc::EIO));
        ensure!(request(libc::PTRACE_CONT as _, pid, 0) == 0);
        ensure!(wait(pid, 0)? == 0);
    }
    Ok(())
}

fn priority() -> Result<()> {
    const THREAD: i32 = 1;
    const GROUP: i32 = 2;
    const USER: i32 = 3;
    const RT: i64 = 1 << 13;
    const BE: i64 = 2 << 13;
    const IDLE: i64 = 3 << 13;
    // SAFETY: the guest has no external workloads. The CLONE_IO child
    // shares only the I/O context and exits directly after setting priority.
    unsafe {
        let get = |which: i32, who: i32| rc(libc::syscall(libc::SYS_ioprio_get, which, who));
        let set =
            |which: i32, who: i32, p: i64| rc(libc::syscall(libc::SYS_ioprio_set, which, who, p));
        ok(libc::setpgid(0, 0))?;
        ensure!(set(THREAD, 0, 0) == 0 && get(THREAD, 0) == 0);
        ok(libc::setpriority(libc::PRIO_PROCESS, 0, 10))?;
        ensure!(get(GROUP, libc::getpgrp()) == BE + 6);
        ensure!(set(THREAD, 0, BE + 13) == 0 && get(THREAD, libc::getpid()) == BE + 13);
        for p in [1, 4 << 13] {
            ensure!(set(THREAD, 0, p) == -i64::from(libc::EINVAL));
        }
        ensure!(get(THREAD, 0) == BE + 13);
        ensure!(
            get(GROUP, -1) == -i64::from(libc::ESRCH)
                && set(USER, -1, BE) == -i64::from(libc::ESRCH)
        );
        ensure!(set(THREAD, 0, BE + 5) == 0);
        let (mut ready, mut notify) = io::pipe()?;
        let (mut done, mut resume) = io::pipe()?;
        let pid = child(|| {
            ensure!(get(THREAD, 0) == BE + 5 && set(THREAD, 0, BE + 2) == 0);
            notify.write_all(b"x")?;
            done.read_exact(&mut [0])?;
            ensure!(get(THREAD, 0) == IDLE);
            Ok(())
        })?;
        ready.read_exact(&mut [0])?;
        ensure!(get(THREAD, 0) == BE + 5 && get(GROUP, 0) == BE + 2);
        ensure!(set(GROUP, libc::getpgrp(), IDLE) == 0);
        ensure!(get(THREAD, pid) == IDLE && get(THREAD, 0) == IDLE);
        resume.write_all(b"x")?;
        ensure!(wait(pid, 0)? == 0);
        let pid = libc::syscall(
            libc::SYS_clone,
            (libc::CLONE_IO | libc::SIGCHLD) as u32,
            0,
            0,
            0,
            0,
        );
        if pid == 0 {
            libc::_exit(i32::from(set(THREAD, 0, BE + 1) != 0))
        }
        ensure!(pid > 0 && wait(pid as _, 0)? == 0 && get(THREAD, 0) == BE + 1);
        ensure!(set(USER, 0, BE + 7) == 0 && get(USER, 0) == BE + 7);
        ensure!(set(USER, 0, 0) == 0 && get(USER, 0) == RT + 4);
        ok(libc::setuid(23456))?;
        ensure!(set(USER, 23456, BE + 3) == 0 && get(USER, 0) == BE + 3);
        ensure!(set(USER, 0, BE) == -i64::from(libc::EPERM));
        ensure!(set(THREAD, 0, RT) == -i64::from(libc::EPERM));
        ensure!(set(THREAD, libc::getppid(), BE) == -i64::from(libc::EPERM));
        ensure!(get(THREAD, 0) == BE + 3);
    }
    Ok(())
}
