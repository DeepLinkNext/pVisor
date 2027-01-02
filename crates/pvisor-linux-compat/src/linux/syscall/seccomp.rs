// SPDX-License-Identifier: MPL-2.0

use super::*;
use libc::{SECCOMP_RET_ALLOW, SECCOMP_RET_ERRNO, sock_filter, sock_fprog};
use std::{os::unix::process::CommandExt, sync::mpsc, thread, time::Duration};

pub(super) fn register(s: &mut Suite) {
    s.contract("syscall/seccomp/validation", Scope::Portable, validation);
    s.contract("syscall/seccomp/tsync", Scope::Portable, synchronize);
    s.contract("syscall/seccomp/tsync-conflict", Scope::Portable, conflict);
    s.contract("syscall/seccomp/argument", Scope::Portable, argument);
    s.contract("syscall/seccomp/dispatch", Scope::Portable, dispatch);
    s.contract("syscall/seccomp/inheritance", Scope::Portable, inheritance);
    s.contract("syscall/seccomp/kill", Scope::Portable, kill);
}

fn insn(code: u16, k: u32, jt: u8, jf: u8) -> sock_filter {
    sock_filter { code, k, jt, jf }
}

fn deny(nr: i64, action: u32) -> [sock_filter; 4] {
    [
        insn(0x20, 0, 0, 0),
        insn(0x15, nr as u32, 0, 1),
        insn(0x06, action, 0, 0),
        insn(0x06, SECCOMP_RET_ALLOW, 0, 0),
    ]
}

fn install(code: &[sock_filter], flags: u64, prctl: bool) -> i64 {
    let program = sock_fprog {
        len: code.len().try_into().unwrap(),
        filter: code.as_ptr().cast_mut(),
    };
    // SAFETY: the program and its backing instructions outlive the syscall.
    unsafe {
        if prctl {
            return rc(libc::prctl(libc::PR_SET_SECCOMP, 2, &program, 0, 0).into());
        }
        rc(libc::syscall(libc::SYS_seccomp, 1, flags, &program))
    }
}

fn restrict() -> Result<()> {
    // SAFETY: this change only affects the disposable probe child.
    ok(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) })?;
    Ok(())
}

fn validation() -> Result<()> {
    nobody()?;
    let code = deny(libc::SYS_getppid, SECCOMP_RET_ERRNO | 1);
    ensure!(install(&code, 0, false) == -i64::from(libc::EACCES));
    restrict()?;
    let invalid = -i64::from(libc::EINVAL);
    ensure!(install(&code, 1 << 30, false) == invalid);
    for bad in [
        insn(0x20, 64, 0, 0),
        insn(0x20, 1, 0, 0),
        insn(0x15, 0, 1, 0),
    ] {
        ensure!(install(&[bad, code[3]], 0, false) == invalid);
    }
    ensure!(install(&code[..2], 0, false) == invalid);
    // SAFETY: a null filter requests the kernel's bad-pointer error.
    unsafe {
        ensure!(
            rc(libc::prctl(libc::PR_SET_SECCOMP, 2, 0, 0, 0).into()) == -i64::from(libc::EFAULT)
        );
        ensure!(libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) == 0);
    }
    Ok(())
}

fn synchronize() -> Result<()> {
    let (ready, started) = mpsc::channel();
    let (go, resume) = mpsc::channel();
    let sibling = thread::spawn(move || -> Result<()> {
        ready.send(())?;
        resume.recv_timeout(Duration::from_secs(3))?;
        // SAFETY: query the current task, no pointer arguments.
        unsafe {
            ensure!(libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) == 2);
            ensure!(libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1);
            ensure!(rc(libc::syscall(libc::SYS_getppid)) == -i64::from(libc::EACCES));
        }
        Ok(())
    });
    started.recv_timeout(Duration::from_secs(3))?;
    restrict()?;
    let code = deny(libc::SYS_getppid, SECCOMP_RET_ERRNO | libc::EACCES as u32);
    ensure!(install(&code, 1, false) == 0);
    go.send(())?;
    sibling.join().unwrap()?;
    Ok(())
}

fn conflict() -> Result<()> {
    restrict()?;
    let (ready, started) = mpsc::channel();
    let (go, resume) = mpsc::channel();
    let sibling = thread::spawn(move || -> Result<()> {
        let local = deny(libc::SYS_getppid, SECCOMP_RET_ERRNO | libc::EPERM as u32);
        ensure!(install(&local, 0, false) == 0);
        // SAFETY: only reads the calling thread's ID.
        ready.send(unsafe { libc::gettid() })?;
        resume.recv_timeout(Duration::from_secs(3))?;
        check_inherited()
    });
    let tid = started.recv_timeout(Duration::from_secs(3))?;
    let proposed = deny(libc::SYS_getppid, SECCOMP_RET_ERRNO | libc::EACCES as u32);
    ensure!(install(&proposed, 1, false) == i64::from(tid));
    // SAFETY: getppid takes no arguments and only returns a process ID.
    ensure!(unsafe { libc::syscall(libc::SYS_getppid) } >= 0);
    go.send(())?;
    sibling.join().unwrap()?;
    Ok(())
}

fn argument() -> Result<()> {
    restrict()?;
    // Deny only the selected PR_GET_DUMPABLE call, not all prctl operations.
    let program = [
        insn(0x20, 0, 0, 0),
        insn(0x15, libc::SYS_prctl as u32, 0, 3),
        insn(0x20, 16, 0, 0),
        insn(0x15, libc::PR_GET_DUMPABLE as u32, 0, 1),
        insn(0x06, SECCOMP_RET_ERRNO | libc::EACCES as u32, 0, 0),
        insn(0x06, SECCOMP_RET_ALLOW, 0, 0),
    ];
    ensure!(install(&program, 0, false) == 0);
    // SAFETY: both queries use scalar arguments.
    unsafe {
        ensure!(
            rc(libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0).into()) == -i64::from(libc::EACCES)
        );
        ensure!(libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) == 2);
    }
    Ok(())
}

fn dispatch() -> Result<()> {
    let pid = child(|| {
        restrict()?;
        for nr in [libc::SYS_execve, libc::SYS_getpid] {
            ensure!(install(&deny(nr, SECCOMP_RET_ERRNO | libc::EACCES as u32), 0, false) == 0);
        }
        // SAFETY: the blocked execve must not inspect the null argument vectors.
        unsafe {
            for _ in 0..8 {
                ensure!(rc(libc::syscall(libc::SYS_getpid)) == -i64::from(libc::EACCES));
            }
            ensure!(
                rc(libc::syscall(libc::SYS_execve, c"/missing".as_ptr(), 0, 0))
                    == -i64::from(libc::EACCES)
            );
        }
        Ok(())
    })?;
    ensure!(wait(pid, 0)? == 0);
    Ok(())
}

fn inheritance() -> Result<()> {
    restrict()?;
    let mut code = deny(libc::SYS_getppid, SECCOMP_RET_ERRNO | libc::EPERM as u32);
    ensure!(install(&code, 0, true) == 0);
    code[2].k = SECCOMP_RET_ALLOW;
    ensure!(install(&code, 0, false) == 0);
    check_inherited()?;
    let pid = child(|| {
        check_inherited()?;
        Err(Command::new("/probe").arg0("compat-seccomp").exec().into())
    })?;
    ensure!(wait(pid, 0)? == 0);
    Ok(())
}

pub(super) fn check_inherited() -> Result<()> {
    // SAFETY: no pointer arguments. A later allow must not undo a denial.
    ensure!(unsafe { rc(libc::syscall(libc::SYS_getppid)) } == -i64::from(libc::EPERM));
    Ok(())
}

fn kill() -> Result<()> {
    let pid = child(|| {
        restrict()?;
        let code = deny(libc::SYS_getppid, libc::SECCOMP_RET_KILL_PROCESS);
        ensure!(install(&code, 0, false) == 0);
        // SAFETY: this call must terminate only the nested case child.
        unsafe { libc::syscall(libc::SYS_getppid) };
        anyhow::bail!("blocked call returned")
    })?;
    let status = wait(pid, 0)?;
    ensure!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGSYS);
    Ok(())
}
