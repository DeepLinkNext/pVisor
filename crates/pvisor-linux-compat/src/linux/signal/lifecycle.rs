// SPDX-License-Identifier: MPL-2.0

use super::*;
use libc::{SIG_DFL, SIG_IGN, SIGPIPE, SIGUSR2};

pub(super) fn register(s: &mut Suite) {
    s.contract("syscall/fork/signal-state", Scope::Portable, fork_state);
    s.contract("syscall/execve/signal-state", Scope::Portable, exec_state);
    s.contract(
        "syscall/ppoll/interrupt-restart",
        Scope::Portable,
        interrupted_poll,
    );
    s.contract("syscall/kill/group-members", Scope::Portable, group_members);
    s.contract("syscall/waitid/continued-once", Scope::Portable, continued);
    for (name, realtime) in [("standard", false), ("realtime", true)] {
        s.contract(
            format!("syscall/sigqueue/{name}"),
            Scope::Portable,
            move || queued(realtime),
        );
    }
    for (name, action, block) in [
        ("default", SIG_DFL, false),
        ("ignored", SIG_IGN, false),
        ("blocked", SIG_DFL, true),
    ] {
        s.contract(
            format!("syscall/write/sigpipe-{name}"),
            Scope::Portable,
            move || broken_pipe(action, block),
        );
    }
}

fn disposition(sig: i32) -> Result<libc::sighandler_t> {
    // SAFETY: a null action only queries the current disposition.
    unsafe {
        let mut action = mem::zeroed();
        ok(libc::sigaction(sig, ptr::null(), &mut action))?;
        Ok(action.sa_sigaction)
    }
}

fn blocked(sig: i32) -> Result<bool> {
    let current = change(SIG_BLOCK, &[])?;
    Ok(ok(unsafe { libc::sigismember(&current, sig) })? == 1)
}

fn fork_state() -> Result<()> {
    install(SIGUSR1, 0)?;
    change(SIG_BLOCK, &[SIGUSR1])?;
    ok(unsafe { libc::kill(libc::getpid(), SIGUSR1) })?;
    ensure!(pending(SIGUSR1)?);
    let pid = child(|| {
        ensure!(blocked(SIGUSR1)? && !pending(SIGUSR1)?);
        change(SIG_UNBLOCK, &[SIGUSR1])?;
        ok(unsafe { libc::raise(SIGUSR1) })?;
        ensure!(RECEIVED.load(SeqCst) == 1);
        Ok(())
    })?;
    ensure!(wait(pid, 0)? == 0);
    ensure!(blocked(SIGUSR1)? && pending(SIGUSR1)? && RECEIVED.load(SeqCst) == 0);
    change(SIG_UNBLOCK, &[SIGUSR1])?;
    ensure!(RECEIVED.load(SeqCst) == 1 && !pending(SIGUSR1)?);
    Ok(())
}

fn exec_state() -> Result<()> {
    let pid = child(|| {
        install(SIGUSR1, 0)?;
        change(SIG_BLOCK, &[SIGUSR1])?;
        // SAFETY: dispositions are child-local. Both vectors remain terminated
        // and live until exec replaces this image or returns an error.
        unsafe {
            ensure!(libc::signal(SIGUSR2, SIG_IGN) != libc::SIG_ERR);
            ok(libc::kill(libc::getpid(), SIGUSR1))?;
            ensure!(pending(SIGUSR1)? && disposition(SIGUSR1)? != SIG_DFL);
            let argv = [c"compat-signal-state".as_ptr(), ptr::null()];
            libc::execve(c"/probe".as_ptr(), argv.as_ptr(), [ptr::null()].as_ptr());
            Err(io::Error::last_os_error().into())
        }
    })?;
    ensure!(wait(pid, 0)? == 0);
    Ok(())
}

pub(in crate::linux) fn after_exec() -> Result<()> {
    ensure!(blocked(SIGUSR1)? && pending(SIGUSR1)?);
    ensure!(disposition(SIGUSR1)? == SIG_DFL && disposition(SIGUSR2)? == SIG_IGN);
    let set = signal_set(&[SIGUSR1])?;
    ensure!(take(&set, 0).0 == i64::from(SIGUSR1) && !pending(SIGUSR1)?);
    Ok(())
}

fn take(set: &libc::sigset_t, seconds: i64) -> (i64, libc::siginfo_t) {
    let timeout = libc::timespec {
        tv_sec: seconds,
        tv_nsec: 0,
    };
    // SAFETY: all buffers live through the bounded wait.
    unsafe {
        let mut info = mem::zeroed();
        let result = rc(libc::sigtimedwait(set, &mut info, &timeout).into());
        (result, info)
    }
}

fn queued(realtime: bool) -> Result<()> {
    let sig = if realtime {
        libc::SIGRTMIN() + 1
    } else {
        SIGUSR1
    };
    change(SIG_BLOCK, &[sig])?;
    let set = signal_set(&[sig])?;
    let pid = unsafe { libc::getpid() };
    let values = [11usize, 22, 33];
    for value in values {
        let payload = libc::sigval {
            sival_ptr: ptr::without_provenance_mut(value),
        };
        ok(unsafe { libc::sigqueue(pid, sig, payload) })?;
    }
    let expected_count = if realtime { values.len() } else { 1 };
    for expected in &values[..expected_count] {
        let (received, info) = take(&set, 0);
        ensure!(received == i64::from(sig) && info.si_code == libc::SI_QUEUE);
        // SAFETY: SI_QUEUE selects the sender and payload fields. The value is opaque.
        unsafe {
            ensure!(info.si_pid() == pid && info.si_uid() == libc::getuid());
            ensure!(info.si_value().sival_ptr.addr() == *expected);
        }
    }
    ensure!(!pending(sig)? && take(&set, 0).0 == -i64::from(libc::EAGAIN));
    Ok(())
}

fn interrupted_poll() -> Result<()> {
    install(SIGUSR1, libc::SA_RESTART)?;
    change(SIG_BLOCK, &[SIGUSR1])?;
    let mut temporary = change(SIG_BLOCK, &[])?;
    let timeout = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // SAFETY: no poll descriptors; only the temporary mask unblocks the pending signal.
    unsafe {
        ok(libc::sigdelset(&mut temporary, SIGUSR1))?;
        ok(libc::kill(libc::getpid(), SIGUSR1))?;
        ensure!(pending(SIGUSR1)?);
        let n = rc(libc::ppoll(ptr::null_mut(), 0, &timeout, &temporary).into());
        ensure!(n == -i64::from(libc::EINTR), "ppoll returned {n}");
    }
    ensure!(blocked(SIGUSR1)? && !pending(SIGUSR1)? && RECEIVED.load(SeqCst) == 1);
    Ok(())
}

fn group_members() -> Result<()> {
    change(SIG_BLOCK, &[SIGUSR1])?;
    let set = signal_set(&[SIGUSR1])?;
    let member = || -> Result<()> {
        ensure!(take(&set, 2).0 == i64::from(SIGUSR1));
        Ok(())
    };
    let leader = child(member)?;
    // SAFETY: both children inherit the blocked mask. Only signal their newly
    // established group after both setpgid calls succeed.
    unsafe {
        ensure!(leader > 1);
        ok(libc::setpgid(leader, leader))?;
        let peer = child(member)?;
        ok(libc::setpgid(peer, leader))?;
        ok(libc::kill(-leader, SIGUSR1))?;
        let statuses = [wait(leader, 0)?, wait(peer, 0)?];
        ensure!(
            statuses == [0, 0] && !pending(SIGUSR1)?,
            "group: {statuses:?}"
        );
    }
    Ok(())
}

fn broken_pipe(action: libc::sighandler_t, block: bool) -> Result<()> {
    let pid = child(|| {
        let (reader, mut writer) = io::pipe()?;
        drop(reader);
        // SAFETY: explicitly override the Rust runtime's SIGPIPE disposition in this child.
        ensure!(unsafe { libc::signal(SIGPIPE, action) } != libc::SIG_ERR);
        change(if block { SIG_BLOCK } else { SIG_UNBLOCK }, &[SIGPIPE])?;
        ensure!(writer.write(b"x").unwrap_err().raw_os_error() == Some(libc::EPIPE));
        ensure!(pending(SIGPIPE)? == block);
        if block {
            ensure!(take(&signal_set(&[SIGPIPE])?, 0).0 == i64::from(SIGPIPE));
            ensure!(!pending(SIGPIPE)?);
        }
        Ok(())
    })?;
    let status = wait(pid, 0)?;
    if action == SIG_DFL && !block {
        ensure!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == SIGPIPE);
    } else {
        ensure!(status == 0, "pipe writer: {status}");
    }
    Ok(())
}

fn continued() -> Result<()> {
    let (mut gate, mut release) = io::pipe()?;
    let pid = child(|| {
        ok(unsafe { libc::raise(SIGSTOP) })?;
        gate.read_exact(&mut [0])?;
        Ok(())
    })?;
    let stop = wait(pid, libc::WUNTRACED)?;
    ensure!(libc::WIFSTOPPED(stop) && libc::WSTOPSIG(stop) == SIGSTOP);
    // SAFETY: the pipe keeps the resumed child alive until its event is consumed.
    unsafe {
        ok(libc::kill(pid, SIGCONT))?;
        let mut info = mem::zeroed();
        ok(libc::waitid(
            libc::P_PID,
            pid as _,
            &mut info,
            libc::WCONTINUED | libc::WNOWAIT,
        ))?;
        ensure!(
            info.si_pid() == pid
                && info.si_code == libc::CLD_CONTINUED
                && info.si_status() == SIGCONT
        );
        let mut status = 0;
        let flags = libc::WCONTINUED | libc::WNOHANG;
        ensure!(libc::waitpid(pid, &mut status, flags) == pid && libc::WIFCONTINUED(status));
        ensure!(libc::waitpid(pid, &mut status, flags) == 0);
    }
    release.write_all(b"!")?;
    ensure!(wait(pid, 0)? == 0);
    Ok(())
}
