// SPDX-License-Identifier: MPL-2.0

use super::*;
use libc::{SIGCONT, SIGINT, SIGTSTP, SIGTTIN, SIGTTOU, SIGWINCH};

pub(super) fn register(s: &mut Suite) {
    for item in ["last-close", "detach-before-resume", "blocked-read"] {
        s.contract(
            format!("devfs/ptmx/hangup-{item}"),
            Scope::Portable,
            move || hangup(item),
        );
    }
    s.contract("devfs/ptmx/background-job", Scope::Portable, background);
    s.contract("devfs/ptmx/interrupt-flush", Scope::Portable, interrupt);
    s.contract("devfs/ptmx/winsize-signal", Scope::Portable, resize);
    for (name, sig) in [
        ("interrupt", SIGINT),
        ("suspend", SIGTSTP),
        ("resize", SIGWINCH),
    ] {
        s.contract(
            format!("devfs/ptmx/foreground-{name}"),
            Scope::Portable,
            move || foreground(sig),
        );
    }
}

fn hangup(item: &str) -> Result<()> {
    let Pty { master, slave } = Pty::open()?;
    let duplicate = master.try_clone()?;
    let (mut ready, mut notify) = io::pipe()?;
    let pid = fork()?;
    if pid == 0 {
        drop(ready);
        drop(master);
        drop(duplicate);
        let mut run = || -> Result<()> {
            // SAFETY: the new session owns only this case's slave PTY.
            unsafe {
                libc::alarm(4);
                ok(libc::setsid())?;
                if item == "blocked-read" {
                    notify.write_all(b"!")?;
                    ensure!(read_once(&slave, 1).unwrap_err().raw_os_error() == Some(libc::EIO));
                    ensure!(read_once(&slave, 1)?.is_empty());
                } else {
                    ok(libc::ioctl(slave.as_raw_fd(), libc::TIOCSCTTY, 0))?;
                    if item == "last-close" {
                        ensure!(libc::signal(libc::SIGHUP, libc::SIG_DFL) != libc::SIG_ERR);
                        notify.write_all(b"!")?;
                        libc::pause();
                        anyhow::bail!("expected SIGHUP");
                    }
                    ensure!(libc::signal(libc::SIGHUP, libc::SIG_IGN) != libc::SIG_ERR);
                    File::open("/dev/tty")?;
                    ok(libc::raise(libc::SIGSTOP))?;
                    ensure!(matches!(
                        File::open("/dev/tty").unwrap_err().raw_os_error(),
                        Some(libc::ENXIO | libc::ENOTTY)
                    ));
                }
            }
            Ok(())
        };
        unsafe { libc::_exit(i32::from(run().is_err())) }
    }
    drop(slave);
    drop(notify);
    if item == "detach-before-resume" {
        ensure!(libc::WIFSTOPPED(wait(pid, libc::WUNTRACED)?));
    } else {
        let mut data = [0];
        ensure!(poll(&ready, libc::POLLIN, 2000)? & libc::POLLIN != 0);
        ready.read_exact(&mut data)?;
        ensure!(data == *b"!");
        if item == "blocked-read" {
            let start = Instant::now();
            while !fs::read_to_string(format!("/proc/{pid}/status"))?.contains("S (sleeping)") {
                ensure!(start.elapsed().as_secs() < 2);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    drop(master);
    ensure!(unsafe { libc::waitpid(pid, ptr::null_mut(), libc::WNOHANG) } == 0);
    drop(duplicate);
    let status = wait(pid, 0)?;
    if item == "last-close" {
        ensure!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGHUP);
    } else {
        ensure!(status == 0, "wait={status}");
    }
    Ok(())
}

fn controlling() -> Result<Pty> {
    // SAFETY: only this case's new session owns the PTY. Closing its master
    // must not terminate the session leader before it reports its result.
    unsafe {
        ok(libc::setsid())?;
        ensure!(libc::signal(libc::SIGHUP, libc::SIG_IGN) != libc::SIG_ERR);
        let p = Pty::open()?;
        ok(libc::ioctl(p.slave.as_raw_fd(), libc::TIOCSCTTY, 0))?;
        ensure!(libc::tcgetpgrp(p.slave.as_raw_fd()) == libc::getpgrp());
        Ok(p)
    }
}

fn block(signals: &[i32]) -> Result<libc::sigset_t> {
    // SAFETY: the initialized mask is local to the isolated case process.
    unsafe {
        let mut mask = mem::zeroed();
        ok(libc::sigemptyset(&mut mask))?;
        for &sig in signals {
            ok(libc::sigaddset(&mut mask, sig))?;
        }
        ok(libc::sigprocmask(libc::SIG_BLOCK, &mask, ptr::null_mut()))?;
        Ok(mask)
    }
}

fn signal(mask: &libc::sigset_t, ms: i64) -> i64 {
    let timeout = libc::timespec {
        tv_sec: ms / 1000,
        tv_nsec: ms % 1000 * 1_000_000,
    };
    // SAFETY: both inputs remain live and siginfo is optional.
    unsafe { rc(libc::sigtimedwait(mask, ptr::null_mut(), &timeout).into()) }
}

fn interrupt() -> Result<()> {
    let mask = block(&[SIGINT, SIGWINCH])?;
    let mut p = controlling()?;
    p.configure(libc::TCSANOW, |t| {
        t.c_iflag = 0;
        t.c_lflag |= libc::ICANON | libc::ISIG;
    })?;
    p.master.write_all(b"discard\x03keep\n")?;
    ensure!(signal(&mask, 1000) == i64::from(SIGINT));
    expect(&p.slave, b"keep\n")?;
    p.configure(libc::TCSANOW, |t| t.c_lflag |= libc::NOFLSH)?;
    p.master.write_all(b"ab\x03cd\n")?;
    ensure!(signal(&mask, 1000) == i64::from(SIGINT));
    expect(&p.slave, b"abcd\n")
}

fn resize() -> Result<()> {
    let mask = block(&[SIGINT, SIGWINCH])?;
    let p = controlling()?;
    let size = libc::winsize {
        ws_row: 31,
        ws_col: 99,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: both descriptors and winsize buffers live across the ioctl calls.
    unsafe {
        ok(libc::ioctl(p.master.as_raw_fd(), libc::TIOCSWINSZ, &size))?;
        ensure!(signal(&mask, 1000) == i64::from(SIGWINCH));
        let mut got: libc::winsize = mem::zeroed();
        ok(libc::ioctl(p.slave.as_raw_fd(), libc::TIOCGWINSZ, &mut got))?;
        ensure!((got.ws_row, got.ws_col) == (31, 99));
        ok(libc::ioctl(p.slave.as_raw_fd(), libc::TIOCSWINSZ, &size))?;
        ensure!(signal(&mask, 20) == -i64::from(libc::EAGAIN));
    }
    Ok(())
}

fn foreground(expected: i32) -> Result<()> {
    let mut p = controlling()?;
    let mask = block(&[SIGINT, SIGTSTP, SIGWINCH])?;
    let pid = child(|| {
        let got = signal(&mask, 2000);
        ensure!(
            got == i64::from(expected),
            "foreground got {got}, expected {expected}"
        );
        Ok(())
    })?;
    // SAFETY: the child inherits the blocked mask. The parent hands off
    // this private controlling terminal before generating the event.
    unsafe {
        ok(libc::setpgid(pid, pid))?;
        ok(libc::tcsetpgrp(p.slave.as_raw_fd(), pid))?;
        ensure!(libc::tcgetpgrp(p.slave.as_raw_fd()) == pid);
        match expected {
            SIGINT => p.master.write_all(b"\x03")?,
            SIGTSTP => p.master.write_all(b"\x1a")?,
            SIGWINCH => {
                let mut size: libc::winsize = mem::zeroed();
                size.ws_row = 42;
                size.ws_col = 100;
                ok(libc::ioctl(p.master.as_raw_fd(), libc::TIOCSWINSZ, &size))?;
            }
            _ => unreachable!(),
        }
    }
    ensure!(wait(pid, 0)? == 0);
    ensure!(signal(&mask, 0) == -i64::from(libc::EAGAIN));
    Ok(())
}

fn background() -> Result<()> {
    let mut p = controlling()?;
    p.configure(libc::TCSANOW, |t| t.c_lflag |= libc::TOSTOP)?;
    let pid = child(|| {
        // SAFETY: the job is a fresh child in the private session.
        unsafe {
            ok(libc::setpgid(0, 0))?;
            let disposition = |mode| -> Result<()> {
                for sig in [SIGTTIN, SIGTTOU] {
                    ensure!(libc::signal(sig, mode) != libc::SIG_ERR);
                }
                Ok(())
            };
            disposition(libc::SIG_DFL)?;
            let mask = block(&[SIGTTIN, SIGTTOU])?;
            ensure!(read_once(&p.slave, 2).unwrap_err().raw_os_error() == Some(libc::EIO));
            p.slave.write_all(b"a")?;
            disposition(libc::SIG_IGN)?;
            ok(libc::sigprocmask(libc::SIG_UNBLOCK, &mask, ptr::null_mut()))?;
            ensure!(read_once(&p.slave, 2).unwrap_err().raw_os_error() == Some(libc::EIO));
            p.slave.write_all(b"b")?;
            disposition(libc::SIG_DFL)?;
            p.slave.write_all(b"c")?;
            ensure!(read_once(&p.slave, 2)? == b"x\n");
        }
        Ok(())
    })?;
    let stopped = |sig| -> Result<()> {
        let status = wait(pid, libc::WUNTRACED)?;
        ensure!(
            libc::WIFSTOPPED(status) && libc::WSTOPSIG(status) == sig,
            "expected {sig}, status={status}"
        );
        Ok(())
    };
    stopped(SIGTTOU)?;
    expect(&p.master, b"ab")?;
    p.configure(libc::TCSANOW, |t| t.c_lflag &= !libc::TOSTOP)?;
    // SAFETY: the stopped child remains our unreaped job throughout the handoff.
    unsafe {
        ok(libc::kill(pid, SIGCONT))?;
        stopped(SIGTTIN)?;
        expect(&p.master, b"c")?;
        ok(libc::tcsetpgrp(p.slave.as_raw_fd(), pid))?;
        p.master.write_all(b"x\n")?;
        ensure!(read_once(&p.slave, 2).unwrap_err().raw_os_error() == Some(libc::EIO));
        ok(libc::kill(pid, SIGCONT))?;
    }
    ensure!(wait(pid, 0)? == 0);
    Ok(())
}
