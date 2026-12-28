//! Keep the verified fork checkpoint and persist only private WAL deltas.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    sync::{Mutex, atomic::Ordering},
};

const SEGMENT: usize = 256 << 20;

#[path = "committed.rs"]
mod committed;
use committed::ReadIndex;

#[cfg(test)]
thread_local! {
    static DATA_SYNCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static INJECT_SYNC_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn sync_record(file: &File) -> io::Result<()> {
    #[cfg(test)]
    {
        DATA_SYNCS.set(DATA_SYNCS.get() + 1);
        if INJECT_SYNC_FAILURE.replace(false) {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
    }
    file.sync_data()
}

const PAGE: u64 = 4096;
const BRANCH_BYTES: u64 = 4 << 30;
const STORE_BYTES: u64 = 64 << 30;
const RESERVATION: u64 = 8 << 20;
const HEADER: usize = 16;
const RECEIPT: usize = 48;

pub(super) struct Branch {
    index: ReadIndex,
    state: Mutex<State>,
}

struct State {
    log: Journal,
    lock: File,
    budget: Budget,
    segment: u64,
    segment_bytes: usize,
    trace: bool,
    closed: bool,
    failed: bool,
}

struct Budget {
    store: PathBuf,
    charged: u64,
    reserved: u64,
    limit: u64,
    group: u64,
}

fn full() -> io::Error {
    io::Error::from_raw_os_error(libc::ENOSPC)
}

impl Budget {
    // A sparse ledger counts reserved pages, including retained and failed
    // branches. No interprocess lock on commits within an existing reservation.
    fn charge(&mut self, bytes: u64) -> io::Result<()> {
        let total = self
            .charged
            .checked_add(bytes)
            .filter(|v| *v <= self.limit)
            .ok_or_else(full)?;
        if total > self.reserved {
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(self.store.join("reserved-pages"))?;
            f.lock()?;
            let m = f.metadata()?;
            if !m.is_file() || m.nlink() != 1 {
                return Err(invalid("invalid fork WAL reservation ledger"));
            }
            let left = (self.group / PAGE).saturating_sub(m.len()) * PAGE;
            let amount = (total - self.reserved)
                .next_multiple_of(RESERVATION)
                .min(self.limit - self.reserved)
                .min(left);
            if amount < total - self.reserved {
                return Err(full());
            }
            f.set_len(m.len() + amount / PAGE)?;
            f.sync_all()?;
            sync(&self.store)?;
            self.reserved += amount;
        }
        self.charged = total;
        Ok(())
    }
}

impl RootStage {
    pub(super) fn configure_segments(&self) -> io::Result<()> {
        self.open_marked_branch(
            std::env::var_os("PVISOR_EXPERIMENTAL_FORK_REDO_DIR").map(PathBuf::from),
        )
    }

    fn open_marked_branch(&self, store: Option<PathBuf>) -> io::Result<()> {
        let dir = self
            .target
            .parent()
            .ok_or_else(|| invalid("missing instance"))?;
        let marker = dir.join("fork-redo");
        let Some(store) = store else {
            return match marker.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
                Ok(_) => Err(invalid("missing redo store for marked child")),
            };
        };
        if !cfg!(all(target_os = "linux", target_arch = "x86_64"))
            || !self.tree_sync
            || self.handoff_enabled()
            || self.target != dir.join("upper")
            || self.template.fork_root.as_ref() != Some(&dir.join("work/branch-wal"))
            || !dir.join("fork.json").symlink_metadata()?.is_file()
            || !marker.symlink_metadata()?.is_file()
            || fs::read(&marker)? != store.as_os_str().as_bytes()
            || store.starts_with(dir)
            || dir.starts_with(&store)
        {
            return Err(invalid("expected a marked Linux x86-64 private WAL child"));
        }
        #[cfg(target_os = "linux")]
        if nix::sys::statfs::statfs(&store)?.filesystem_type().0 as u64
            != libc::EXT4_SUPER_MAGIC as u64
        {
            return Err(invalid("fork WAL requires ext4"));
        }
        let name = dir
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| invalid("fork WAL child ID"))?;
        self.open_segments(&store, name, SEGMENT)
    }

    fn open_segments(&self, store: &Path, name: &str, segment_bytes: usize) -> io::Result<()> {
        private_dir(store)?;
        if self.segmented.get().is_some() {
            return Err(invalid("duplicate publication mode"));
        }
        let base = self
            .template
            .checkpoint
            .get()
            .ok_or_else(|| invalid("no fork WAL base"))?;
        if self.synced() != base.end() as u64 {
            return Err(invalid("fork WAL base cursor mismatch"));
        }
        let temp = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .prefix(".new-")
            .tempdir_in(store)?;
        let dir = temp.path();
        let (checkpoint, view) = base.pin_archive(dir)?;
        let header = Manifest {
            format: 3,
            abi: wal_abi_version(),
            epoch: format!("branch-{name}"),
            ids: self.session_ids(),
            through: base.end(),
            checkpoint,
        };
        let data = serde_json::to_vec(&header)?;
        let mut current = create(&dir.join("CURRENT"))?;
        current.write_all(&data)?;
        current.sync_all()?;
        let lock = create(&dir.join("LOCK"))?;
        lock.try_lock().map_err(io::Error::from)?;
        lock.sync_all()?;
        let file = new_segment(dir, 0)?;
        let archive = store.join(&header.epoch);
        if archive.try_exists()? {
            return Err(invalid("existing fork WAL archive"));
        }
        fs::rename(dir, &archive)?;
        let _ = temp.keep();
        sync(store)?;
        let log = Journal {
            dir: archive.clone(),
            file,
            view,
            physical: 0,
            end: header.through,
            chain: Sha256::digest(data).into(),
        };
        let budget = Budget {
            store: store.to_owned(),
            charged: 0,
            reserved: 0,
            limit: BRANCH_BYTES,
            group: STORE_BYTES,
        };
        let state = State {
            log,
            lock,
            budget,
            segment: 0,
            segment_bytes,
            trace: std::env::var_os("PVISOR_FORK_REDO_TRACE").is_some_and(|v| v == "1"),
            closed: false,
            failed: false,
        };
        self.segmented
            .set(Branch {
                index: ReadIndex::new(header.through as u64),
                state: Mutex::new(state),
            })
            .map_err(|_| invalid("duplicate fork WAL branch"))?;
        log::info!(
            "fork redo archive={} base={}",
            archive.display(),
            header.through
        );
        Ok(())
    }
}

fn private_dir(path: &Path) -> io::Result<()> {
    let m = path.symlink_metadata()?;
    // SAFETY: geteuid has no preconditions.
    if !path.is_absolute()
        || !m.is_dir()
        || m.mode() & 0o077 != 0
        || m.uid() != unsafe { libc::geteuid() }
        || path.canonicalize()? != path
    {
        return Err(invalid("fork WAL requires a private canonical directory"));
    }
    Ok(())
}

fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn segment_name(n: u64) -> String {
    format!("{n:016x}.redo")
}

fn new_segment(dir: &Path, n: u64) -> io::Result<File> {
    let file = create(&dir.join(segment_name(n)))?;
    file.sync_all()?;
    sync(dir)?;
    Ok(file)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Manifest {
    format: u32,
    abi: u64,
    epoch: String,
    ids: (u64, u64),
    through: usize,
    checkpoint: [u8; 32],
}

struct Journal {
    dir: PathBuf,
    file: File,
    view: Namespace,
    physical: usize,
    end: usize,
    chain: [u8; 32],
}

fn sync(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

impl Journal {
    // Format 3 puts the receipt inside the checksummed, page-isolated record.
    fn append_record(
        &mut self,
        end: usize,
        segment: u64,
        read: impl FnMut(&mut [u8], usize) -> io::Result<()>,
    ) -> io::Result<()> {
        let start = self.end;
        let len = (end - start) as u64;
        let mut digest = Sha256::new();
        digest.update(self.chain);
        let mut header = [0; HEADER];
        header[..8].copy_from_slice(&len.to_le_bytes());
        header[8..].copy_from_slice(&(!len).to_le_bytes());
        digest.update(header);
        let mut offset = start;
        self.file.write_all_at(&header, self.physical as u64)?;
        let mut next = self.physical + header.len();
        let mut block = Vec::with_capacity(256 << 10);
        let file = &self.file;
        let view = &mut self.view;
        read_frames(&mut offset, end, read, |frame, _| {
            replay_prefix(view, frame, &mut 0)
                .map_err(|e| invalid(format!("redo validation: {e:?}")))?;
            drop(view.drain_records());
            block.extend_from_slice(frame);
            digest.update(frame);
            if block.len() >= 256 << 10 {
                file.write_all_at(&block, next as u64)?;
                next += block.len();
                block.clear();
            }
            Ok(())
        })?;
        for field in [segment, end as u64] {
            digest.update(field.to_le_bytes());
            block.extend_from_slice(&field.to_le_bytes());
        }
        let hash: [u8; 32] = digest.finalize().into();
        block.extend_from_slice(&hash);
        file.write_all_at(&block, next as u64)?;
        sync_record(file)?;
        self.physical = (next + block.len()).next_multiple_of(PAGE as usize);
        self.chain = hash;
        self.end = end;
        Ok(())
    }
}

impl State {
    fn check(&self) -> io::Result<()> {
        if self.closed || self.failed {
            return Err(io::Error::other("fork WAL archive sealed or failed"));
        }
        Ok(())
    }

    fn append(&mut self, window: &File, end: usize, index: &ReadIndex) -> io::Result<()> {
        let start = self.log.end;
        let size = (end - start + HEADER + RECEIPT).next_multiple_of(PAGE as usize);
        self.budget.charge(size as u64)?;
        if self.log.physical != 0 && self.log.physical + size > self.segment_bytes {
            let next = self.segment + 1;
            self.log.file = new_segment(&self.log.dir, next)?;
            self.log.physical = 0;
            self.segment = next;
        }
        let begin = (self.log.physical + HEADER) as u64;
        index.prepare(&self.log.file, self.segment)?;
        self.log.append_record(end, self.segment, |buf, off| {
            read_staged_wal(window, 0, off as u64, buf)
        })?;
        index.publish(window, start as u64, end as u64, self.segment, begin)?;
        Ok(())
    }
}

impl Branch {
    pub(super) fn commit(&self, root: &RootStage, window: &File, staged: u64) -> io::Result<()> {
        let mut w = self.state.lock().unwrap();
        w.check()?;
        let start = w.log.end;
        let end = published_end(window, start)?;
        if end as u64 > staged || end - start > WAL_MAX_BYTES as usize {
            return Err(invalid("unstaged fork WAL"));
        }
        if end == start {
            return Ok(());
        }
        if let Err(e) = w.append(window, end, &self.index) {
            w.failed = true;
            log::error!(
                "fork redo archive={} failed range={start}..{end} charged={} limit={} error={e}",
                w.log.dir.display(),
                w.budget.charged,
                w.budget.limit
            );
            return Err(e);
        }
        root.synced.store(end as u64, Ordering::Release);
        if w.trace {
            // Diagnostics are separate from the archive and have no durability guarantee.
            let _ = writeln!(
                io::stderr().lock(),
                "fork redo archive={} confirmed={end} segment={}",
                w.log.dir.display(),
                w.segment
            );
        }
        Ok(())
    }

    pub(super) fn release(&self, hints: &[u8]) -> io::Result<u64> {
        let w = self.state.lock().unwrap();
        w.check()?;
        self.index.release(&release_ranges(hints, w.log.end)?);
        // Commit already punched the staged pages. Keep the archive for replay.
        Ok(0)
    }

    pub(super) fn close(&self) {
        let mut w = self.state.lock().unwrap();
        if !w.closed {
            w.closed = true;
            if let Err(err) = w.lock.unlock() {
                log::warn!("fork archive unlock failed with {err}");
            }
        }
    }
}

#[cfg(test)]
#[path = "segment_recovery.rs"]
mod recovery;

#[cfg(test)]
#[path = "segment_tests.rs"]
mod tests;
