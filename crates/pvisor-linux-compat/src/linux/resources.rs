// SPDX-License-Identifier: MPL-2.0

use super::{support::*, *};
use std::{
    fs::File,
    io::Seek,
    mem,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileExt, MetadataExt},
            process::CommandExt,
        },
    },
    ptr,
    sync::atomic::{AtomicBool, AtomicI32, Ordering},
    thread,
    time::Duration,
};

pub(super) fn register(s: &mut Suite) {
    s.contract(
        "syscall/setrlimit/nproc-thread-exec",
        Scope::Portable,
        || {
            let pid = child(|| {
                set_limit()?;
                // Exec must replace the group leader without retaining its UID slot.
                thread::spawn(|| {
                    let error = Command::new("/probe")
                        .arg0("compat-after-thread-exec")
                        .exec();
                    eprintln!("exec: {error}");
                    std::process::exit(1);
                })
                .join()
                .unwrap();
                anyhow::bail!("exec returned")
            })?;
            ensure!(wait(pid, 0)? == 0);
            Ok(())
        },
    );
    s.contract("syscall/setrlimit/nproc-zombie", Scope::Portable, || {
        set_limit()?;
        zombie(reject_fork)?;
        ensure!(wait(child(|| Ok(()))?, 0)? == 0);
        busy(|_| reject_fork())
    });
    s.contract("cgroupfs/pids/thread-migration", Scope::Portable, tasks);
    s.contract("tmpfs/fallocate/sparse", Scope::Portable, sparse);
    s.contract("tmpfs/fallocate/enospc", Scope::Portable, || {
        tmpfs::mounted(c"tmpfs", c"size=16k", capacity)
    });
}

fn set_limit() -> Result<()> {
    let lim = libc::rlimit {
        rlim_cur: 2,
        rlim_max: 2,
    };
    ok(unsafe { libc::setrlimit(libc::RLIMIT_NPROC, &lim) })?;
    unprivileged()
}

fn reject_fork() -> Result<()> {
    // SAFETY: even on a regression the extra child exits immediately.
    unsafe {
        let pid = libc::fork();
        if pid == 0 {
            libc::_exit(1)
        }
        ensure!(rc(pid.into()) == -i64::from(libc::EAGAIN));
    }
    Ok(())
}

fn zombie(test: impl FnOnce() -> Result<()>) -> Result<()> {
    let pid = child(|| Ok(()))?;
    unsafe {
        let mut info = mem::zeroed();
        ok(libc::waitid(
            libc::P_PID,
            pid as _,
            &mut info,
            libc::WEXITED | libc::WNOWAIT,
        ))?;
    }
    let result = test();
    ensure!(wait(pid, 0)? == 0);
    result
}

fn busy(test: impl FnOnce(i32) -> Result<()>) -> Result<()> {
    let ready = AtomicI32::new(0);
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            ready.store(unsafe { libc::gettid() }, Ordering::Release);
            while !stop.load(Ordering::Acquire) {
                thread::yield_now();
            }
        });
        while ready.load(Ordering::Acquire) == 0 {
            thread::yield_now();
        }
        let result = test(ready.load(Ordering::Acquire));
        stop.store(true, Ordering::Release);
        worker.join().unwrap();
        result
    })
}

fn count(path: &str) -> Result<u32> {
    Ok(fs::read_to_string(path)?.trim().parse()?)
}

fn procs() -> Result<u32> {
    // SAFETY: the kernel fills the complete sysinfo buffer.
    unsafe {
        let mut info = mem::zeroed();
        ok(libc::sysinfo(&mut info))?;
        Ok(info.procs.into())
    }
}

fn tasks() -> Result<()> {
    env::set_current_dir("/sys/fs/cgroup")?;
    fs::write("cgroup.subtree_control", "+pids")?;
    fs::create_dir("limits")?;
    env::set_current_dir("limits")?;
    fs::write("cgroup.subtree_control", "+pids")?;
    fs::create_dir("a")?;
    fs::create_dir("b")?;
    fs::write("a/cgroup.procs", "0")?;
    fs::write("pids.max", "2")?;
    let mut args = [0u64; 11];
    args[0] = libc::CLONE_PIDFD as _;
    args[1] = 1;
    args[4] = libc::SIGCHLD as _;
    // SAFETY: a deliberately invalid pidfd copyout must fail before publication.
    unsafe {
        let pid = libc::syscall(libc::SYS_clone3, args.as_ptr(), size_of_val(&args));
        if pid == 0 {
            libc::_exit(1)
        }
        ensure!(rc(pid) == -i64::from(libc::EFAULT));
    }
    ensure!(count("a/pids.current")? == 1);
    let before = procs()?;
    busy(|tid| {
        ensure!(procs()? == before + 1);
        ensure!(count("a/pids.current")? == 2 && count("pids.current")? == 2);
        fs::write("cgroup.subtree_control", "-pids")?;
        fs::write("cgroup.subtree_control", "+pids")?;
        ensure!(count("a/pids.current")? == 2);
        ensure!(
            thread::Builder::new()
                .spawn(|| {})
                .unwrap_err()
                .raw_os_error()
                == Some(libc::EAGAIN)
        );
        reject_fork()?;
        fs::write("b/cgroup.procs", "0")?;
        ensure!(count("a/pids.current")? == 0 && count("b/pids.current")? == 2);
        ensure!(count("pids.current")? == 2 && count("pids.peak")? == 3);
        let ids = fs::read_to_string("b/cgroup.threads")?
            .split_whitespace()
            .map(str::parse::<i32>)
            .collect::<Result<BTreeSet<_>, _>>()?;
        ensure!(ids == BTreeSet::from([std::process::id() as i32, tid]));
        loop {
            let before = procs()?;
            let line = fs::read_to_string("/proc/loadavg")?;
            let (running, total) = line
                .split_whitespace()
                .nth(3)
                .context("tasks")?
                .split_once('/')
                .context("counts")?;
            let (running, total) = (running.parse::<u32>()?, total.parse::<u32>()?);
            ensure!(running >= 2 && total >= running);
            if before == procs()? {
                ensure!(before == total);
                break;
            }
        }
        let stat = fs::read_to_string("/proc/stat")?;
        let running = stat
            .lines()
            .find_map(|line| line.strip_prefix("procs_running "))
            .context("procs_running")?;
        ensure!(running.parse::<u32>()? >= 2);
        Ok(())
    })?;
    while count("pids.current")? != 1 {
        thread::sleep(Duration::from_millis(1));
    }
    zombie(|| {
        ensure!(count("pids.current")? == 2);
        Ok(())
    })?;
    ensure!(count("pids.current")? == 1);
    fs::write("../cgroup.procs", "0")?;
    ensure!(count("pids.current")? == 0);
    fs::remove_dir("a")?;
    fs::remove_dir("b")?;
    env::set_current_dir("..")?;
    fs::remove_dir("limits")?;
    Ok(())
}

fn free(f: &File) -> Result<u64> {
    unsafe {
        let mut info = mem::zeroed();
        ok(libc::fstatfs(f.as_raw_fd(), &mut info))?;
        Ok(info.f_bavail)
    }
}

fn blocks(f: &File, size: u64, pages: u64) -> Result<()> {
    let m = f.metadata()?;
    ensure!(
        (m.len(), m.blocks()) == (size, pages * (page() as u64 / 512)),
        "{m:?}"
    );
    Ok(())
}

const KEEP: i32 = libc::FALLOC_FL_KEEP_SIZE;
const PUNCH: i32 = KEEP | libc::FALLOC_FL_PUNCH_HOLE;

fn allocate(f: &File, flags: i32, start: u64, len: u64) -> io::Result<()> {
    ok(unsafe { libc::fallocate(f.as_raw_fd(), flags, start as _, len as _) })?;
    Ok(())
}

fn sparse() -> Result<()> {
    let p = page() as u64;
    let f = tempfile::tempfile_in("/dev/shm")?;
    let fd = f.as_raw_fd();
    let available = free(&f)?;
    ensure!(available > 4);
    f.set_len(16 * p)?;
    blocks(&f, 16 * p, 0)?;
    // SAFETY: touch only the first byte of the live mapping.
    unsafe {
        let map = libc::mmap(
            ptr::null_mut(),
            16 * page(),
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            0,
        );
        ensure!(map != libc::MAP_FAILED && map.cast::<u8>().read_volatile() == 0);
        blocks(&f, 16 * p, 1)?;
        ok(libc::munmap(map, 16 * page()))?;
    }
    allocate(&f, PUNCH, 0, p)?;
    ensure!(f.write_at(b"a", p)? == 1);
    allocate(&f, KEEP, 20 * p, p)?;
    blocks(&f, 16 * p, 2)?;
    allocate(&f, 0, 20 * p, p)?;
    blocks(&f, 21 * p, 2)?;
    let seek = || unsafe { libc::lseek(fd, (2 * p) as _, libc::SEEK_DATA) };
    ensure!(seek() == (20 * p) as i64);
    ensure!(f.write_at(b"b", 20 * p)? == 1 && seek() == (20 * p) as i64);
    ensure!(free(&f)? == available - 2);
    ensure!(
        allocate(&f, 0, 0, (available + 1) * p)
            .unwrap_err()
            .raw_os_error()
            == Some(libc::ENOSPC)
    );
    blocks(&f, 21 * p, 2)?;
    ensure!(free(&f)? == available - 2);
    allocate(&f, PUNCH, p, p)?;
    blocks(&f, 21 * p, 1)?;
    unsafe {
        let map = libc::mmap(
            ptr::null_mut(),
            page(),
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        );
        ensure!(map != libc::MAP_FAILED);
        map.cast::<u8>().write_volatile(b'c');
        blocks(&f, 21 * p, 2)?;
        ok(libc::munmap(map, page()))?;
    }
    f.set_len(0)?;
    blocks(&f, 0, 0)?;
    allocate(&f, KEEP, p, p)?;
    f.set_len(0)?;
    blocks(&f, 0, 0)?;
    allocate(&f, 0, 0, p)?;
    ensure!(unsafe { rc(libc::lseek(fd, 0, libc::SEEK_DATA)) } == -i64::from(libc::ENXIO));
    f.set_len(0)?;
    ensure!(f.write_at(b"z", 0)? == 1);
    let far = (1u64 << 32) - 1;
    allocate(&f, 0, far, 4)?;
    blocks(&f, far + 4, 3)?;
    f.set_len(0)?;
    ensure!(free(&f)? == available);
    Ok(())
}

fn capacity() -> Result<()> {
    let p = page() as u64;
    let mut a = File::create_new("/tmp/a")?;
    let b = File::create_new("/tmp/b")?;
    ensure!(free(&a)? == 4);
    allocate(&a, KEEP, 8 * p, p)?;
    allocate(&b, 0, 0, p)?;
    ensure!(free(&a)? == 2);
    ensure!(allocate(&a, 0, 0, 3 * p).unwrap_err().raw_os_error() == Some(libc::ENOSPC));
    ensure!(free(&b)? == 2);
    blocks(&a, 0, 1)?;
    let payload = vec![0xa5; 3 * page()];
    ensure!(a.write(&payload)? == 2 * page());
    ensure!(free(&a)? == 0);
    blocks(&a, 2 * p, 3)?;
    ensure!(a.stream_position()? == 2 * p);
    ensure!(a.write(b"a").unwrap_err().raw_os_error() == Some(libc::ENOSPC));
    ensure!(a.stream_position()? == 2 * p);
    blocks(&a, 2 * p, 3)?;
    let mut data = vec![0; 2 * page()];
    a.read_exact_at(&mut data, 0)?;
    ensure!(data == payload[..data.len()], "short write lost its prefix");
    let pid = child(|| {
        b.set_len(2 * p)?;
        // SAFETY: this child intentionally faults a valid page on a full mount.
        unsafe {
            let map = libc::mmap(
                ptr::null_mut(),
                page(),
                libc::PROT_WRITE | libc::PROT_READ,
                libc::MAP_SHARED,
                b.as_raw_fd(),
                p as _,
            );
            ensure!(map != libc::MAP_FAILED);
            map.cast::<u8>().write_volatile(1);
        }
        anyhow::bail!("expected SIGBUS")
    })?;
    let status = wait(pid, 0)?;
    ensure!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGBUS);
    ensure!(a.write_at(b"b", 8 * p)? == 1);
    fs::remove_file("/tmp/b")?;
    ensure!(free(&a)? == 0);
    drop(b);
    ensure!(free(&a)? == 1);
    a.set_len(0)?;
    ensure!(free(&a)? == 4);
    drop(a);
    fs::remove_file("/tmp/a")?;
    Ok(())
}
