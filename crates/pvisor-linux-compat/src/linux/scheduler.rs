// SPDX-License-Identifier: MPL-2.0

use super::{support::*, *};
use std::{
    io::Read,
    mem,
    os::fd::AsRawFd,
    ptr,
    sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::SeqCst},
    thread,
    time::{Duration, Instant},
};

mod realtime;
mod sync;

pub(super) fn register(s: &mut Suite) {
    sync::register(s);
    realtime::register(s);
    for size in [1, 7] {
        s.contract(
            format!("syscall/sched_setaffinity/short-mask-{size}"),
            Scope::Portable,
            move || short_mask(size),
        );
    }
    s.contract(
        "syscall/sched_setaffinity/exec",
        Scope::Portable,
        exec_affinity,
    )
    .cpus = 2..=64;
    for (name, thread) in [("fork", false), ("thread", true)] {
        s.contract(
            format!("syscall/sched_setaffinity/inherit-{name}"),
            Scope::Portable,
            move || inherit(thread),
        )
        .cpus = 2..=64;
    }
    s.contract("syscall/sched_setaffinity/remote", Scope::Portable, remote)
        .cpus = 2..=64;
    s.contract("syscall/sched_setaffinity/idle-peer", Scope::Rngk, balance)
        .cpus = 2..=64;
    s.contract("syscall/madvise/remote-discard", Scope::Portable, discard)
        .cpus = 3..=64;
    s.contract("syscall/fork/concurrent-cow", Scope::Portable, cow)
        .cpus = 3..=64;
    s.contract("syscall/kill/fork-group-race", Scope::Rngk, kill_fork)
        .cpus = 2..=64;
}

pub(super) fn mask() -> Result<u64> {
    let mut bits = 0u64;
    ensure!(
        unsafe { libc::syscall(libc::SYS_sched_getaffinity, 0, 8, &mut bits) } == 8 && bits != 0
    );
    Ok(bits)
}

fn bind(tid: i32, bits: u64) -> Result<()> {
    ensure!(
        unsafe { libc::syscall(libc::SYS_sched_setaffinity, tid, 8, &bits) } == 0,
        "affinity {tid} {bits:x}: {}",
        io::Error::last_os_error()
    );
    Ok(())
}
fn cpu() -> Result<i32> {
    Ok(ok(unsafe { libc::sched_getcpu() })?)
}

fn short_mask(size: usize) -> Result<()> {
    let original = mask()?;
    ensure!(original & 1 != 0, "guest lacks CPU 0: {original:x}");
    let guard = Guard::new()?;
    // SAFETY: the mask ends exactly at the guard. Only the kernel reads
    // the extra byte in the intentionally oversized request.
    unsafe {
        let bits = guard.end.sub(size);
        bits.write_bytes(0, size);
        bits.write(1);
        let set = |n: usize| rc(libc::syscall(libc::SYS_sched_setaffinity, 0, n, bits));
        let result = set(size);
        ensure!(result == 0, "setaffinity size={size}: {result}");
        ensure!(mask()? == 1 && cpu()? == 0);
        bits.write(0);
        ensure!(set(size) == -i64::from(libc::EINVAL) && mask()? == 1);
        ensure!(set(size + 1) == -i64::from(libc::EFAULT) && mask()? == 1);
    }
    bind(0, original)?;
    ensure!(mask()? == original);
    Ok(())
}

fn exec_affinity() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let original = mask()?;
    let (_, peer, _) = peers()?;
    let pid = child(|| {
        bind(0, 1 << peer)?;
        Err(Command::new("/probe")
            .arg0("compat-affinity")
            .arg(peer.to_string())
            .exec()
            .into())
    })?;
    ensure!(wait(pid, 0)? == 0 && mask()? == original);
    Ok(())
}

fn peers() -> Result<(i32, i32, i32)> {
    let own = cpu()?;
    let all = mask()?;
    ensure!(all & (1 << own) != 0);
    let others = all & !(1 << own);
    ensure!(others != 0);
    let first = others.trailing_zeros() as i32;
    Ok((own, first, (others & !(1 << first)).trailing_zeros() as i32))
}
fn inherit(worker: bool) -> Result<()> {
    let original = mask()?;
    let (_, peer, _) = peers()?;
    let (mut gate, mut start) = io::pipe()?;
    bind(0, 1 << peer)?;
    ensure!(cpu()? == peer);
    let check = move || -> Result<()> {
        let mut b = [0];
        gate.read_exact(&mut b)?;
        ensure!(b == *b"!" && mask()? == 1 << peer && cpu()? == peer);
        Ok(())
    };
    let mut release = || -> Result<()> {
        bind(0, original)?;
        start.write_all(b"!")?;
        Ok(())
    };
    if worker {
        let t = thread::spawn(check);
        release()?;
        t.join().unwrap()?;
    } else {
        let pid = child(check)?;
        release()?;
        ensure!(wait(pid, 0)? == 0);
    }
    Ok(())
}
fn until(test: impl Fn() -> bool) -> Result<()> {
    let start = Instant::now();
    while !test() {
        ensure!(start.elapsed() < Duration::from_secs(3), "worker timed out");
        thread::yield_now();
    }
    Ok(())
}
fn remote() -> Result<()> {
    let (own, peer, _) = peers()?;
    bind(0, 1 << own)?;
    let [tid, round, done, request, observed] = [const { AtomicI32::new(0) }; 5];
    let target = |i| if i % 2 == 1 { peer } else { own };
    let (mut gate, mut start) = io::pipe()?;
    thread::scope(|scope| -> Result<()> {
        let worker = scope.spawn(|| -> Result<()> {
            tid.store(unsafe { libc::gettid() }, SeqCst);
            gate.read_exact(&mut [0])?;
            loop {
                let n = request.load(SeqCst);
                if n < 0 {
                    return Ok(());
                }
                if n > 0 && observed.load(SeqCst) != n {
                    ensure!(cpu()? + 1 == n);
                    observed.store(n, SeqCst);
                }
            }
        });
        until(|| tid.load(SeqCst) != 0)?;
        let setter = scope.spawn(|| -> Result<()> {
            for i in 1..=32 {
                until(|| round.load(SeqCst) == i)?;
                bind(tid.load(SeqCst), 1 << target(i))?;
                done.store(i, SeqCst);
            }
            Ok(())
        });
        for i in 1..=32 {
            round.store(i, SeqCst);
            bind(tid.load(SeqCst), 1 << target(i))?;
            until(|| done.load(SeqCst) == i)?;
            request.store(target(i) + 1, SeqCst);
            if i == 1 {
                start.write_all(b"!")?;
            }
            until(|| observed.load(SeqCst) == target(i) + 1)?;
        }
        request.store(-1, SeqCst);
        setter.join().unwrap()?;
        worker.join().unwrap()?;
        Ok(())
    })?;
    let empty = 0u64;
    ensure!(
        unsafe { rc(libc::syscall(libc::SYS_sched_setaffinity, 0, 8, &empty)) }
            == -i64::from(libc::EINVAL)
    );
    ensure!(cpu()? == own && mask()? == 1 << own);
    Ok(())
}
fn balance() -> Result<()> {
    let (own, peer, _) = peers()?;
    bind(0, 1 << own)?;
    let tid = AtomicI32::new(0);
    let observed = AtomicI32::new(-1);
    let (mut gate, mut start) = io::pipe()?;
    thread::scope(|scope| -> Result<()> {
        let worker = scope.spawn(|| -> Result<()> {
            tid.store(unsafe { libc::gettid() }, SeqCst);
            while gate.read(&mut [0])? == 1 {
                observed.store(cpu()?, SeqCst);
            }
            Ok(())
        });
        until(|| tid.load(SeqCst) > 0)?;
        bind(tid.load(SeqCst), (1 << own) | (1 << peer))?;
        for _ in 0..32 {
            observed.store(-1, SeqCst);
            start.write_all(b"!")?;
            while observed.load(SeqCst) < 0 {
                std::hint::spin_loop();
            }
            if observed.load(SeqCst) == peer {
                break;
            }
        }
        drop(start);
        worker.join().unwrap()?;
        ensure!(observed.load(SeqCst) == peer);
        Ok(())
    })
}

fn private(len: usize) -> Result<*mut u8> {
    let base = unsafe {
        libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    ensure!(base != libc::MAP_FAILED);
    Ok(base.cast())
}
fn discard() -> Result<()> {
    let (own, a, b) = peers()?;
    let p = page();
    let len = 96 * p;
    let base = private(len)?;
    // SAFETY: only the initializing thread writes, readers synchronize on both
    // sides of MADV_DONTNEED and join before the hole is unmapped.
    unsafe {
        for i in 0..96 {
            let addr = base.add(i * p);
            addr.write(i as u8 + 1);
            if i % 2 == 1 {
                ok(libc::mprotect(addr.cast(), p, libc::PROT_READ))?;
            }
        }
        let barrier = std::sync::Barrier::new(3);
        let addr = base as usize;
        thread::scope(|scope| -> Result<()> {
            for peer in [a, b] {
                let sync = &barrier;
                scope.spawn(move || {
                    bind(0, 1 << peer).unwrap();
                    let base = addr as *mut u8;
                    for i in 0..96 {
                        assert_eq!(base.add(i * p).read_volatile(), i as u8 + 1);
                    }
                    sync.wait();
                    sync.wait();
                    for i in 0..96 {
                        assert_eq!(base.add(i * p).read_volatile(), 0);
                    }
                });
            }
            bind(0, 1 << own)?;
            barrier.wait();
            ok(libc::madvise(base.cast(), len, libc::MADV_DONTNEED))?;
            barrier.wait();
            Ok(())
        })?;
        base.write(17);
        base.add(len - 2 * p).write(17);
        ok(libc::munmap(base.add(3 * p).cast(), p))?;
        ensure!(
            rc(libc::madvise(base.cast(), len, libc::MADV_DONTNEED).into())
                == -i64::from(libc::ENOMEM)
        );
        ensure!(base.read_volatile() == 0 && base.add(len - 2 * p).read_volatile() == 0);
        ok(libc::munmap(base.cast(), len))?;
    }
    Ok(())
}

fn cow() -> Result<()> {
    let (own, a, b) = peers()?;
    let base = private(page())?;
    // SAFETY: page-aligned, disjoint atomic words live until both writers
    // join. The fork child uses only atomic operations and async-safe calls.
    let words = unsafe {
        [
            &*base.cast::<AtomicU64>(),
            &*base.add(64).cast::<AtomicU64>(),
        ]
    };
    for _ in 0..8 {
        let stop = AtomicBool::new(false);
        let (mut ready, send) = io::pipe()?;
        let (gate, mut resume) = io::pipe()?;
        for word in words {
            word.store(0, SeqCst);
        }
        thread::scope(|scope| -> Result<()> {
            let threads = [a, b]
                .into_iter()
                .zip(words)
                .map(|(peer, word)| {
                    let stop = &stop;
                    scope.spawn(move || {
                        bind(0, 1 << peer).unwrap();
                        let mut n = 0;
                        while !stop.load(SeqCst) {
                            n += 1;
                            word.store(n, SeqCst);
                        }
                        n
                    })
                })
                .collect::<Vec<_>>();
            bind(0, 1 << own)?;
            until(|| words.iter().all(|w| w.load(SeqCst) > 0))?;
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                unsafe {
                    let before = words.map(|w| w.load(SeqCst));
                    let mut byte = 0u8;
                    if libc::write(send.as_raw_fd(), b"!".as_ptr().cast(), 1) != 1
                        || libc::read(gate.as_raw_fd(), ptr::from_mut(&mut byte).cast(), 1) != 1
                    {
                        libc::_exit(1);
                    }
                    if before != words.map(|w| w.load(SeqCst)) {
                        libc::_exit(2);
                    }
                    words[0].store(0, SeqCst);
                    libc::_exit(0);
                }
            }
            ok(pid)?;
            ready.read_exact(&mut [0])?;
            stop.store(true, SeqCst);
            for (handle, word) in threads.into_iter().zip(words) {
                ensure!(handle.join().unwrap() == word.load(SeqCst));
                word.store(u64::MAX, SeqCst);
            }
            resume.write_all(b"!")?;
            ensure!(wait(pid, 0)? == 0 && words.iter().all(|w| w.load(SeqCst) == u64::MAX));
            Ok(())
        })?;
    }
    ok(unsafe { libc::munmap(base.cast(), page()) })?;
    Ok(())
}

fn kill_fork() -> Result<()> {
    for i in 0..100 {
        let (mut ready, mut notify) = io::pipe()?;
        let leader = fork()?;
        if leader == 0 {
            unsafe {
                drop(ready);
                if libc::setsid() < 0 {
                    libc::_exit(1);
                }
                let mut data = vec![0u8; 16 << 20];
                for byte in data.iter_mut().step_by(4096) {
                    ptr::write_volatile(byte, 1);
                }
                if notify.write_all(b"x").is_err() || libc::fork() < 0 {
                    libc::_exit(1);
                }
                libc::sleep(10);
                libc::_exit(1)
            }
        }
        drop(notify);
        ready.read_exact(&mut [0])?;
        if i % 5 != 0 {
            thread::sleep(Duration::from_micros(50 * (i % 5)));
        }
        ok(unsafe { libc::kill(-leader, libc::SIGKILL) })?;
        let events = poll(&ready, libc::POLLIN, 200)?;
        if events == 0 {
            ok(unsafe { libc::kill(-leader, libc::SIGKILL) })?;
            ensure!(poll(&ready, libc::POLLIN, 2000)? != 0);
        }
        let status = wait(leader, 0)?;
        ensure!(
            events & libc::POLLHUP != 0
                && libc::WIFSIGNALED(status)
                && libc::WTERMSIG(status) == libc::SIGKILL,
            "trial {i}: events={events} status={status}"
        );
    }
    Ok(())
}
