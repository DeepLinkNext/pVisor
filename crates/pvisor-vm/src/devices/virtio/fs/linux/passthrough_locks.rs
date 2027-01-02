//! Host-backed locks for live shares. Never park the request queue in a
//! blocking host syscall: the unlock may be on that same queue.
use super::*;

fn flock(file: &File, operation: i32) -> io::Result<()> {
    // SAFETY: the borrowed descriptor stays live for the call.
    if unsafe { libc::flock(file.as_raw_fd(), operation | libc::LOCK_NB) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl PassthroughFs {
    pub(super) fn shared_mount(&self) -> bool {
        !self.cfg.no_flush && !self.cfg.writeback && self.cfg.entry_timeout.is_zero()
    }

    // SQLite keeps the WAL index mapped between transactions. POSIX locks
    // serialize writers, but cannot invalidate another guest's mapped pages.
    // Pin a separate host description until the last local mapping closes.
    pub(super) fn wal_lease(&self, inode: Inode) -> io::Result<Option<Arc<File>>> {
        let data = self
            .inodes
            .read()
            .unwrap()
            .get(&inode)
            .cloned()
            .ok_or_else(ebadf)?;
        let Some(index) = data.wal_index.get() else {
            return Ok(None);
        };
        let mut weak = index.lock().unwrap();
        if let Some(pin) = weak.upgrade() {
            return Ok(Some(pin));
        }
        let pin = Arc::new(self.open_inode(inode, libc::O_RDONLY | libc::O_NONBLOCK)?);
        if let Err(error) = flock(&pin, libc::LOCK_EX) {
            drop(weak);
            // Retries must not flood container logs or expose host paths.
            if error.kind() == io::ErrorKind::WouldBlock
                && !self.wal_conflict_reported.swap(true, Ordering::Relaxed)
            {
                use std::io::Write;
                let _ = writeln!(
                    io::stderr(),
                    "pvisor: PVFS_WAL_CONFLICT: another holder locked a shared -shm file. \
                     SQLite WAL mappings are not coherent across VMs. Close the original \
                     connections before retrying or use a database service. Do not delete the index."
                );
            }
            return Err(error);
        }
        *weak = Arc::downgrade(&pin);
        Ok(Some(pin))
    }

    pub(super) fn apply_lock(
        &self,
        inode: Inode,
        request: fuse::LkIn,
        query: bool,
    ) -> io::Result<Option<fuse::LkOut>> {
        let lease = self.lease_handle(inode, request.fh)?;
        let file = lease.0.file.read().unwrap();
        if !self.shared_mount() || !file.metadata()?.is_file() {
            return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP));
        }
        let lk = request.lk;
        let kind = lk.type_ as i32;
        if request.lk_flags == fuse::LK_FLOCK && !query {
            // The WAL lease already holds an exclusive flock on another
            // description. A blocking guest flock would wait for itself.
            if lease.0.wal_lease.is_some() {
                return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP));
            }
            let op = match kind {
                libc::F_RDLCK => libc::LOCK_SH,
                libc::F_WRLCK => libc::LOCK_EX,
                libc::F_UNLCK => libc::LOCK_UN,
                _ => return Err(einval()),
            };
            flock(&file, op)?;
            lease
                .0
                .flocked
                .store(op != libc::LOCK_UN, Ordering::Relaxed);
            return Ok(None);
        }
        if request.lk_flags != 0
            || !matches!(kind, libc::F_RDLCK | libc::F_WRLCK | libc::F_UNLCK)
            || lk.start > lk.end
            || lk.end > i64::MAX as u64
        {
            return Err(einval());
        }
        let mut lock = libc::flock {
            l_type: kind as _,
            l_whence: libc::SEEK_SET as _,
            l_start: lk.start as _,
            l_len: if lk.end == i64::MAX as u64 {
                0
            } else {
                (lk.end - lk.start + 1) as _
            },
            l_pid: 0,
        };
        // SAFETY: file remains live throughout F_GETFL.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        let mode = flags & libc::O_ACCMODE;
        if !query
            && matches!(
                (kind, mode),
                (libc::F_RDLCK, libc::O_WRONLY) | (libc::F_WRLCK, libc::O_RDONLY)
            )
        {
            return Err(ebadf());
        }
        let mut owners = self.lock_owners.lock().unwrap();
        let key = (inode, request.owner);
        if !query && kind == libc::F_UNLCK && lk.start == 0 && lock.l_len == 0 {
            owners.remove(&key);
            return Ok(None);
        }
        let mut fresh = None;
        let owner = if let Some(owner) = owners.get(&key) {
            owner
        } else if query {
            &*file
        } else if kind == libc::F_UNLCK {
            return Ok(None);
        } else {
            // dup would share ownership with other guest processes after fork.
            // One owner can convert locks through differently opened handles.
            // Check each handle above, but keep a single OFD for all ranges.
            fresh.insert(self.open_inode(inode, libc::O_RDWR).or_else(|error| {
                if mode != libc::O_RDWR
                    && matches!(
                        error.raw_os_error(),
                        Some(libc::EACCES | libc::EROFS | libc::EPERM)
                    )
                {
                    self.open_inode(inode, mode)
                } else {
                    Err(error)
                }
            })?)
        };
        let cmd = if query {
            libc::F_OFD_GETLK
        } else {
            libc::F_OFD_SETLK
        };
        // SAFETY: lock is initialized with a validated range; OFD requires pid zero.
        if unsafe { libc::fcntl(owner.as_raw_fd(), cmd, &mut lock) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if let Some(owner) = fresh {
            owners.insert(key, owner);
        }
        Ok(query.then(|| fuse::LkOut {
            lk: fuse::FileLock {
                start: lock.l_start as u64,
                end: if lock.l_len == 0 {
                    i64::MAX as u64
                } else {
                    lock.l_start as u64 + lock.l_len as u64 - 1
                },
                type_: lock.l_type as u32,
                // Host and other guest PIDs are not local process identifiers.
                pid: 0,
            },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::super::filesystem::root_context;
    use super::*;

    fn mount(root: &Path) -> PassthroughFs {
        let fs = PassthroughFs::new(
            Config {
                root_dir: root.to_str().unwrap().into(),
                entry_timeout: Duration::ZERO,
                ..Default::default()
            },
            Arc::new(InodeAllocator::new()),
        )
        .unwrap();
        let locks = FsOptions::POSIX_LOCKS | FsOptions::FLOCK_LOCKS;
        assert!(fs.init(locks).unwrap().contains(locks));
        fs
    }

    fn open(fs: &PassthroughFs, name: &CStr) -> (Inode, Handle) {
        let inode = fs
            .lookup(root_context(), fuse::ROOT_ID, name)
            .unwrap()
            .inode;
        let handle = fs
            .do_open(inode, false, libc::O_RDWR as u32)
            .unwrap()
            .0
            .unwrap();
        (inode, handle)
    }

    fn request(fh: Handle, owner: u64) -> fuse::LkIn {
        fuse::LkIn {
            fh,
            owner,
            lk: fuse::FileLock {
                start: 10,
                end: 19,
                type_: libc::F_WRLCK as u32,
                pid: 0,
            },
            ..Default::default()
        }
    }

    #[test]
    fn owner_can_upgrade_through_another_handle() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a"), []).unwrap();
        let fs = mount(root.path());
        let (inode, rw) = open(&fs, c"a");
        let ro = fs
            .do_open(inode, false, libc::O_RDONLY as u32)
            .unwrap()
            .0
            .unwrap();
        let mut read = request(ro, 42);
        read.lk.type_ = libc::F_RDLCK as u32;
        fs.apply_lock(inode, read, false).unwrap();
        assert_eq!(
            fs.apply_lock(inode, request(ro, 42), false)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EBADF)
        );
        fs.apply_lock(inode, request(rw, 42), false).unwrap();
    }

    #[test]
    fn range_locks_follow_the_host_inode_and_close_owner() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a"), []).unwrap();
        std::fs::hard_link(root.path().join("a"), root.path().join("b")).unwrap();
        let a = mount(root.path());
        let b = mount(root.path());
        let (i, h) = open(&a, c"a");
        let (j, k) = open(&b, c"b");
        let first = request(h, 42);
        a.apply_lock(i, first, false).unwrap();
        assert!(a.apply_lock(i, request(h, 43), false).is_err());
        let mut other = request(k, 42);
        let conflict = b.apply_lock(j, other, true).unwrap().unwrap().lk;
        assert_eq!(
            (conflict.start, conflict.end, conflict.type_),
            (10, 19, first.lk.type_)
        );
        assert_eq!(
            b.apply_lock(j, other, false).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        other.lk.start = 20;
        other.lk.end = i64::MAX as u64;
        b.apply_lock(j, other, false).unwrap();
        a.flush(root_context(), i, h, 43).unwrap();
        assert!(b.apply_lock(j, request(k, 42), false).is_err());
        a.flush(root_context(), i, h, 42).unwrap();
        b.apply_lock(j, request(k, 42), false).unwrap();
        b.destroy();
        a.apply_lock(i, first, false).unwrap();
    }

    #[test]
    fn shared_record_locks_and_flock_have_separate_lifetimes() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("lock"), []).unwrap();
        let a = mount(root.path());
        let b = mount(root.path());
        let (i, h) = open(&a, c"lock");
        let (j, k) = open(&b, c"lock");
        let mut shared = request(h, 1);
        shared.lk.type_ = libc::F_RDLCK as u32;
        a.apply_lock(i, shared, false).unwrap();
        shared.fh = k;
        b.apply_lock(j, shared, false).unwrap();
        let mut exclusive = request(h, 1);
        exclusive.lk_flags = fuse::LK_FLOCK;
        a.apply_lock(i, exclusive, false).unwrap();
        a.flush(root_context(), i, h, 1).unwrap();
        exclusive.fh = k;
        assert_eq!(
            b.apply_lock(j, exclusive, false).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        a.do_release(i, h).unwrap();
        b.apply_lock(j, exclusive, false).unwrap();
    }

    #[test]
    fn wal_index_reopens_locally_but_cannot_be_truncated_by_another_mount() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bank-shm");
        std::fs::write(&path, b"mapped").unwrap();
        let a = mount(root.path());
        let b = mount(root.path());
        let (i, h) = open(&a, c"bank-shm");
        let (_, second) = open(&a, c"bank-shm");
        a.do_release(i, h).unwrap();
        let j = b
            .lookup(root_context(), fuse::ROOT_ID, c"bank-shm")
            .unwrap()
            .inode;
        let flags = (libc::O_RDWR | libc::O_TRUNC) as u32;
        assert_eq!(
            b.do_open(j, false, flags).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(b.wal_conflict_reported.load(Ordering::Relaxed));
        assert!(!a.wal_conflict_reported.load(Ordering::Relaxed));
        assert_eq!(std::fs::read(&path).unwrap(), b"mapped");
        a.do_release(i, second).unwrap();
        b.do_open(j, false, flags).unwrap();
        assert_eq!(std::fs::metadata(path).unwrap().len(), 0);
    }
}
