// SPDX-License-Identifier: MPL-2.0

use super::{support::*, *};
use std::{
    fs::{self, File},
    io::{Read, Seek},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    time::Duration,
};

pub(super) fn register(s: &mut Suite) {
    s.contract(
        "procfs/coredump_filter/inheritance",
        Scope::Portable,
        || {
            use std::os::unix::process::CommandExt;
            const PATH: &str = "/proc/self/coredump_filter";

            nobody()?;
            // Restore the normal post-exec dumpable state after the UID change.
            // SAFETY: PR_SET_DUMPABLE takes a scalar flag and no pointers.
            ok(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) })?;
            for (value, mask) in [
                ("010", "00000008\n"),
                ("17", "00000011\n"),
                ("0x17\n", "00000017\n"),
            ] {
                fs::write(PATH, value)?;
                ensure!(fs::read_to_string(PATH)? == mask);
            }
            ensure!(fs::write(PATH, "invalid").unwrap_err().raw_os_error() == Some(libc::EINVAL));
            let pid = child(|| {
                ensure!(fs::read_to_string(PATH)? == "00000017\n");
                fs::write(PATH, "0x13")?;
                Err(Command::new("/probe")
                    .arg0("compat-coredump-filter")
                    .exec()
                    .into())
            })?;
            ensure!(wait(pid, 0)? == 0);
            ensure!(fs::read_to_string(PATH)? == "00000017\n");
            Ok(())
        },
    );
    s.contract("procfs/exe/canonical-path", Scope::Portable, || {
        for directory in ["/proc", "/proc/self/fd"] {
            ensure!(fs::read_link(directory).unwrap_err().raw_os_error() == Some(libc::EINVAL));
        }
        // The reference runs /init, a hard link to /probe.
        let resolved = fs::canonicalize("/proc/self/exe")?;
        ensure!(resolved == fs::read_link("/proc/self/exe")?);
        let exe = fs::metadata(resolved)?;
        let probe = fs::metadata("/probe")?;
        ensure!((exe.dev(), exe.ino()) == (probe.dev(), probe.ino()));
        Ok(())
    });
    s.contract("procfs/task/live-thread-links", Scope::Portable, || {
        use std::{sync::mpsc, thread, time::Instant};
        let path = "/proc/self/task";
        let links = || fs::metadata(path).map(|m| m.nlink());
        let before = links()?;
        ensure!(before == 2 + fs::read_dir(path)?.count() as u64);
        let (ready, started) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let worker = thread::spawn(move || {
            ready.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5))
        });
        started.recv_timeout(Duration::from_secs(2))?;
        ensure!(links()? == before + 1);
        release.send(())?;
        worker.join().unwrap()?;
        let start = Instant::now();
        while links()? != before {
            ensure!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    });
    s.contract("procfs/maps/concurrent-copyout", Scope::Portable, maps);
    for (name, dir) in [
        ("pid", "/proc"),
        ("task", "/proc/self/task"),
        ("fd", "/proc/self/fd"),
        ("fdinfo", "/proc/self/fdinfo"),
    ] {
        for prefix in ["0", "+"] {
            let item = if prefix == "0" {
                "leading-zero"
            } else {
                "plus"
            };
            s.case(format!("procfs/{name}/{item}"), libc::ENOENT, move || {
                let file = File::open(".")?;
                let id = match name {
                    "pid" => std::process::id() as i32,
                    "task" => unsafe { libc::gettid() },
                    _ => file.as_raw_fd(),
                };
                fs::symlink_metadata(format!("{dir}/{id}"))?;
                Ok(json!(
                    fs::symlink_metadata(format!("{dir}/{prefix}{id}"))
                        .unwrap_err()
                        .raw_os_error()
                ))
            });
        }
    }
    for (name, path, size) in [
        ("self", "self", 0),
        ("exe", "self/exe", 0),
        ("cwd", "self/cwd", 0),
        ("root", "self/root", 0),
        ("mounts", "mounts", 11),
        ("net", "net", 8),
        ("fd", "self/fd", 64),
    ] {
        s.case(format!("procfs/{name}/link-size"), size, move || {
            let f = File::open(".")?;
            let mut path = format!("/proc/{path}");
            if name == "fd" {
                path.push_str(&format!("/{}", f.as_raw_fd()));
            }
            let m = fs::symlink_metadata(path)?;
            ensure!(m.is_symlink());
            Ok(json!(m.len()))
        });
    }
    for name in ["mounts", "net"] {
        s.case(
            format!("procfs/{name}/target"),
            format!("self/{name}"),
            move || Ok(json!(fs::read_link(format!("/proc/{name}"))?)),
        );
    }
    s.case("procfs/net/tcp-alias", true, || {
        let a = fs::metadata("/proc/net/tcp")?;
        let b = fs::metadata("/proc/self/net/tcp")?;
        Ok(json!((a.dev(), a.ino()) == (b.dev(), b.ino())))
    });
    s.case(
        "procfs/cwd/follow-root-and-cwd",
        ["/", "/proc", "/proc"],
        || {
            let saved = File::open(".")?;
            env::set_current_dir("/")?;
            let before = fs::read_link("/proc/self/cwd")?;
            env::set_current_dir("/proc/self/root/proc")?;
            let after = fs::read_link("/proc/self/cwd")?;
            let thread = fs::read_link("/proc/thread-self/cwd")?;
            env::set_current_dir("/proc/self/cwd")?;
            // SAFETY: saved is an open directory, and cwd belongs to this case only.
            ok(unsafe { libc::fchdir(saved.as_raw_fd()) })?;
            Ok(json!([before, after, thread]))
        },
    );
    for name in ["uuid", "boot_id"] {
        s.case(
            format!("procfs/{name}/stable-after-rewind"),
            name == "boot_id",
            move || {
                let path = format!("/proc/sys/kernel/random/{name}");
                let mut f = File::open(&path)?;
                let mut a = vec![0; 37];
                f.read_exact(&mut a[..9])?;
                f.read_exact(&mut a[9..])?;
                ensure!(read_once(&f, 38)?.is_empty());
                f.rewind()?;
                let b = read_once(&f, 38)?;
                let c = fs::read(&path)?;
                for value in [&a, &b, &c] {
                    ensure!(value.len() == 37 && value[36] == b'\n');
                    ensure!(value[14] == b'4' && matches!(value[19], b'8' | b'9' | b'a' | b'b'));
                    ensure!(value[..36].iter().enumerate().all(|(i, b)| {
                        if matches!(i, 8 | 13 | 18 | 23) {
                            *b == b'-'
                        } else {
                            b.is_ascii_hexdigit()
                        }
                    }));
                }
                ensure!((a == c) == (name == "boot_id") && (b == c) == (name == "boot_id"));
                Ok(json!(a == b))
            },
        );
    }
    s.contract("procfs/stat/idle-ticks", Scope::Portable, || {
        let before = uptime(1)?;
        let mut stat = String::new();
        File::open("/proc/stat")?
            .take(4096)
            .read_to_string(&mut stat)?;
        let idle = field(&stat, 4)?;
        ensure!(
            (before..=uptime(1)?).contains(&idle),
            "idle={idle}, before={before}"
        );
        Ok(())
    });
    s.contract("procfs/self/cpu-and-vmsize", Scope::Portable, || {
        task_stats("self", libc::CLOCK_PROCESS_CPUTIME_ID, process_ticks)
    });
    s.contract("procfs/thread-self/cpu-and-vmsize", Scope::Portable, || {
        task_stats("thread-self", libc::CLOCK_THREAD_CPUTIME_ID, thread_ticks)
    });
}

fn maps() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let done = AtomicBool::new(false);
    let touch = |file: Option<File>| -> Result<()> {
        // SAFETY: only read(2) touches this fresh mapping before munmap,
        // exercising faults during procfs copyout.
        unsafe {
            let addr = libc::mmap(
                std::ptr::null_mut(),
                page(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            ensure!(addr != libc::MAP_FAILED);
            if let Some(f) = file {
                ensure!(libc::read(f.as_raw_fd(), addr, page()) > 0);
            }
            ok(libc::munmap(addr, page()))?;
        }
        Ok(())
    };
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| -> Result<()> {
            while !done.load(Ordering::Acquire) {
                touch(None)?;
            }
            Ok(())
        });
        let result = (0..500).try_for_each(|_| touch(Some(File::open("/proc/self/maps")?)));
        done.store(true, Ordering::Release);
        writer.join().unwrap()?;
        result
    })
}

fn field(line: &str, index: usize) -> Result<u64> {
    Ok(line
        .split_whitespace()
        .nth(index)
        .context("missing procfs field")?
        .parse()?)
}

fn uptime(index: usize) -> Result<u64> {
    let line = fs::read_to_string("/proc/uptime")?;
    let (sec, frac) = line
        .split_whitespace()
        .nth(index)
        .context("uptime")?
        .split_once('.')
        .context("centiseconds")?;
    ensure!(frac.len() == 2);
    Ok(sec.parse::<u64>()? * 100 + frac.parse::<u64>()?)
}

fn process_ticks() -> Result<[u64; 2]> {
    // SAFETY: the syscall initializes the four integer counters on success.
    unsafe {
        let mut t = std::mem::zeroed();
        ensure!(libc::times(&mut t) != -1);
        Ok([t.tms_utime.try_into()?, t.tms_stime.try_into()?])
    }
}

const USER_HZ: u64 = 100;

fn user_ticks(time: libc::timeval) -> Result<u64> {
    ensure!((0..1_000_000).contains(&time.tv_usec));
    let seconds = u64::try_from(time.tv_sec)?;
    let micros = u64::try_from(time.tv_usec)?;
    Ok(seconds * USER_HZ + micros / (1_000_000 / USER_HZ))
}

fn thread_ticks() -> Result<[u64; 2]> {
    // Linux adjusts thread and thread-group CPU times independently, even for a lone thread.
    // SAFETY: getrusage writes to a live, writable rusage buffer.
    let usage = unsafe {
        let mut usage = std::mem::zeroed();
        ok(libc::getrusage(libc::RUSAGE_THREAD, &mut usage))?;
        usage
    };
    Ok([user_ticks(usage.ru_utime)?, user_ticks(usage.ru_stime)?])
}

fn task_stats(name: &str, clock: libc::clockid_t, ticks: fn() -> Result<[u64; 2]>) -> Result<()> {
    // SAFETY: querying the local ELF aux vector and clock does not mutate process state.
    unsafe {
        ensure!(
            libc::getauxval(libc::AT_CLKTCK) == USER_HZ as libc::c_ulong
                && libc::sysconf(libc::_SC_CLK_TCK) == USER_HZ as libc::c_long
        );
        let mut t: libc::timespec = std::mem::zeroed();
        loop {
            ok(libc::clock_gettime(clock, &mut t))?;
            if Duration::new(t.tv_sec as u64, t.tv_nsec as u32) >= Duration::from_millis(100) {
                break;
            }
        }
    }
    let before = ticks()?;
    let stat = fs::read_to_string(format!("/proc/{name}/stat"))?;
    let after = ticks()?;
    let (_, fields) = stat.rsplit_once(')').context("comm")?;
    let get = |n: usize| field(fields, n - 3);
    let observed = [get(14)?, get(15)?];
    ensure!(
        (before[0]..=after[0]).contains(&observed[0])
            && (before[1]..=after[1]).contains(&observed[1]),
        "/proc/{name}/stat [user, system] ticks: before={before:?}, observed={observed:?}, after={after:?}"
    );
    ensure!(get(21)? == 0 && get(22)? <= uptime(0)? + 1);
    let status = fs::read_to_string("/proc/self/status")?;
    let kb = field(
        status
            .lines()
            .find(|s| s.starts_with("VmSize:"))
            .context("VmSize")?,
        1,
    )?;
    ensure!(kb * 1024 == get(23)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::below_tick(0, 9_999, 0)]
    #[case::exact_tick(0, 10_000, 1)]
    #[case::before_second(0, 999_999, 99)]
    #[case::whole_second(1, 0, 100)]
    #[case::fractional_second(2, 129_999, 212)]
    fn thread_cpu_time_truncates_to_procfs_ticks(
        #[case] tv_sec: libc::time_t,
        #[case] tv_usec: libc::suseconds_t,
        #[case] expected: u64,
    ) {
        assert_eq!(
            user_ticks(libc::timeval { tv_sec, tv_usec }).unwrap(),
            expected
        );
    }
}
