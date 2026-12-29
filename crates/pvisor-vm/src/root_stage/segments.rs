//! Keep the verified fork checkpoint and persist only private WAL deltas.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    sync::{atomic::Ordering, Mutex},
    time::Instant,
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
    lock: Option<File>,
    budget: Budget,
    segment: u64,
    segment_bytes: usize,
    trace: bool,
    closed: bool,
    failed: bool,
}

#[path = "quota.rs"]
mod quota;
use quota::{Budget, Limits};

enum Mode<'a> {
    Retained,
    Temporary,
    Partial(&'a File),
}

impl RootStage {
    pub(super) fn configure_segments(&self, window: &File) -> io::Result<()> {
        self.open_marked_branch(
            std::env::var_os("PVISOR_EXPERIMENTAL_FORK_REDO_DIR").map(PathBuf::from),
            window,
        )
    }

    fn open_marked_branch(&self, store: Option<PathBuf>, window: &File) -> io::Result<()> {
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
            || store.starts_with(dir)
            || dir.starts_with(&store)
        {
            return Err(invalid("expected a marked Linux x86-64 private WAL child"));
        }
        let bytes = fs::read(marker)?;
        let (path, mode) = if let Some(path) = bytes.strip_prefix(b"partial-v1\0") {
            (path, Mode::Partial(window))
        } else if let Some(path) = bytes.strip_prefix(b"live-v1\0") {
            (path, Mode::Temporary)
        } else {
            (bytes.as_slice(), Mode::Retained)
        };
        if path != store.as_os_str().as_bytes() {
            return Err(invalid("fork redo marker mismatch"));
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
        let limits = Limits::parse(
            std::env::var_os("PVISOR_FORK_REDO_BRANCH_GIB").as_deref(),
            std::env::var_os("PVISOR_FORK_REDO_STORE_GIB").as_deref(),
        )?;
        self.open_segments(&store, name, SEGMENT, limits, mode)
    }

    fn open_segments(
        &self,
        store: &Path,
        name: &str,
        segment_bytes: usize,
        limits: Limits,
        mode: Mode<'_>,
    ) -> io::Result<()> {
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
        let archive = store.join(format!("branch-{name}"));
        if archive.try_exists()? {
            return Err(invalid("existing fork WAL archive"));
        }
        let retain = matches!(mode, Mode::Retained);
        let budget = Budget::open(store, limits, retain)?;
        let (file, lock, view, chain) = if retain {
            let temp = tempfile::Builder::new()
                .permissions(Permissions::from_mode(0o700))
                .prefix(".new-")
                .tempdir_in(store)?;
            let dir = temp.path();
            let (checkpoint, view) = base.pin_archive(dir)?;
            let header = Manifest {
                format: 3,
                branch_bytes: Some(limits.branch),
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
            fs::rename(dir, &archive)?;
            let _ = temp.keep();
            sync(store)?;
            (file, Some(lock), view, Sha256::digest(data).into())
        } else {
            // ReadIndex holds old descriptors across rotations. The last close
            // removes each segment, including on abnormal process exit.
            (
                tempfile::tempfile_in(store)?,
                None,
                base.live_view(),
                [0; 32],
            )
        };
        let live = if let Mode::Partial(window) = mode {
            enable_live_lower(window)?;
            Some(LowerStats::default())
        } else {
            None
        };
        let log = Journal {
            live,
            dir: archive.clone(),
            file,
            view,
            physical: 0,
            end: base.end(),
            chain,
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
                index: ReadIndex::new(base.end() as u64),
                state: Mutex::new(state),
            })
            .map_err(|_| invalid("duplicate fork WAL branch"))?;
        log::info!(
            "fork redo {}={} base={}",
            if retain { "archive" } else { "live" },
            archive.display(),
            base.end()
        );
        Ok(())
    }
}

// The captured parent has already been verified. Only the private restored
// window is changed, before vCPUs can run. Never overwrite a root mask.
fn enable_live_lower(window: &File) -> io::Result<()> {
    let mut len = [0; 8];
    window.read_exact_at(&mut len, model::ROOT_MASK_OFFSET as u64)?;
    if u64::from_le_bytes(len) > (model::LIVE_LOWER_OFFSET - model::ROOT_MASK_OFFSET - 8) as u64 {
        return Err(invalid("root mask overlaps live lower capability"));
    }
    let mut field = [0; 16];
    field[..8].copy_from_slice(&8u64.to_le_bytes());
    field[8..].copy_from_slice(model::LIVE_LOWER_MAGIC);
    window.write_all_at(&field, model::LIVE_LOWER_OFFSET as u64)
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
    #[serde(default)]
    branch_bytes: Option<u64>,
    abi: u64,
    epoch: String,
    ids: (u64, u64),
    through: usize,
    checkpoint: [u8; 32],
}

#[derive(Default)]
struct LowerStats {
    count: u64,
    bytes: u64,
}

struct Journal {
    live: Option<LowerStats>,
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

#[derive(Default)]
struct Timing {
    budget: Duration,
    write: Duration,
    validate: Duration,
    sync: Duration,
    publish: Duration,
}

fn measure<T>(trace: bool, elapsed: &mut Duration, op: impl FnOnce() -> T) -> T {
    let start = trace.then(Instant::now);
    let result = op();
    if let Some(t) = start {
        *elapsed += t.elapsed();
    }
    result
}

impl Journal {
    // Format 3 puts the receipt inside the checksummed, page-isolated record.
    fn append_record(
        &mut self,
        end: usize,
        segment: u64,
        trace: bool,
        timing: &mut Timing,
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
        let mut write = |bytes: &[u8], offset: usize| {
            measure(trace, &mut timing.write, || {
                self.file.write_all_at(bytes, offset as u64)
            })
        };
        write(&header, self.physical)?;
        let mut next = self.physical + header.len();
        let mut block = Vec::with_capacity(256 << 10);
        let view = &mut self.view;
        let live = &mut self.live;
        read_frames(&mut offset, end, read, |frame, _| {
            measure(trace, &mut timing.validate, || -> io::Result<()> {
                replay_prefix(view, frame, &mut 0)
                    .map_err(|e| invalid(format!("redo validation: {e:?}")))?;
                for record in view.drain_records() {
                    if let Operation::BindLower { size, .. } = record.operation() {
                        let stats = live
                            .as_mut()
                            .ok_or_else(|| invalid("unexpected lower binding"))?;
                        stats.count += 1;
                        stats.bytes = stats.bytes.saturating_add(*size);
                    }
                }
                digest.update(frame);
                Ok(())
            })?;
            block.extend_from_slice(frame);
            if block.len() >= 256 << 10 {
                write(&block, next)?;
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
        write(&block, next)?;
        measure(trace, &mut timing.sync, || sync_record(&self.file))?;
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

    fn append(
        &mut self,
        window: &File,
        end: usize,
        index: &ReadIndex,
        timing: &mut Timing,
    ) -> io::Result<()> {
        let start = self.log.end;
        let size = (end - start + HEADER + RECEIPT).next_multiple_of(PAGE as usize);
        measure(self.trace, &mut timing.budget, || {
            self.budget.charge(size as u64)
        })?;
        if self.log.physical != 0 && self.log.physical + size > self.segment_bytes {
            let next = self.segment + 1;
            self.log.file = if self.lock.is_some() {
                new_segment(&self.log.dir, next)?
            } else {
                tempfile::tempfile_in(&self.budget.store)?
            };
            self.log.physical = 0;
            self.segment = next;
        }
        let begin = (self.log.physical + HEADER) as u64;
        index.prepare(&self.log.file, self.segment)?;
        self.log
            .append_record(end, self.segment, self.trace, timing, |buf, off| {
                read_staged_wal(window, 0, off as u64, buf)
            })?;
        measure(self.trace, &mut timing.publish, || {
            index.publish(window, start as u64, end as u64, self.segment, begin)
        })?;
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
        let t = w.trace.then(Instant::now);
        let kind = if w.lock.is_some() { "archive" } else { "live" };
        let mut timing = Timing::default();
        if let Err(e) = w.append(window, end, &self.index, &mut timing) {
            w.failed = true;
            log::error!(
                "fork redo {kind}={} failed range={start}..{end} charged={} limit={} error={e}",
                w.log.dir.display(),
                w.budget.charged,
                w.budget.limit
            );
            return Err(e);
        }
        root.synced.store(end as u64, Ordering::Release);
        if let Some(t) = t {
            if let Some(stats) = &w.log.live {
                let _ = writeln!(
                    io::stderr().lock(),
                    "fork partial confirmed={end} binds={} lower_bytes={}",
                    stats.count,
                    stats.bytes
                );
            }
            // Diagnostics are separate from the archive and have no durability guarantee.
            let _ = writeln!(
                io::stderr().lock(),
                "fork redo {kind}={} confirmed={end} segment={} bytes={} budget_us={} write_us={} validate_us={} sync_us={} publish_us={} total_us={}",
                w.log.dir.display(), w.segment, end-start, timing.budget.as_micros(),
                timing.write.as_micros(), timing.validate.as_micros(), timing.sync.as_micros(),
                timing.publish.as_micros(), t.elapsed().as_micros()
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
            if let Some(Err(err)) = w.lock.take().map(|lock| lock.unlock()) {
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
