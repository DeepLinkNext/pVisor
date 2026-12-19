//! Bounded Linux inotify waits for gate-file updates.

use std::ffi::CString;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

const FILE_MASK: u32 = libc::IN_MODIFY
    | libc::IN_CLOSE_WRITE
    | libc::IN_ATTRIB
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;
const PARENT_MASK: u32 = libc::IN_CREATE
    | libc::IN_MODIFY
    | libc::IN_CLOSE_WRITE
    | libc::IN_MOVED_TO
    | libc::IN_ATTRIB
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM;

/// An inotify watch for one path: direct while the file exists, otherwise a
/// parent-directory watch filtered to its name. Switching to the direct watch
/// keeps unrelated directory events out of the watcher.
pub(crate) struct FileWatch {
    fd: RawFd,
    wd: RawFd,
    target: PathBuf,
    name: Vec<u8>,
    on_file: bool,
}

impl FileWatch {
    /// Watch `target`; returns None when inotify is unavailable so callers
    /// keep their bounded polling fallback.
    pub(crate) fn new(target: &Path) -> Option<Self> {
        let name = target.file_name()?.as_bytes().to_vec();
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return None;
        }
        let mut watch = Self {
            fd,
            wd: -1,
            target: target.to_path_buf(),
            name,
            on_file: false,
        };
        if !watch.try_watch_file() && !watch.try_watch_parent() {
            return None;
        }
        Some(watch)
    }

    /// Wait until the watched path changes or `deadline` passes.
    /// Returns false on timeout or a poll/read failure.
    pub(crate) fn wait_until(&mut self, deadline: Instant) -> bool {
        loop {
            if self.drain_matching() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let timeout = deadline
                .saturating_duration_since(now)
                .as_millis()
                .min(i32::MAX as u128) as libc::c_int;
            let mut pollfd = libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut pollfd, 1, timeout) };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return false;
            }
            if ready == 0 {
                return false;
            }
        }
    }

    /// Block until the watched path changes; returns false on a poll/read failure.
    pub(crate) fn wait_next(&mut self) -> bool {
        loop {
            if self.drain_matching() {
                return true;
            }
            let mut pollfd = libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut pollfd, 1, -1) };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return false;
            }
            if ready == 0 {
                return false;
            }
        }
    }

    fn try_watch_file(&mut self) -> bool {
        let Ok(path) = CString::new(self.target.as_os_str().as_bytes()) else {
            return false;
        };
        let watch = unsafe { libc::inotify_add_watch(self.fd, path.as_ptr(), FILE_MASK) };
        if watch < 0 {
            return false;
        }
        self.remove_watch();
        self.wd = watch;
        self.on_file = true;
        true
    }

    fn try_watch_parent(&mut self) -> bool {
        let directory = match self.target.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let Ok(directory) = CString::new(directory.as_os_str().as_bytes()) else {
            return false;
        };
        let watch = unsafe { libc::inotify_add_watch(self.fd, directory.as_ptr(), PARENT_MASK) };
        if watch < 0 {
            return false;
        }
        self.remove_watch();
        self.wd = watch;
        self.on_file = false;
        true
    }

    fn remove_watch(&mut self) {
        if self.wd >= 0 {
            unsafe { libc::inotify_rm_watch(self.fd, self.wd) };
            self.wd = -1;
        }
    }

    fn rearm(&mut self) {
        if !self.try_watch_file() && !self.try_watch_parent() {
            self.remove_watch();
        }
    }

    fn drain_matching(&mut self) -> bool {
        let mut matched = false;
        let mut rearm = false;
        let mut switch_to_file = false;
        let mut buffer = [0u8; 4096];
        loop {
            let read = unsafe { libc::read(self.fd, buffer.as_mut_ptr().cast(), buffer.len()) };
            if read <= 0 {
                if read < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                }
                break;
            }
            let read = read as usize;
            let mut offset = 0usize;
            let header = std::mem::size_of::<libc::inotify_event>();
            while offset + header <= read {
                // SAFETY: the buffer holds one or more kernel-emitted inotify
                // records; `read_unaligned` accepts the byte-buffer alignment.
                let event = unsafe {
                    std::ptr::read_unaligned(
                        buffer[offset..].as_ptr().cast::<libc::inotify_event>(),
                    )
                };
                let name_start = offset + header;
                let name_end = name_start.saturating_add(event.len as usize).min(read);
                if event.mask & libc::IN_Q_OVERFLOW != 0 {
                    matched = true;
                    rearm = true;
                } else if event.wd != self.wd {
                    offset = offset.saturating_add(header.saturating_add(event.len as usize));
                    continue;
                } else if self.on_file {
                    if event.mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED)
                        != 0
                    {
                        matched = true;
                        rearm = true;
                    } else if event.mask & FILE_MASK != 0 {
                        matched = true;
                    }
                } else if event.len > 0 {
                    let raw = &buffer[name_start..name_end];
                    let name = raw.split(|byte| *byte == 0).next().unwrap_or(&[]);
                    if name == self.name.as_slice()
                        && event.mask
                            & (libc::IN_CREATE
                                | libc::IN_MODIFY
                                | libc::IN_CLOSE_WRITE
                                | libc::IN_MOVED_TO
                                | libc::IN_ATTRIB
                                | libc::IN_DELETE
                                | libc::IN_MOVED_FROM)
                            != 0
                    {
                        matched = true;
                        switch_to_file = true;
                    }
                }
                let step = header.saturating_add(event.len as usize);
                if step == 0 {
                    break;
                }
                offset = offset.saturating_add(step);
            }
        }
        if rearm {
            self.rearm();
        }
        if switch_to_file {
            let _ = self.try_watch_file();
        }
        matched
    }
}

impl Drop for FileWatch {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn wait_wakes_only_for_the_watched_name() {
        let directory = tempfile::tempdir().unwrap();
        let gate = directory.path().join("gate.json");
        let mut watch = FileWatch::new(&gate).expect("inotify available in test environment");
        std::fs::write(directory.path().join("other.json"), "unrelated").unwrap();
        assert!(!watch.wait_until(Instant::now() + Duration::from_millis(50)));
        let publisher = std::thread::spawn({
            let gate = gate.clone();
            move || {
                std::thread::sleep(Duration::from_millis(50));
                std::fs::write(&gate, "{}").unwrap();
            }
        });
        assert!(watch.wait_until(Instant::now() + Duration::from_secs(2)));
        publisher.join().unwrap();
    }

    #[test]
    fn file_watch_survives_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let gate = directory.path().join("gate.json");
        std::fs::write(&gate, "{}").unwrap();
        let mut watch = FileWatch::new(&gate).expect("inotify available in test environment");
        assert!(watch.on_file);
        let replacement = directory.path().join("gate.tmp");
        std::fs::write(&replacement, "{\"defaultAction\":\"deny\"}").unwrap();
        std::fs::rename(&replacement, &gate).unwrap();
        assert!(watch.wait_until(Instant::now() + Duration::from_secs(2)));
        assert!(watch.on_file);
    }
}
