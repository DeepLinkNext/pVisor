// SPDX-License-Identifier: MPL-2.0

use super::*;
use libc::{
    FUTEX_REQUEUE as MOVE, FUTEX_WAIT as WAIT, FUTEX_WAIT_BITSET as WAIT_BIT, FUTEX_WAKE as WAKE,
    FUTEX_WAKE_BITSET as WAKE_BIT,
};
use std::sync::{Arc, mpsc};

pub(super) fn register(s: &mut Suite) {
    s.contract("syscall/sched_yield/peer-progress", Scope::Rngk, voluntary);
    s.contract(
        "syscall/setpriority/thread-and-fork",
        Scope::Portable,
        priority,
    );
    for mode in [
        "negative", "timeout", "signal", "wake", "mixed", "wake-op", "repeat",
    ] {
        s.contract(
            format!("syscall/futex/requeue-{mode}"),
            Scope::Portable,
            move || requeue(mode),
        );
    }
}

fn voluntary() -> Result<()> {
    let saved = mask()?;
    bind(0, 1 << cpu()?)?;
    let token = AtomicI32::new(0);
    thread::scope(|scope| -> Result<()> {
        let t = scope.spawn(|| -> Result<()> {
            for i in 1..=128 {
                while token.load(SeqCst) != 2 * i - 1 {
                    ok(unsafe { libc::sched_yield() })?;
                }
                token.store(2 * i, SeqCst);
                ok(unsafe { libc::sched_yield() })?;
            }
            Ok(())
        });
        let mut calls = 0;
        for i in 1..=128 {
            token.store(2 * i - 1, SeqCst);
            while token.load(SeqCst) != 2 * i {
                ok(unsafe { libc::sched_yield() })?;
                if i > 1 {
                    calls += 1;
                }
            }
        }
        t.join().unwrap()?;
        ensure!(calls < 128 * 16, "yield count={calls}");
        Ok(())
    })?;
    bind(0, saved)
}

fn nice(value: i32) -> Result<()> {
    unsafe {
        let mut attr: libc::sched_attr = mem::zeroed();
        ensure!(
            libc::syscall(libc::SYS_getpriority, libc::PRIO_PROCESS, 0) == i64::from(20 - value)
        );
        ensure!(
            libc::syscall(
                libc::SYS_sched_getattr,
                0,
                &mut attr,
                size_of::<libc::sched_attr>(),
                0
            ) == 0
        );
        ensure!(
            attr.sched_nice == value
                && attr.sched_policy == 0
                && libc::syscall(libc::SYS_sched_getscheduler, 0) == 0
        );
    }
    Ok(())
}
fn priority() -> Result<()> {
    unsafe {
        ok(libc::setpriority(libc::PRIO_PROCESS, 0, 18))?;
        nice(18)?;
        thread::spawn(|| -> Result<()> {
            nice(18)?;
            ok(libc::setpriority(
                libc::PRIO_PROCESS,
                libc::gettid() as _,
                19,
            ))?;
            nice(19)
        })
        .join()
        .unwrap()?;
        nice(18)?;
        let pid = child(|| {
            nice(18)?;
            let mut attr: libc::sched_attr = mem::zeroed();
            attr.size = size_of_val(&attr) as _;
            attr.sched_nice = 19;
            ensure!(libc::syscall(libc::SYS_sched_setattr, 0, &attr, 0) == 0);
            nice(19)?;
            let param: libc::sched_param = mem::zeroed();
            ensure!(libc::syscall(libc::SYS_sched_setscheduler, 0, libc::SCHED_IDLE, &param) == 0);
            ensure!(libc::syscall(libc::SYS_sched_getscheduler, 0) == libc::SCHED_IDLE as i64);
            ensure!(libc::syscall(libc::SYS_getpriority, libc::PRIO_PROCESS, 0) == 1);
            Ok(())
        })?;
        ensure!(wait(pid, 0)? == 0);
    }
    nice(18)
}

#[derive(Default)]
struct Words([AtomicI32; 4]);

impl Words {
    fn call(&self, i: usize, op: i32, value: i32, arg: i64, other: usize, bits: u32) -> i64 {
        // SAFETY: both aligned words are live for the call. Timed waits borrow
        // their deadline from the caller for the duration of the syscall.
        unsafe {
            rc(libc::syscall(
                libc::SYS_futex,
                self.0[i].as_ptr(),
                op | libc::FUTEX_PRIVATE_FLAG,
                value,
                arg,
                self.0[other].as_ptr(),
                bits,
            ))
        }
    }
    fn move_one(&self, from: usize, to: usize) -> Result<()> {
        let start = Instant::now();
        loop {
            let n = self.call(from, MOVE, 0, 1, to, 0);
            if n == 1 {
                return Ok(());
            }
            ensure!(
                n == 0 && start.elapsed() < Duration::from_secs(2),
                "requeue={n}"
            );
            thread::yield_now();
        }
    }
    fn waiter(
        self: &Arc<Self>,
        ms: i64,
        repeat: bool,
    ) -> (mpsc::Receiver<i32>, thread::JoinHandle<Result<i64>>) {
        let (send, recv) = mpsc::channel();
        let words = self.clone();
        let handle = thread::spawn(move || {
            let mut end: libc::timespec = unsafe { mem::zeroed() };
            ok(unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut end) })?;
            end.tv_nsec += ms * 1_000_000;
            end.tv_sec += end.tv_nsec / 1_000_000_000;
            end.tv_nsec %= 1_000_000_000;
            let tid = unsafe { libc::gettid() };
            if !repeat {
                send.send(tid)?;
                return Ok(words.call(0, WAIT_BIT, 0, ptr::from_ref(&end) as i64, 0, 1));
            }
            let zero = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            for i in 0..128 {
                send.send(tid)?;
                ensure!(words.call(i % 2, WAIT_BIT, 0, 0, 0, 1) == 0);
                if i % 16 == 15 {
                    ensure!(
                        words.call(i % 2, WAIT, 0, ptr::from_ref(&zero) as i64, 0, 0)
                            == -i64::from(libc::ETIMEDOUT)
                    );
                    ensure!(words.call(i % 2, WAIT, 1, 0, 0, 0) == -i64::from(libc::EAGAIN));
                }
            }
            send.send(tid)?;
            ensure!(words.call(0, WAIT, 0, 0, 0, 0) == -i64::from(libc::EINTR));
            send.send(tid)?;
            Ok(words.call(1, WAIT, 0, 0, 0, 0))
        });
        (recv, handle)
    }
}

fn requeue(mode: &str) -> Result<()> {
    extern "C" fn interrupt(_: i32) {}
    unsafe {
        let mut action: libc::sigaction = mem::zeroed();
        action.sa_sigaction = interrupt as *const () as _;
        ok(libc::sigaction(libc::SIGUSR1, &action, ptr::null_mut()))?;
    }
    let w = Arc::new(Words::default());
    if mode == "negative" {
        for (n, m) in [(-1, 0), (0, -1)] {
            ensure!(w.call(0, MOVE, n, m, 1, 0) == -i64::from(libc::EINVAL));
        }
        return Ok(());
    }
    let (started, t) = w.waiter(if mode == "timeout" { 250 } else { 2000 }, mode == "repeat");
    let tid = sleeping_waiter(&started)?;
    let signal = || unsafe { libc::syscall(libc::SYS_tgkill, libc::getpid(), tid, libc::SIGUSR1) };
    if mode != "repeat" {
        w.move_one(0, 1)?;
    }
    let mut expected = 0;
    match mode {
        "repeat" => {
            for i in 0..130 {
                if i != 0 {
                    ensure!(sleeping_waiter(&started)? == tid);
                }
                w.move_one(i % 2, 2)?;
                if i == 128 {
                    ensure!(signal() == 0);
                } else {
                    if i < 128 {
                        ensure!(w.call(2, WAKE_BIT, 1, 0, 0, 2) == 0);
                    }
                    let woke = w.call(2, WAKE, 1, 0, 0, 0);
                    ensure!(woke == 1, "iteration {i}: wake={woke}");
                }
            }
        }
        "mixed" => {
            let (ready, second) = w.waiter(2000, false);
            sleeping_waiter(&ready)?;
            w.move_one(0, 1)?;
            ensure!(w.call(1, MOVE, 1, 1, 2, 0) == 2);
            ensure!(w.call(2, WAKE, 1, 0, 0, 0) == 1);
            ensure!(second.join().unwrap()? == 0);
        }
        "wake-op" => {
            // FUTEX_OP(ADD, delta, CMP_LT, threshold), signed 12-bit operands.
            let op = |delta: u32, threshold: u32| {
                0x12000000 | ((delta & 4095) << 12) | (threshold & 4095)
            };
            ensure!(w.call(3, libc::FUTEX_WAKE_OP, 1, 1, 1, op(0, 4093)) == 0);
            w.0[1].store(-2, SeqCst);
            ensure!(w.call(3, libc::FUTEX_WAKE_OP, 1, 1, 1, op(4095, 0)) == 1);
            ensure!(w.0[1].load(SeqCst) == -3);
        }
        _ => {
            ensure!(w.call(1, MOVE, 0, 0, 2, 0) == 0);
            ensure!(w.call(1, MOVE, 0, 1, 2, 0) == 1);
            ensure!(w.call(2, WAKE_BIT, 1, 0, 0, 2) == 0);
            match mode {
                "timeout" => expected = -i64::from(libc::ETIMEDOUT),
                "signal" => {
                    ensure!(signal() == 0);
                    expected = -i64::from(libc::EINTR);
                }
                _ => ensure!(w.call(2, WAKE_BIT, 1, 0, 0, 1) == 1),
            }
        }
    }
    ensure!(t.join().unwrap()? == expected);
    for i in 0..3 {
        ensure!(w.call(i, WAKE, 1, 0, 0, 0) == 0);
    }
    Ok(())
}
