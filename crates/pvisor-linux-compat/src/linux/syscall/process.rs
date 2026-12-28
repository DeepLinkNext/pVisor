// SPDX-License-Identifier: MPL-2.0

use super::*;

pub(super) fn register(s: &mut Suite) {
    s.contract("syscall/fork/fd-table", Scope::Portable, fork_descriptors);
    s.contract("syscall/fork/fs-context", Scope::Portable, fork_context);
    s.contract("syscall/wait4/process-group", Scope::Portable, group_wait);
    #[cfg(target_arch = "x86_64")]
    for item in ["register", "replace", "cancel"] {
        s.contract(
            format!("syscall/set_tid_address/{item}"),
            Scope::Portable,
            move || clear_tid(item),
        );
    }
    for len in [64, 72, 80, 88, 96] {
        s.case(format!("syscall/clone3/size-{len}"), 42, move || {
            clone_size(len, len, false)
        });
    }
    for (item, size, valid, tail, err) in [
        ("short", 63, 64, false, libc::EINVAL),
        ("oversize", page() + 1, page(), false, libc::E2BIG),
        ("guard", 80, 64, false, libc::EFAULT),
        ("extra", 89, 96, true, libc::E2BIG),
    ] {
        s.case(format!("syscall/clone3/{item}"), -err, move || {
            clone_size(size, valid, tail)
        });
    }
    s.case("syscall/dispatch/unknown", -libc::ENOSYS, || {
        Ok(json!(unsafe { rc(libc::syscall(-1)) }))
    });
    s.contract("syscall/rseq/unsupported", Scope::Rngk, || {
        for _ in 0..3 {
            ensure!(
                unsafe { rc(libc::syscall(libc::SYS_rseq, 0, 0, 0, 0)) }
                    == -i64::from(libc::ENOSYS)
            );
        }
        Ok(())
    });
    for (item, flags, expect) in [
        ("detached", libc::CLONE_DETACHED, 37),
        (
            "detached-pidfd",
            libc::CLONE_DETACHED | libc::CLONE_PIDFD,
            -libc::EINVAL,
        ),
    ] {
        s.case(format!("syscall/clone/{item}"), expect, move || {
            let mut pidfd = -1i32;
            // SAFETY: no VM sharing, a writable pidfd slot, child immediately exits.
            unsafe {
                let pid = rc(libc::syscall(
                    libc::SYS_clone,
                    flags | libc::SIGCHLD,
                    0,
                    &mut pidfd,
                    0,
                    0,
                ));
                if pid == 0 {
                    libc::_exit(37)
                }
                ensure!(pidfd == -1);
                if pid < 0 {
                    return Ok(json!(pid));
                }
                let status = wait(pid as i32, 0)?;
                ensure!(libc::WIFEXITED(status));
                Ok(json!(libc::WEXITSTATUS(status)))
            }
        });
    }
    for (item, flags, expected) in [
        ("sigchld", 0, 0),
        ("detached", libc::CLONE_DETACHED as u64, -libc::EINVAL),
        ("unknown", 1u64 << 63, -libc::EINVAL),
    ] {
        s.case(format!("syscall/clone3/{item}"), expected, move || {
            clone3(flags, None)
        });
    }
    for (item, flags, tid) in [
        ("set-tid", 0, Some(1234)),
        ("into-cgroup", 1u64 << 33, None),
    ] {
        s.contract(format!("syscall/clone3/{item}"), Scope::Rngk, move || {
            ensure!(clone3(flags, tid)? == json!(-libc::EOPNOTSUPP));
            Ok(())
        });
    }
    s.contract("syscall/waitid/live-and-zombie", Scope::Portable, || {
        let (mut gate, mut release) = io::pipe()?;
        let live = child(|| {
            gate.read_exact(&mut [0])?;
            Ok(())
        })?;
        let zombie = child(|| Ok(()))?;
        // SAFETY: these are the only two children, and the pipe keeps one alive.
        unsafe {
            let mut info: libc::siginfo_t = mem::zeroed();
            ok(libc::waitid(
                libc::P_PID,
                zombie as _,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            ))?;
            ensure!(info.si_pid() == zombie);
            ok(libc::waitid(
                libc::P_ALL,
                0,
                &mut info,
                libc::WSTOPPED | libc::WNOHANG,
            ))?;
            ensure!(info.si_pid() == 0 && info.si_signo == 0);
        }
        release.write_all(b"!")?;
        ensure!(wait(live, 0)? == 0 && wait(zombie, 0)? == 0);
        Ok(())
    });
    s.contract(
        "syscall/waitid/nowait-preserves-exit",
        Scope::Portable,
        || {
            let child = fork()?;
            // SAFETY: only the fresh child is waited on, using a full siginfo_t.
            unsafe {
                if child == 0 {
                    libc::_exit(42)
                }
                let mut info: libc::siginfo_t = mem::zeroed();
                ok(libc::waitid(
                    libc::P_PID,
                    child as _,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                ))?;
                ensure!(
                    info.si_pid() == child
                        && info.si_code == libc::CLD_EXITED
                        && info.si_status() == 42
                );
                for event in [libc::WSTOPPED, libc::WCONTINUED] {
                    ensure!(
                        rc(libc::syscall(
                            libc::SYS_waitid,
                            libc::P_PID,
                            child,
                            &mut info,
                            event | libc::WNOHANG,
                            0
                        )) == -i64::from(libc::ECHILD)
                    );
                    ensure!(info.si_pid() == 0 && info.si_signo == 0);
                }
                for invalid in [libc::WEXITED, libc::WNOWAIT] {
                    ensure!(
                        rc(libc::syscall(libc::SYS_wait4, child, 0, invalid, 0))
                            == -i64::from(libc::EINVAL)
                    );
                }
                ok(libc::waitid(
                    libc::P_PID,
                    child as _,
                    &mut info,
                    libc::WEXITED,
                ))?;
                ensure!(
                    info.si_pid() == child
                        && info.si_code == libc::CLD_EXITED
                        && info.si_status() == 42
                );
                ensure!(
                    rc(libc::waitpid(child, ptr::null_mut(), libc::WNOHANG).into())
                        == -i64::from(libc::ECHILD)
                );
            }
            Ok(())
        },
    );
}

fn fork_descriptors() -> Result<()> {
    let mut file = tempfile::tempfile_in("/tmp")?;
    file.write_all(b"abc")?;
    file.seek(SeekFrom::Start(1))?;
    let fd = file.as_raw_fd();
    // SAFETY: the child inherits a private descriptor table for the same open file.
    unsafe {
        ok(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
        let pid = child(|| {
            ensure!(libc::fcntl(fd, libc::F_GETFD) == libc::FD_CLOEXEC);
            ok(libc::fcntl(fd, libc::F_SETFD, 0))?;
            ensure!(libc::fcntl(fd, libc::F_GETFD) == 0);
            ensure!(read_once(&file, 1)? == b"b");
            ok(libc::fcntl(fd, libc::F_SETFL, libc::O_APPEND))?;
            Ok(())
        })?;
        ensure!(wait(pid, 0)? == 0);
        ensure!(libc::fcntl(fd, libc::F_GETFD) == libc::FD_CLOEXEC);
        ensure!(ok(libc::fcntl(fd, libc::F_GETFL))? & libc::O_APPEND != 0);
    }
    ensure!(file.stream_position()? == 2);
    file.write_all(b"!")?;
    file.rewind()?;
    ensure!(read_once(&file, 5)? == b"abc!");
    Ok(())
}

fn fork_context() -> Result<()> {
    env::set_current_dir("/tmp")?;
    // SAFETY: cwd and umask changes are confined to the case and its child.
    unsafe {
        libc::umask(0o027);
        let pid = child(|| {
            ensure!(env::current_dir()? == Path::new("/tmp"));
            ensure!(libc::umask(0o077) == 0o027);
            env::set_current_dir("/")?;
            ensure!(env::current_dir()? == Path::new("/"));
            Ok(())
        })?;
        ensure!(wait(pid, 0)? == 0);
        ensure!(env::current_dir()? == Path::new("/tmp") && libc::umask(0o027) == 0o027);
    }
    Ok(())
}

fn group_wait() -> Result<()> {
    let (mut gate, mut release) = io::pipe()?;
    let local = child(|| {
        gate.read_exact(&mut [0])?;
        Ok(())
    })?;
    // SAFETY: only the new child changes groups. WNOWAIT establishes its exit
    // before testing selection, without racing another reaper.
    unsafe {
        let other = child(|| {
            ok(libc::setpgid(0, 0))?;
            ensure!(libc::getpgrp() == libc::getpid());
            libc::_exit(37)
        })?;
        let mut info = mem::zeroed();
        ok(libc::waitid(
            libc::P_PID,
            other as _,
            &mut info,
            libc::WEXITED | libc::WNOWAIT,
        ))?;
        ensure!(info.si_pid() == other && info.si_status() == 37);
        let mut status = 0;
        ensure!(libc::waitpid(0, &mut status, libc::WNOHANG) == 0);
        ensure!(libc::waitpid(-other, &mut status, libc::WNOHANG) == other);
        ensure!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 37);
        ensure!(
            rc(libc::waitpid(-other, &mut status, libc::WNOHANG).into())
                == -i64::from(libc::ECHILD)
        );
        release.write_all(b"!")?;
        ensure!(libc::waitpid(0, &mut status, 0) == local && status == 0);
    }
    Ok(())
}

fn clone_size(len: usize, valid: usize, tail: bool) -> Result<Value> {
    let guard = Guard::new()?;
    // SAFETY: only the syscall can access the protected suffix. These flags
    // create a private address space; the new child immediately exits.
    unsafe {
        let args = guard.end.sub(valid);
        args.cast::<u64>().add(4).write(libc::SIGCHLD as _);
        if tail {
            *args.add(88) = 1;
        }
        let pid = rc(libc::syscall(libc::SYS_clone3, args, len));
        if pid == 0 {
            libc::_exit(42)
        }
        if pid < 0 {
            ensure!(
                rc(libc::waitpid(-1, ptr::null_mut(), libc::WNOHANG).into())
                    == -i64::from(libc::ECHILD)
            );
            return Ok(json!(pid));
        }
        let status = wait(pid as i32, 0)?;
        ensure!(libc::WIFEXITED(status));
        Ok(json!(libc::WEXITSTATUS(status)))
    }
}

#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct Slots {
    old: i32,
    new: i32,
    replace: bool,
    cancel: bool,
}

#[cfg(target_arch = "x86_64")]
extern "C" fn set_tid(arg: *mut libc::c_void) -> i32 {
    // SAFETY: the parent owns the slots until waitpid. No allocation, unwinding
    // or Rust runtime operations in this CLONE_VM callback.
    unsafe {
        let slots = arg.cast::<Slots>();
        let tid = libc::syscall(libc::SYS_gettid);
        let expected = if (*slots).replace { tid as i32 } else { -1 };
        let address = if (*slots).cancel {
            ptr::null_mut()
        } else {
            &raw mut (*slots).new
        };
        if tid <= 0 || (*slots).old != expected {
            return 1;
        }
        let result = libc::syscall(libc::SYS_set_tid_address, address);
        i32::from(result != tid || (*slots).old != expected || (*slots).new != -1)
    }
}

#[cfg(target_arch = "x86_64")]
fn clear_tid(item: &str) -> Result<()> {
    let mut stack = vec![0u128; 4096];
    let mut slots = Slots {
        old: -1,
        new: -1,
        replace: item != "register",
        cancel: item == "cancel",
    };
    let mut flags = libc::CLONE_VM | libc::SIGCHLD;
    if slots.replace {
        flags |= libc::CLONE_CHILD_SETTID | libc::CLONE_CHILD_CLEARTID;
    }
    // musl rejects CLONE_VM with CLONE_CHILD_CLEARTID before entering Linux.
    // SAFETY: clone returns on a new aligned stack in the child. It runs the
    // callback then exits without returning to the parent's Rust frame.
    unsafe {
        let pid: i64;
        core::arch::asm!(
            "syscall", "test rax, rax", "jnz 2f",
            "mov rdi, r9", "call {callback}", "mov edi, eax",
            "mov eax, {exit}", "syscall", "ud2", "2:",
            callback = sym set_tid, exit = const libc::SYS_exit,
            inlateout("rax") libc::SYS_clone => pid,
            in("rdi") flags as usize, in("rsi") stack.as_mut_ptr().add(stack.len()),
            in("rdx") 0usize, in("r10") &raw mut slots.old, in("r8") 0usize,
            in("r9") &raw mut slots, clobber_abi("C")
        );
        ensure!(pid > 0, "clone={pid}");
        let pid = pid as i32;
        ensure!(wait(pid, 0)? == 0);
        ensure!(slots.old == if slots.replace { pid } else { -1 });
        ensure!(slots.new == if slots.cancel { -1 } else { 0 });
    }
    Ok(())
}

fn clone3(flags: u64, tid: Option<i32>) -> Result<Value> {
    // clone_args v2: flags, pidfd, child_tid, parent_tid, exit_signal, stack,
    // stack_size, tls, set_tid, set_tid_size, cgroup.
    let mut args = [0u64; 11];
    args[0] = flags;
    args[4] = libc::SIGCHLD as u64;
    if let Some(id) = tid.as_ref() {
        args[8] = ptr::from_ref(id) as u64;
        args[9] = 1;
    }
    // SAFETY: no shared address space; the argument buffers outlive the syscall.
    unsafe {
        let pid = rc(libc::syscall(
            libc::SYS_clone3,
            args.as_ptr(),
            size_of_val(&args),
        ));
        if pid == 0 {
            libc::_exit(0)
        }
        if pid > 0 {
            ensure!(wait(pid as i32, 0)? == 0);
            return Ok(json!(0));
        }
        ensure!(
            rc(libc::waitpid(-1, ptr::null_mut(), libc::WNOHANG).into())
                == -i64::from(libc::ECHILD)
        );
        Ok(json!(pid))
    }
}
