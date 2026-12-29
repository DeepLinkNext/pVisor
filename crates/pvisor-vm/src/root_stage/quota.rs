//! Per-store history accounting, serialized only while increasing reservations.
use super::*;

const GIB: u64 = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Limits {
    pub(super) branch: u64,
    pub(super) group: u64,
}

impl Limits {
    pub(super) fn parse(branch: Option<&OsStr>, group: Option<&OsStr>) -> io::Result<Self> {
        fn bytes(value: Option<&OsStr>, default: u64, key: &str) -> io::Result<u64> {
            let Some(value) = value else {
                return Ok(default);
            };
            value
                .to_str()
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u64>().ok())
                .and_then(|n| n.checked_mul(GIB))
                .filter(|n| (GIB..=i64::MAX as u64).contains(n))
                .ok_or_else(|| invalid(format!("{key} must be a positive whole number of GiB")))
        }
        let branch = bytes(branch, BRANCH_BYTES, "PVISOR_FORK_REDO_BRANCH_GIB")?;
        let group = bytes(group, STORE_BYTES, "PVISOR_FORK_REDO_STORE_GIB")?;
        if branch > group {
            return Err(invalid("fork WAL branch limit exceeds store limit"));
        }
        Ok(Self { branch, group })
    }
}

pub(super) struct Budget {
    pub(super) store: PathBuf,
    pub(super) charged: u64,
    reserved: u64,
    lease: Option<tempfile::NamedTempFile>,
    pub(super) limit: u64,
    pub(super) group: u64,
}

pub(super) fn full() -> io::Error {
    io::Error::from_raw_os_error(libc::ENOSPC)
}

fn ledger(store: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(store.join("reserved-pages"))?;
    file.lock()?;
    let m = file.metadata()?;
    if !m.is_file() || m.nlink() != 1 {
        return Err(invalid("invalid fork WAL reservation ledger"));
    }
    Ok(file)
}

// The ledger lock serializes lease creation, inspection and growth. A dead
// owner releases its exclusive file lock even on SIGKILL. Other live leases
// remain charged until their last segment descriptor has gone away.
fn live_pages(store: &Path) -> io::Result<u64> {
    let mut pages = 0u64;
    for entry in fs::read_dir(store.join("leases-v1"))? {
        let entry = entry?;
        if !entry
            .file_name()
            .as_bytes()
            .strip_prefix(b".fork-lease-")
            .is_some_and(|s| s.len() == 24 && s.iter().all(u8::is_ascii_alphanumeric))
        {
            continue;
        }
        let path = entry.path();
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let m = file.metadata()?;
        if m.nlink() == 0 {
            continue;
        }
        // SAFETY: geteuid has no preconditions.
        if !m.is_file()
            || m.nlink() != 1
            || m.mode() & 0o077 != 0
            || m.uid() != unsafe { libc::geteuid() }
        {
            return Err(invalid("invalid fork WAL reservation lease"));
        }
        match file.try_lock() {
            Ok(()) => match fs::remove_file(path) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            },
            Err(std::fs::TryLockError::WouldBlock) => {
                pages = pages.checked_add(m.len()).ok_or_else(full)?;
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
    Ok(pages)
}

impl Budget {
    pub(super) fn open(store: &Path, limits: Limits, retain: bool) -> io::Result<Self> {
        let guard = ledger(store)?;
        if !retain && guard.metadata()?.len() != 0 {
            return Err(invalid("temporary store has retained WAL reservations"));
        }
        let policy = store.join("quota-v1");
        let expected = format!("{} {} {}", limits.branch, limits.group, u8::from(retain));
        match policy.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Under the ledger lock, publish only a fully written policy.
                let mut f = tempfile::NamedTempFile::new_in(store)?;
                f.write_all(expected.as_bytes())?;
                f.as_file().sync_all()?;
                f.persist_noclobber(&policy).map_err(|e| e.error)?;
                sync(store)?;
            }
            Ok(m) => {
                if !m.is_file()
                    || m.nlink() != 1
                    || m.len() != expected.len() as u64
                    || fs::read(&policy)? != expected.as_bytes()
                {
                    return Err(invalid(
                        "fork WAL limits or retention differ from store policy",
                    ));
                }
            }
            Err(e) => return Err(e),
        }
        let lease = if retain {
            None
        } else {
            let leases = store.join("leases-v1");
            match std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
                .create(&leases)
            {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => private_dir(&leases)?,
                Err(e) => return Err(e),
            }
            live_pages(store)?;
            let file = tempfile::Builder::new()
                .prefix(".fork-lease-")
                .rand_bytes(24)
                .tempfile_in(leases)?;
            file.as_file().try_lock().map_err(io::Error::from)?;
            Some(file)
        };
        Ok(Self {
            lease,
            store: store.to_owned(),
            charged: 0,
            reserved: 0,
            limit: limits.branch,
            group: limits.group,
        })
    }

    pub(super) fn charge(&mut self, bytes: u64) -> io::Result<()> {
        let total = self
            .charged
            .checked_add(bytes)
            .filter(|v| *v <= self.limit)
            .ok_or_else(full)?;
        if total > self.reserved {
            let f = ledger(&self.store)?;
            let pages = if self.lease.is_some() {
                live_pages(&self.store)?
            } else {
                f.metadata()?.len()
            };
            let left = (self.group / PAGE).saturating_sub(pages) * PAGE;
            let amount = (total - self.reserved)
                .next_multiple_of(RESERVATION)
                .min(self.limit - self.reserved)
                .min(left);
            if amount < total - self.reserved {
                return Err(full());
            }
            #[cfg(target_os = "linux")]
            {
                let fs = nix::sys::statfs::statfs(&self.store)?;
                if fs.blocks_available().saturating_mul(fs.block_size() as u64) < amount {
                    return Err(full());
                }
            }
            if let Some(file) = &self.lease {
                file.as_file().set_len((self.reserved + amount) / PAGE)?;
            } else {
                f.set_len(pages + amount / PAGE)?;
                f.sync_all()?;
                sync(&self.store)?;
            }
            self.reserved += amount;
        }
        self.charged = total;
        Ok(())
    }
}
