// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::time::{Duration, Instant};

const WAITV: i64 = 449;
const WAKE: i64 = 454;
const WAIT: i64 = 455;
const REQUEUE: i64 = 456;
const WORD: u32 = 2;
const PRIVATE: u32 = WORD | libc::FUTEX_PRIVATE_FLAG as u32;

#[repr(C)]
struct Entry {
    value: u64,
    address: *const u32,
    flags: u32,
    reserved: u32,
}

fn entry(word: &u32) -> Entry {
    Entry {
        value: 0,
        address: word,
        flags: PRIVATE,
        reserved: 0,
    }
}

fn deadline() -> Result<libc::timespec> {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    ok(unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) })?;
    t.tv_sec += 2;
    Ok(t)
}

pub(super) fn register(s: &mut Suite) {
    s.contract(
        "syscall/futex_waitv/invalid-and-expired",
        Scope::Portable,
        invalid,
    );
    s.contract("syscall/futex_wait/shared-fork", Scope::Portable, shared);
    for vector in [true, false] {
        let item = if vector { "vector-legacy-wake" } else { "mask" };
        s.contract(
            format!("syscall/futex_requeue/{item}"),
            Scope::Portable,
            move || {
                for _ in 0..4 {
                    requeue(vector)?;
                }
                Ok(())
            },
        );
    }
}

fn invalid() -> Result<()> {
    let words = [0u32, 1];
    let mut v = [entry(&words[0]), entry(&words[1])];
    let expired = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: futex2 gets aligned words and complete entries. The over-limit
    // vector length must be rejected without touching the entries.
    unsafe {
        let p = words.as_ptr();
        let invalid = -i64::from(libc::EINVAL);
        let again = -i64::from(libc::EAGAIN);
        let timeout = -i64::from(libc::ETIMEDOUT);
        ensure!(rc(libc::syscall(WAITV, v.as_ptr(), 2, 0, 0, 0)) == again);
        ensure!(libc::syscall(WAKE, p, 1, 1, PRIVATE) == 0);
        ensure!(rc(libc::syscall(WAITV, v.as_ptr(), 129, 0, 0, 0)) == invalid);
        v[1].value = 1;
        ensure!(
            rc(libc::syscall(
                WAITV,
                v.as_ptr(),
                2,
                0,
                &expired,
                libc::CLOCK_REALTIME
            )) == timeout
        );
        ensure!(libc::syscall(WAKE, p.add(1), 1, 1, PRIVATE) == 0);
        v[1].reserved = 1;
        ensure!(rc(libc::syscall(WAITV, v.as_ptr(), 2, 0, 0, 0)) == invalid);
        ensure!(rc(libc::syscall(REQUEUE, v.as_ptr(), 0, 1, 1)) == invalid);
        ensure!(rc(libc::syscall(WAKE, p, 1u64 << 32, 1, PRIVATE)) == invalid);
        ensure!(rc(libc::syscall(WAIT, p, 1, 1, PRIVATE, 0, 99)) == again);
        ensure!(
            rc(libc::syscall(
                WAIT,
                p,
                0,
                1,
                PRIVATE,
                &expired,
                libc::CLOCK_MONOTONIC
            )) == timeout
        );
        ensure!(rc(libc::syscall(WAIT, p, 0, 1, PRIVATE, &expired, 99)) == invalid);
        ensure!(
            rc(libc::syscall(
                libc::SYS_futex,
                p,
                libc::FUTEX_CMP_REQUEUE | libc::FUTEX_PRIVATE_FLAG,
                0,
                1,
                p.add(1),
                1
            )) == again
        );
    }
    Ok(())
}

fn requeue(vector: bool) -> Result<()> {
    let words = [0u32; 3];
    let source = &words[usize::from(vector)];
    let dst = &words[2];
    // SAFETY: the scoped waiter and all syscalls borrow the same aligned,
    // immutable words; the scope joins before the storage goes away.
    unsafe {
        let (ready, started) = std::sync::mpsc::channel();
        std::thread::scope(|scope| -> Result<()> {
            let task = scope.spawn(|| -> Result<()> {
                let until = deadline()?;
                ready.send(libc::gettid())?;
                if vector {
                    let v = [entry(&words[0]), entry(&words[1])];
                    ensure!(
                        libc::syscall(WAITV, v.as_ptr(), 2, 0, &until, libc::CLOCK_MONOTONIC) == 1
                    );
                } else {
                    ensure!(
                        libc::syscall(WAIT, source, 0, 4, PRIVATE, &until, libc::CLOCK_MONOTONIC)
                            == 0
                    );
                }
                Ok(())
            });
            // Moving during Linux wait setup can make it retry on the old address.
            let tid = started.recv_timeout(Duration::from_secs(1))?;
            let path = format!("/proc/self/task/{tid}/stat");
            let start = Instant::now();
            while !fs::read_to_string(&path)?.contains(") S ") {
                ensure!(
                    start.elapsed() < Duration::from_secs(1),
                    "waiter did not sleep"
                );
                std::thread::yield_now();
            }
            let mut pair = [entry(source), entry(dst)];
            pair[0].value = 1;
            ensure!(rc(libc::syscall(REQUEUE, pair.as_ptr(), 0, 0, 1)) == -i64::from(libc::EAGAIN));
            pair[0].value = 0;
            let start = Instant::now();
            loop {
                let n = rc(libc::syscall(REQUEUE, pair.as_ptr(), 0, 0, 1));
                if n == 1 {
                    break;
                }
                ensure!(
                    n == 0 && start.elapsed() < Duration::from_secs(2),
                    "requeue={n}"
                );
                std::thread::yield_now();
            }
            ensure!(libc::syscall(WAKE, source, 4, 1, PRIVATE) == 0);
            ensure!(libc::syscall(WAKE, dst, 4, 0, PRIVATE) == 0);
            if vector {
                ensure!(
                    libc::syscall(
                        libc::SYS_futex,
                        dst,
                        libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
                        1,
                        0,
                        0,
                        0
                    ) == 1
                );
            } else {
                ensure!(libc::syscall(WAKE, dst, 1, 1, PRIVATE) == 0);
                ensure!(libc::syscall(WAKE, dst, 4, 1, PRIVATE) == 1);
            }
            task.join().unwrap()?;
            ensure!(libc::syscall(WAKE, words.as_ptr(), 1, 1, PRIVATE) == 0);
            Ok(())
        })
    }
}

fn shared() -> Result<()> {
    // SAFETY: a single shared, page-aligned word lives until after reaping.
    unsafe {
        let p = libc::mmap(
            ptr::null_mut(),
            page(),
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        ensure!(p != libc::MAP_FAILED);
        let pid = child(|| {
            let until = deadline()?;
            ensure!(libc::syscall(WAIT, p, 0, 1, WORD, &until, libc::CLOCK_MONOTONIC) == 0);
            Ok(())
        })?;
        for i in 0..=1000 {
            let n = libc::syscall(WAKE, p, 1, 1, WORD);
            if n == 1 {
                break;
            }
            ensure!(i < 1000 && n == 0);
            std::thread::sleep(Duration::from_millis(1));
        }
        ensure!(wait(pid, 0)? == 0);
        ok(libc::munmap(p, page()))?;
    }
    Ok(())
}
