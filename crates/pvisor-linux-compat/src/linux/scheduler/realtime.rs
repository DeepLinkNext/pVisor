// SPDX-License-Identifier: MPL-2.0

use super::*;
use libc::{SCHED_FIFO as FIFO, SCHED_OTHER as NORMAL, SCHED_RR as RR};
use std::sync::Arc;

pub(super) fn register(s: &mut Suite) {
    s.contract(
        "syscall/sched_setscheduler/failed-transition",
        Scope::Portable,
        || {
            set(0, FIFO, 42)?;
            for (policy, n) in [(NORMAL, 1), (RR, 0), (RR, 100)] {
                let result = set_result(0, policy, n);
                ensure!(
                    result == -i64::from(libc::EINVAL),
                    "policy={policy} priority={n}: {result}"
                );
                ensure!(
                    unsafe { libc::syscall(libc::SYS_sched_getscheduler, 0) } == i64::from(FIFO)
                );
                check(42)?;
            }
            set(0, NORMAL, 0)?;
            check(0)
        },
    );
    for (name, policy) in [("fifo", FIFO), ("rr", RR)] {
        for reset in [0, 0x40000000] {
            s.contract(
                format!("syscall/sched_setscheduler/{name}-reset-{}", reset != 0),
                Scope::Portable,
                move || {
                    set(0, policy | reset, 42)?;
                    let inherited = move || {
                        let expected = if reset == 0 { policy } else { NORMAL };
                        ensure!(
                            unsafe { libc::syscall(libc::SYS_sched_getscheduler, 0) }
                                == expected as i64
                        );
                        check(if reset == 0 { 42 } else { 0 })
                    };
                    thread::spawn(inherited).join().unwrap()?;
                    ensure!(wait(child(inherited)?, 0)? == 0);
                    ensure!(
                        unsafe { libc::syscall(libc::SYS_sched_getscheduler, 0) }
                            == (policy | reset) as i64
                    );
                    Ok(())
                },
            );
        }
        s.contract(
            format!("syscall/sched_setparam/{name}-boundaries"),
            Scope::Portable,
            move || {
                set(0, policy, 90)?;
                check(90)?;
                for n in [1, 10, 49, 50, 51, 90, 99] {
                    ensure!(priority(0, n) == 0);
                    check(n)?;
                }
                for n in [-1, 0, 100] {
                    ensure!(priority(0, n) == -i64::from(libc::EINVAL));
                    check(99)?;
                }
                set(0, NORMAL, 0)?;
                check(0)
            },
        );
        s.contract(
            format!("syscall/sched_yield/order-{name}"),
            Scope::Portable,
            move || order(policy),
        )
        .cpus = 1..=1;
    }
    s.contract("syscall/sched_setparam/requeue", Scope::Portable, || {
        let peer = Peer::new(10)?;
        set(0, FIFO, 60)?;
        peer.start();
        set(peer.tid, NORMAL, 0)?;
        set(peer.tid, RR, 20)?;
        ensure!(!peer.ran());
        ensure!(priority(peer.tid, 90) == 0 && peer.ran());
        set(0, NORMAL, 0)?;
        peer.join()
    })
    .cpus = 1..=1;
    for (name, policy) in [("normal", NORMAL), ("rr", RR)] {
        s.contract(
            format!("syscall/sched_setscheduler/preemption-{name}"),
            Scope::Portable,
            move || contention(policy),
        )
        .cpus = 1..=1;
    }
}

fn param(n: i32) -> libc::sched_param {
    let mut p: libc::sched_param = unsafe { mem::zeroed() };
    p.sched_priority = n;
    p
}
fn set_result(tid: i32, policy: i32, n: i32) -> i64 {
    unsafe {
        rc(libc::syscall(
            libc::SYS_sched_setscheduler,
            tid,
            policy,
            &param(n),
        ))
    }
}
fn set(tid: i32, policy: i32, n: i32) -> Result<()> {
    let r = set_result(tid, policy, n);
    ensure!(r == 0, "policy={policy} priority={n} rc={r}");
    Ok(())
}
fn priority(tid: i32, n: i32) -> i64 {
    unsafe { rc(libc::syscall(libc::SYS_sched_setparam, tid, &param(n))) }
}
fn check(n: i32) -> Result<()> {
    unsafe {
        let mut p = param(0);
        let mut attr: libc::sched_attr = mem::zeroed();
        ensure!(libc::syscall(libc::SYS_sched_getparam, 0, &mut p) == 0);
        ensure!(
            libc::syscall(
                libc::SYS_sched_getattr,
                0,
                &mut attr,
                size_of::<libc::sched_attr>(),
                0
            ) == 0
        );
        ensure!(p.sched_priority == n && attr.sched_priority == n as u32);
    }
    Ok(())
}

struct Peer {
    tid: i32,
    ran: Arc<AtomicBool>,
    task: thread::JoinHandle<Result<()>>,
}
impl Peer {
    fn new(priority: i32) -> Result<Self> {
        let (ready, receive) = std::sync::mpsc::channel();
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let task = thread::spawn(move || {
            set(0, FIFO, priority)?;
            ready.send(unsafe { libc::gettid() })?;
            thread::park();
            flag.store(true, SeqCst);
            Ok(())
        });
        let tid = receive.recv_timeout(Duration::from_secs(2))?;
        Ok(Self { tid, ran, task })
    }
    fn start(&self) {
        self.task.thread().unpark();
    }
    fn ran(&self) -> bool {
        self.ran.load(SeqCst)
    }
    fn join(self) -> Result<()> {
        self.task.join().unwrap()?;
        ensure!(self.ran.load(SeqCst));
        Ok(())
    }
}

fn order(policy: i32) -> Result<()> {
    let peers = [Peer::new(10)?, Peer::new(60)?, Peer::new(90)?];
    set(0, policy, 60)?;
    for peer in &peers {
        peer.start();
    }
    ensure!(peers[2].ran() && !peers[0].ran());
    if policy == FIFO {
        ensure!(!peers[1].ran());
    }
    ok(unsafe { libc::sched_yield() })?;
    ensure!(peers[1].ran());
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(40) {
        ensure!(!peers[0].ran());
    }
    set(0, NORMAL, 0)?;
    for peer in peers {
        peer.join()?;
    }
    Ok(())
}

fn contention(policy: i32) -> Result<()> {
    let turn = AtomicI32::new(0);
    let run = |id| {
        let start = Instant::now();
        for _ in 0..6 {
            let mut spins = 0;
            while turn.load(SeqCst) != id {
                spins += 1;
                if spins % 4096 == 0 {
                    ensure!(start.elapsed() < Duration::from_secs(2));
                }
            }
            turn.store(1 - id, SeqCst);
        }
        Ok::<_, anyhow::Error>(())
    };
    let (ready, recv) = std::sync::mpsc::channel();
    let n = i32::from(policy == RR);
    thread::scope(|scope| -> Result<()> {
        let peer = scope.spawn(|| {
            set(0, policy, n)?;
            ready.send(())?;
            thread::park();
            run(1)
        });
        recv.recv_timeout(Duration::from_secs(2))?;
        set(0, policy, n)?;
        peer.thread().unpark();
        run(0)?;
        peer.join().unwrap()?;
        set(0, NORMAL, 0)
    })
}
