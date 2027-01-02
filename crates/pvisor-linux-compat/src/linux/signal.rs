// SPDX-License-Identifier: MPL-2.0

use super::{support::*, *};
use libc::{SIG_BLOCK, SIG_SETMASK, SIG_UNBLOCK, SIGCONT, SIGKILL, SIGSTOP, SIGTSTP, SIGUSR1};
use std::{
    io::Read,
    mem,
    os::{fd::AsRawFd, unix::thread::JoinHandleExt},
    ptr,
    sync::atomic::{AtomicI32, Ordering::SeqCst},
    thread,
    time::Duration,
};

mod lifecycle;
pub(super) use lifecycle::after_exec;

pub(super) fn register(s: &mut Suite) {
    lifecycle::register(s);
    s.contract("procfs/status/signal-masks", Scope::Portable, || {
        install(libc::SIGQUIT, 0)?;
        change(SIG_BLOCK, &[SIGUSR1])?;
        // SAFETY: change only this case process's disposition.
        ensure!(unsafe { libc::signal(libc::SIGUSR2, libc::SIG_IGN) } != libc::SIG_ERR);
        for path in ["/proc/self/status", "/proc/thread-self/status"] {
            let status = fs::read_to_string(path)?;
            for (field, sig) in [
                ("SigCgt:", libc::SIGQUIT),
                ("SigIgn:", libc::SIGUSR2),
                ("SigBlk:", SIGUSR1),
            ] {
                let value = status
                    .lines()
                    .find_map(|s| s.strip_prefix(field))
                    .context("signal mask")?
                    .trim();
                ensure!(
                    value.len() == 16 && u64::from_str_radix(value, 16)? & (1 << (sig - 1)) != 0
                );
            }
        }
        Ok(())
    });
    for (name, code, status) in [
        ("exit", libc::CLD_EXITED, 7),
        ("kill", libc::CLD_KILLED, SIGKILL),
    ] {
        s.contract(
            format!("syscall/signalfd/child-{name}"),
            Scope::Portable,
            move || unsafe {
                change(SIG_BLOCK, &[libc::SIGCHLD])?;
                let mask = signal_set(&[libc::SIGCHLD])?;
                let fd = owned(libc::signalfd(
                    -1,
                    &mask,
                    libc::SFD_CLOEXEC | libc::SFD_NONBLOCK,
                ))?;
                let pid = child(|| {
                    if code == libc::CLD_KILLED {
                        libc::raise(SIGKILL);
                    }
                    libc::_exit(status)
                })?;
                ensure!(poll(&fd, libc::POLLIN, 2000)? == libc::POLLIN);
                let mut info: libc::signalfd_siginfo = mem::zeroed();
                ensure!(
                    libc::read(
                        fd.as_raw_fd(),
                        ptr::from_mut(&mut info).cast(),
                        size_of_val(&info)
                    ) == 128
                );
                ensure!(
                    info.ssi_signo == libc::SIGCHLD as u32
                        && info.ssi_errno == 0
                        && info.ssi_uid == libc::getuid()
                );
                ensure!(
                    (info.ssi_pid as i32, info.ssi_code, info.ssi_status) == (pid, code, status)
                );
                let mut event = mem::zeroed();
                ok(libc::waitid(
                    libc::P_PID,
                    pid as _,
                    &mut event,
                    libc::WEXITED | libc::WNOWAIT,
                ))?;
                ensure!((event.si_pid(), event.si_code, event.si_status()) == (pid, code, status));
                ensure!(poll(&fd, libc::POLLIN, 0)? == 0);
                let reaped = wait(pid, 0)?;
                if code == libc::CLD_KILLED {
                    ensure!(libc::WIFSIGNALED(reaped) && libc::WTERMSIG(reaped) == status);
                } else {
                    ensure!(libc::WIFEXITED(reaped) && libc::WEXITSTATUS(reaped) == status);
                }
                ensure!(
                    rc(libc::waitpid(pid, ptr::null_mut(), libc::WNOHANG).into())
                        == -i64::from(libc::ECHILD)
                );
                ensure!(poll(&fd, libc::POLLIN, 0)? == 0);
                Ok(())
            },
        );
    }
    s.contract("syscall/ppoll/restore-mask", Scope::Portable, mask);
    s.contract(
        "syscall/kill/concurrent-delivery",
        Scope::Portable,
        concurrent,
    );
    for (name, flags) in [("eintr", 0), ("restart", libc::SA_RESTART)] {
        s.contract(format!("syscall/read/{name}"), Scope::Portable, move || {
            interrupted(flags)
        });
    }
    for (name, sig, ignore) in [
        ("continue", SIGCONT, false),
        ("ignore-continue", SIGCONT, true),
        ("kill", SIGKILL, false),
    ] {
        s.contract(
            format!("syscall/kill/stopped-{name}"),
            Scope::Portable,
            move || stopped(sig, ignore),
        );
    }
    for (op, thread) in [("kill", false), ("tgkill", true)] {
        s.contract(
            format!("syscall/{op}/masked-continue"),
            Scope::Portable,
            move || masked(thread),
        );
    }
    #[cfg(target_arch = "x86_64")]
    s.contract(
        "syscall/ptrace/syscall-stops",
        Scope::Portable,
        syscall_stops,
    );
}

static RECEIVED: AtomicI32 = AtomicI32::new(0);
static NOTIFY: AtomicI32 = AtomicI32::new(-1);

extern "C" fn handler(signal: i32) {
    RECEIVED.fetch_add(1, SeqCst);
    let fd = NOTIFY.load(SeqCst);
    // SAFETY: write and _exit are async-signal-safe. Only interrupted()
    // publishes a notification pipe, kept open until the child exits.
    if !matches!(signal, SIGUSR1 | SIGCONT)
        || (fd >= 0 && unsafe { libc::write(fd, b"!".as_ptr().cast(), 1) } != 1)
    {
        unsafe { libc::_exit(1) }
    }
}

fn install(sig: i32, flags: i32) -> Result<()> {
    // SAFETY: initialized handler and empty mask, scoped to a case process.
    unsafe {
        let mut action: libc::sigaction = mem::zeroed();
        action.sa_sigaction = handler as *const () as libc::sighandler_t;
        action.sa_flags = flags;
        ok(libc::sigemptyset(&mut action.sa_mask))?;
        ok(libc::sigaction(sig, &action, ptr::null_mut()))?;
    }
    Ok(())
}

fn signal_set(signals: &[i32]) -> Result<libc::sigset_t> {
    unsafe {
        let mut mask = mem::zeroed();
        ok(libc::sigemptyset(&mut mask))?;
        for &sig in signals {
            ok(libc::sigaddset(&mut mask, sig))?;
        }
        Ok(mask)
    }
}

fn change(how: i32, signals: &[i32]) -> Result<libc::sigset_t> {
    let mask = signal_set(signals)?;
    unsafe {
        let mut previous = mem::zeroed();
        ensure!(libc::pthread_sigmask(how, &mask, &mut previous) == 0);
        Ok(previous)
    }
}

fn pending(sig: i32) -> Result<bool> {
    unsafe {
        let mut pending = mem::zeroed();
        ok(libc::sigpending(&mut pending))?;
        Ok(ok(libc::sigismember(&pending, sig))? == 1)
    }
}

fn mask() -> Result<()> {
    install(SIGUSR1, 0)?;
    change(SIG_UNBLOCK, &[SIGUSR1])?;
    let old = change(SIG_BLOCK, &[SIGUSR1])?;
    // SAFETY: a zero descriptor count allows null pollfds; ppoll restores
    // the caller's mask before returning.
    unsafe {
        let mut temp = change(SIG_BLOCK, &[])?;
        ok(libc::sigdelset(&mut temp, SIGUSR1))?;
        ensure!(libc::ppoll(ptr::null_mut(), 0, &mem::zeroed(), &temp) == 0);
        ensure!(libc::sigismember(&change(SIG_BLOCK, &[])?, SIGUSR1) == 1);
        ok(libc::kill(libc::getpid(), SIGUSR1))?;
        ensure!(pending(SIGUSR1)? && RECEIVED.load(SeqCst) == 0);
        ensure!(rc(libc::sigsuspend(&temp).into()) == -i64::from(libc::EINTR));
        ensure!(
            RECEIVED.load(SeqCst) == 1 && libc::sigismember(&change(SIG_BLOCK, &[])?, SIGUSR1) == 1
        );
        ensure!(libc::pthread_sigmask(SIG_SETMASK, &old, ptr::null_mut()) == 0);
    }
    Ok(())
}

fn interrupted(flags: i32) -> Result<()> {
    let (reader, mut writer) = io::pipe()?;
    let (mut events, mut notify) = io::pipe()?;
    let pid = fork()?;
    if pid == 0 {
        drop(events);
        drop(writer);
        unsafe {
            libc::alarm(5);
        }
        NOTIFY.store(notify.as_raw_fd(), SeqCst);
        install(SIGUSR1, flags)?;
        change(SIG_UNBLOCK, &[SIGUSR1])?;
        notify.write_all(b"R")?;
        let mut byte = 0u8;
        // SAFETY: use the raw call to observe EINTR, not read_exact's retry loop.
        let n =
            unsafe { rc(libc::read(reader.as_raw_fd(), ptr::from_mut(&mut byte).cast(), 1) as _) };
        let valid = if flags == 0 {
            n == -i64::from(libc::EINTR)
        } else {
            n == 1 && byte == b'D'
        };
        unsafe { libc::_exit(i32::from(!valid)) }
    }
    drop(reader);
    drop(notify);
    let mut byte = [0];
    events.read_exact(&mut byte)?;
    ensure!(byte == *b"R");
    loop {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
        let state = stat.rsplit_once(") ").context("process state")?.1;
        ensure!(!state.starts_with('Z'));
        if state.starts_with('S') {
            break;
        }
        thread::yield_now();
    }
    ok(unsafe { libc::kill(pid, SIGUSR1) })?;
    events.read_exact(&mut byte)?;
    ensure!(byte == *b"!");
    if flags != 0 {
        writer.write_all(b"D")?;
    }
    ensure!(wait(pid, 0)? == 0);
    Ok(())
}

fn concurrent() -> Result<()> {
    install(SIGUSR1, 0)?;
    let old = change(SIG_BLOCK, &[SIGUSR1])?;
    let (mut ack, mut send) = io::pipe()?;
    let pid = std::process::id() as i32;
    let worker = thread::spawn(move || -> Result<()> {
        change(SIG_UNBLOCK, &[SIGUSR1])?;
        for i in 0..128 {
            send.write_all(b"R")?;
            while RECEIVED.load(SeqCst) == i {
                ensure!(unsafe { libc::syscall(libc::SYS_getpid) } == i64::from(pid));
            }
            ensure!(RECEIVED.load(SeqCst) == i + 1);
        }
        Ok(())
    });
    for i in 0..128 {
        let mut byte = [0];
        ack.read_exact(&mut byte)?;
        ensure!(byte == *b"R");
        // SAFETY: the worker cannot exit before acknowledging this signal.
        unsafe {
            if i % 2 == 0 {
                ok(libc::kill(pid, SIGUSR1))?;
            } else {
                ensure!(libc::pthread_kill(worker.as_pthread_t() as _, SIGUSR1) == 0);
            }
        }
    }
    worker.join().unwrap()?;
    ensure!(RECEIVED.load(SeqCst) == 128);
    ensure!(unsafe { libc::pthread_sigmask(SIG_SETMASK, &old, ptr::null_mut()) } == 0);
    Ok(())
}

fn resume(pid: i32, sig: i32, directed: bool) -> Result<i32> {
    let status = wait(pid, libc::WUNTRACED)?;
    ensure!(libc::WIFSTOPPED(status) && libc::WSTOPSIG(status) == SIGSTOP);
    // SAFETY: PID is our stopped, unreaped child.
    unsafe {
        if directed {
            ensure!(libc::syscall(libc::SYS_tgkill, pid, pid, sig) == 0);
        } else {
            ok(libc::kill(pid, sig))?;
        }
        for _ in 0..200 {
            let mut status = 0;
            if ok(libc::waitpid(pid, &mut status, libc::WNOHANG))? == pid {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(10));
        }
        ok(libc::kill(pid, SIGKILL))?;
        wait(pid, 0)?;
        anyhow::bail!("stopped child did not exit")
    }
}

fn stopped(sig: i32, ignore: bool) -> Result<()> {
    let pid = child(|| unsafe {
        if ignore {
            ensure!(libc::signal(SIGCONT, libc::SIG_IGN) != libc::SIG_ERR);
        }
        ok(libc::raise(SIGSTOP))?;
        libc::_exit(37)
    })?;
    let status = resume(pid, sig, false)?;
    if sig == SIGKILL {
        ensure!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == sig);
    } else {
        ensure!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 37);
    }
    Ok(())
}

fn masked(directed: bool) -> Result<()> {
    let pid = child(|| unsafe {
        install(SIGCONT, 0)?;
        let signals = [SIGCONT, SIGTSTP];
        change(SIG_BLOCK, &signals)?;
        let me = libc::getpid();
        ok(libc::kill(me, SIGTSTP))?;
        ensure!(pending(SIGTSTP)?);
        ensure!(libc::syscall(libc::SYS_tgkill, me, me, SIGCONT) == 0);
        ensure!(!pending(SIGTSTP)? && pending(SIGCONT)?);
        ok(libc::kill(me, SIGTSTP))?;
        ensure!(pending(SIGTSTP)? && !pending(SIGCONT)?);
        ok(libc::raise(SIGSTOP))?;
        ensure!(RECEIVED.load(SeqCst) == 0 && pending(SIGCONT)? && !pending(SIGTSTP)?);
        change(SIG_UNBLOCK, &signals)?;
        ensure!(RECEIVED.load(SeqCst) == 1);
        Ok(())
    })?;
    ensure!(resume(pid, SIGCONT, directed)? == 0);
    Ok(())
}

#[cfg(target_arch = "x86_64")]
fn syscall_stops() -> Result<()> {
    // SAFETY: the tracee is our child. GETREGS and SETREGS use a complete
    // user_regs_struct only while it is in a syscall stop.
    unsafe {
        let pid = child(|| {
            ensure!(libc::syscall(libc::SYS_ptrace, libc::PTRACE_TRACEME, 0, 0, 0) == 0);
            ok(libc::raise(SIGSTOP))?;
            let (result, cx, r11): (i64, u64, u64);
            core::arch::asm!("syscall",inlateout("rax")libc::SYS_getpid=>result,out("rcx")cx,out("r11")r11);
            ensure!(result > 0 && cx == 0x1234 && r11 == 0x5678);
            Ok(())
        })?;
        ensure!(libc::WIFSTOPPED(wait(pid, 0)?));
        ensure!(
            libc::syscall(
                libc::SYS_ptrace,
                libc::PTRACE_SETOPTIONS,
                pid,
                0,
                libc::PTRACE_O_TRACESYSGOOD
            ) == 0
        );
        let mut stops = 0;
        for _ in 0..12 {
            ensure!(libc::syscall(libc::SYS_ptrace, libc::PTRACE_SYSCALL, pid, 0, 0) == 0);
            let status = wait(pid, 0)?;
            ensure!(libc::WIFSTOPPED(status) && libc::WSTOPSIG(status) == libc::SIGTRAP | 0x80);
            let mut regs: libc::user_regs_struct = mem::zeroed();
            ensure!(libc::syscall(libc::SYS_ptrace, libc::PTRACE_GETREGS, pid, 0, &mut regs) == 0);
            if regs.orig_rax != libc::SYS_getpid as u64 {
                continue;
            }
            stops += 1;
            if stops == 2 {
                ensure!(regs.rax == pid as u64);
                regs.rcx = 0x1234;
                regs.r11 = 0x5678;
                ensure!(libc::syscall(libc::SYS_ptrace, libc::PTRACE_SETREGS, pid, 0, &regs) == 0);
                break;
            }
        }
        ensure!(stops == 2);
        ensure!(libc::syscall(libc::SYS_ptrace, libc::PTRACE_CONT, pid, 0, 0) == 0);
        ensure!(wait(pid, 0)? == 0);
    }
    Ok(())
}
