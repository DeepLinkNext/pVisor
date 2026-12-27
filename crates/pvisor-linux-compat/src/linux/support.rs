// SPDX-License-Identifier: MPL-2.0

use anyhow::{Result, ensure};
use std::{
    fs::File,
    io,
    os::fd::{AsRawFd, FromRawFd},
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

/// Normalize syscall failures without comparing platform-specific error strings.
pub(super) fn rc(value: i64) -> i64 {
    if value == -1 {
        -i64::from(io::Error::last_os_error().raw_os_error().unwrap())
    } else {
        value
    }
}

pub(super) fn ok(value: i32) -> io::Result<i32> {
    if value == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(value)
    }
}

/// Takes ownership of a fresh descriptor returned by libc.
pub(super) unsafe fn owned(fd: i32) -> io::Result<File> {
    let fd = ok(fd)?;
    // SAFETY: the caller transfers ownership on success.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn fork() -> io::Result<i32> {
    // SAFETY: only used by the single-threaded probe, never the test harness.
    ok(unsafe { libc::fork() })
}

pub(super) fn wait(pid: i32, flags: i32) -> Result<i32> {
    let mut status = 0;
    // SAFETY: pid is a child of this probe; status is writable.
    ensure!(pid > 0 && ok(unsafe { libc::waitpid(pid, &mut status, flags) })? == pid);
    Ok(status)
}

pub(super) fn page() -> usize {
    // SAFETY: sysconf takes no pointers.
    usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap()
}

// Requeue during Linux wait setup can make the waiter retry on its original
// address. Match the current wait announcement before checking for sleep.
pub(super) fn sleeping_waiter(started: &Receiver<i32>) -> Result<i32> {
    let tid = started.recv_timeout(Duration::from_secs(1))?;
    let path = format!("/proc/self/task/{tid}/stat");
    let start = Instant::now();
    while !std::fs::read_to_string(&path)?.contains(") S ") {
        ensure!(
            start.elapsed() < Duration::from_secs(1),
            "waiter {tid} did not sleep"
        );
        std::thread::yield_now();
    }
    Ok(tid)
}

pub(super) fn read_once(file: &File, len: usize) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut data = vec![0; len];
    let n = (&*file).read(&mut data)?;
    data.truncate(n);
    Ok(data)
}

pub(super) fn available(file: &impl AsRawFd) -> io::Result<i32> {
    let mut bytes = 99i32;
    // SAFETY: FIONREAD fills one integer.
    ok(unsafe { libc::ioctl(file.as_raw_fd(), libc::FIONREAD, &mut bytes) })?;
    Ok(bytes)
}

pub(super) fn poll(file: &impl AsRawFd, events: i16, ms: i32) -> io::Result<i16> {
    let mut fd = libc::pollfd {
        fd: file.as_raw_fd(),
        events,
        revents: 0,
    };
    // SAFETY: one live pollfd, bounded timeout.
    let ready = ok(unsafe { libc::poll(&mut fd, 1, ms) })?;
    if ready != i32::from(fd.revents != 0) {
        return Err(io::Error::other("inconsistent poll count"));
    }
    Ok(fd.revents)
}

pub(super) fn scratch() -> io::Result<tempfile::TempDir> {
    tempfile::tempdir_in("/dev/shm")
}

/// Two writable pages followed by an inaccessible page for ABI boundary checks.
pub(super) struct Guard {
    pub(super) end: *mut u8,
}

impl Guard {
    pub(super) fn new() -> Result<Self> {
        // SAFETY: anonymous private allocation; only the final page is protected.
        unsafe {
            let base = libc::mmap(
                std::ptr::null_mut(),
                3 * page(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            ensure!(base != libc::MAP_FAILED);
            let guard = Self {
                end: base.cast::<u8>().add(2 * page()),
            };
            ok(libc::mprotect(guard.end.cast(), page(), libc::PROT_NONE))?;
            Ok(guard)
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: the guard owns precisely this allocation.
        unsafe {
            libc::munmap(self.end.sub(2 * page()).cast(), 3 * page());
        }
    }
}

pub(super) fn nobody() -> Result<()> {
    // SAFETY: the case process permanently relinquishes supplementary groups and IDs.
    unsafe {
        ok(libc::setgroups(0, std::ptr::null()))?;
        ok(libc::setgid(65534))?;
        ok(libc::setuid(65534))?;
    }
    Ok(())
}

pub(super) fn unprivileged() -> Result<()> {
    // SAFETY: permanently drop privilege only in the case child.
    unsafe {
        ok(libc::setgid(12345))?;
        ok(libc::setuid(12345))?;
        ensure!(libc::getuid() == 12345 && libc::getgid() == 12345);
    }
    Ok(())
}

pub(super) fn child(f: impl FnOnce() -> Result<()>) -> Result<i32> {
    let pid = fork()?;
    if pid == 0 {
        // SAFETY: a nested child must not emit a second case result or drop parent resources.
        unsafe {
            libc::alarm(5);
        }
        let code = match f() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("child failed: {e:#}");
                1
            }
        };
        unsafe { libc::_exit(code) }
    }
    Ok(pid)
}
