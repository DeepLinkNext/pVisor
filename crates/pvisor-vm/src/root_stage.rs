//! Commit guest WAL batches to replaceable uppers or opt-in fork archives.
#[allow(dead_code)]
#[path = "../../../guest/kernel/kernel/core/src/fs/fs_impls/virtiofs/wal_namespace.rs"]
mod model;
include!("root_stage/replay.rs");
#[path = "root_stage/barrier.rs"]
mod barrier;
#[path = "root_stage/batch.rs"]
mod batch;
use barrier::Barrier;
#[path = "root_stage/segments.rs"]
mod segments;
#[path = "root_stage/workspace.rs"]
mod workspace;
#[path = "root_stage/tree_sync.rs"]
mod tree_sync;
use batch::{Replica, Versions};
use std::{
    os::fd::AsRawFd,
    sync::{mpsc, Arc},
    thread,
    time::Duration,
};

use crate::vmm::ram::{WAL_HEADER_SIZE, WAL_MAPPED_PAYLOAD, WAL_WINDOW_SIZE};

pub(crate) use model::WAL_RELEASE;
pub(crate) use model::handoff::{INSTALL as WAL_HANDOFF, READ as WAL_CHECKPOINT_READ};
pub(crate) const WAL_MAX_BYTES: u64 = model::ROOT_WAL_MAX_BYTES as u64;
const REFRESH_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn wal_abi_version() -> u64 {
    include_str!("../../../guest/kernel/kernel/core/src/fs/fs_impls/virtiofs/wal_abi_version")
        .trim()
        .parse()
        .expect("invalid root WAL ABI version")
}

pub(crate) fn wal_spool_offset(offset: u64) -> u64 {
    debug_assert!(offset >= WAL_MAPPED_PAYLOAD as u64);
    WAL_WINDOW_SIZE as u64 + (offset - WAL_MAPPED_PAYLOAD as u64)
}

fn read_staged_wal(file: &File, base: u64, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
    let mapped = (WAL_MAPPED_PAYLOAD as u64)
        .saturating_sub(offset)
        .min(bytes.len() as u64) as usize;
    let (prefix, tail) = bytes.split_at_mut(mapped);
    if !prefix.is_empty() {
        file.read_exact_at(prefix, base + WAL_HEADER_SIZE as u64 + offset)?;
    }
    if !tail.is_empty() {
        file.read_exact_at(tail, base + wal_spool_offset(offset + mapped as u64))?;
    }
    Ok(())
}

#[derive(Default)]
struct Publication {
    pending: Option<Barrier>,
    end: usize,
    mapped: Arc<Vec<u8>>,
    active: Option<Replica>,
    ready: Option<Replica>,
    recovery: Option<Replica>,
    refresh: Option<mpsc::Receiver<io::Result<Replica>>>,
}

fn spawn_refresh(
    refresh: impl FnOnce() -> io::Result<Replica> + Send + 'static,
) -> io::Result<mpsc::Receiver<io::Result<Replica>>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("root-wal-refresh".into())
        .spawn(move || {
            // Release the mapped prefix before the next publisher calls Arc::make_mut.
            let result = refresh();
            let _ = sender.send(result);
        })?;
    Ok(receiver)
}

impl Publication {
    fn wait_for_spare_blocking(&mut self) -> io::Result<Option<Replica>> {
        if let Some(spare) = self.ready.take() {
            return Ok(Some(spare));
        }
        let Some(receiver) = &self.refresh else {
            return Ok(None);
        };
        let spare = match receiver.recv() {
            Ok(Ok(spare)) => Some(spare),
            Ok(Err(err)) => {
                log::warn!("root WAL refresh failed: {err}");
                None
            }
            Err(mpsc::RecvError) => {
                log::warn!("root WAL refresh thread panicked");
                None
            }
        };
        self.refresh = None;
        Ok(spare)
    }

    fn wait_for_spare(&mut self, timeout: Duration) -> io::Result<Option<Replica>> {
        if let Some(spare) = self.ready.take() {
            return Ok(Some(spare));
        }
        let Some(receiver) = &self.refresh else {
            return Ok(None);
        };
        let spare = match receiver.recv_timeout(timeout) {
            Ok(Ok(spare)) => Some(spare),
            Ok(Err(err)) => {
                log::warn!("root WAL refresh failed: {err}");
                None
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                log::warn!("root WAL refresh thread panicked");
                None
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT));
            }
        };
        self.refresh = None;
        Ok(spare)
    }
}

struct ReplicaTemplate {
    fork_root: Option<PathBuf>,
    history: std::sync::RwLock<Option<fork::History>>,
    checkpoint: std::sync::OnceLock<batch::Checkpoint>,
    replay_bytes: std::sync::atomic::AtomicUsize,
    scratch: tempfile::TempDir,
    mask: Option<String>,
    baseline: u64,
    generation: u64,
}

pub(crate) struct RootStage {
    workspace: Option<std::sync::Mutex<workspace::Workspace>>,
    handoff: Option<batch::handoff::Index>,
    tree_sync: bool,
    segmented: std::sync::OnceLock<segments::Branch>,
    image_digest: Option<[u8; 32]>,
    template: Arc<ReplicaTemplate>,
    target: PathBuf,
    // WAL_APPEND checks credit while SYNCFS publishes a tree or a redo record.
    synced: std::sync::atomic::AtomicU64,
    cursor: std::sync::Mutex<Publication>,
}

#[path = "root_stage/fork.rs"]
mod fork;
pub(crate) use fork::load_fork_window;

impl RootStage {
    pub(crate) fn new(
        scratch: tempfile::TempDir,
        target: PathBuf,
        baseline: u64,
        generation: u64,
        mask: Option<String>,
        fork_root: Option<PathBuf>,
    ) -> Self {
        let handoff = cfg!(all(target_os = "linux", target_arch = "x86_64"))
            && fork_root.is_none()
            && std::env::var_os("PVISOR_WAL_HANDOFF").is_some_and(|v| v == "1");
        Self {
            workspace: None,
            handoff: handoff.then(batch::handoff::Index::default),
            tree_sync: cfg!(target_os = "linux")
                && fork_root.is_some()
                && std::env::var_os("PVISOR_WAL_SYNC").is_some_and(|value| value == "tree"),
            image_digest: None,
            template: Arc::new(ReplicaTemplate {
                fork_root,
                history: Default::default(),
                checkpoint: Default::default(),
                replay_bytes: Default::default(),
                scratch,
                mask,
                baseline,
                generation,
            }),
            target,
            segmented: Default::default(),
            synced: Default::default(),
            cursor: Default::default(),
        }
    }

    pub(crate) fn synced(&self) -> u64 {
        self.synced.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn session_ids(&self) -> (u64, u64) {
        (self.template.baseline, self.template.generation)
    }

    pub(crate) fn write_masks(&self, window: &File) -> io::Result<()> {
        if let Some(mask) = &self.template.mask {
            window.write_all_at(mask.as_bytes(), model::ROOT_MASK_OFFSET as u64 + 8)?;
            window.write_all_at(
                &(mask.len() as u64).to_le_bytes(),
                model::ROOT_MASK_OFFSET as u64,
            )?;
        }
        Ok(())
    }

    pub(crate) const MASK_CAPACITY: usize = model::ROOT_MASK_CAPACITY;

    pub(crate) fn supports_replay(work: &Path) -> io::Result<bool> {
        let probe = tempfile::tempdir_in(work)?;
        let directory = probe.path().join("directory");
        let file = probe.path().join("file");
        fs::create_dir(&directory)?;
        File::create_new(&file)?;
        let result = guest_stat::write_named(&directory, c"user.overlay.opaque", b"y")
            .and_then(|()| exchange(&file, &directory));
        match result {
            Ok(()) => Ok(true),
            Err(err)
                if err.kind() == io::ErrorKind::Unsupported
                    || matches!(
                        err.raw_os_error(),
                        Some(libc::ENOSYS | libc::EINVAL | libc::EPERM | libc::EACCES)
                    ) =>
            {
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }

    pub(crate) fn cleanup(&self) {
        if let Some(branch) = self.segmented.get() {
            branch.close();
        }
        let mut publication = self.cursor.lock().unwrap();
        if publication.wait_for_spare(REFRESH_TIMEOUT).is_err() {
            // The refresh worker still owns a reference to the private scratch.
            return;
        }
        if let Err(err) = fs::remove_dir_all(self.template.scratch.path()) {
            log::warn!("remove root WAL scratch: {err}");
        }
    }

    pub(crate) fn commit_batch(&self, window: &Arc<File>, staged_end: u64) -> io::Result<()> {
        if let Some(workspace) = &self.workspace {
            let mut state = workspace
                .lock()
                .map_err(|_| invalid("workspace WAL poisoned"))?;
            let end = state.commit(window, staged_end)?;
            self.synced.store(end, std::sync::atomic::Ordering::Release);
            return Ok(());
        }
        if let Some(branch) = self.segmented.get() {
            return branch.commit(self, window, staged_end);
        }
        self.commit_batch_with_barrier(window, staged_end, Barrier::finish)
    }

    fn commit_batch_with_barrier(
        &self,
        window: &Arc<File>,
        staged_end: u64,
        barrier: impl FnOnce(&Barrier) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut last = self.cursor.lock().unwrap();
        let end = published_end(window, last.end)?;
        if end as u64 > staged_end {
            return Err(invalid("root WAL cursor exceeds staged bytes"));
        }
        if self.synced() == end as u64 {
            return Ok(());
        }
        if last.end != end {
            self.publish(&mut last, window, end, barrier)?;
        } else {
            barrier(
                last.pending
                    .as_ref()
                    .ok_or_else(|| invalid("missing WAL barrier"))?,
            )?;
            last.pending = None;
        }
        self.synced
            .store(end as u64, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    pub(crate) fn reclaim(&self, window: &File, hints: &[u8]) -> io::Result<u64> {
        if self.workspace.is_some() {
            release_ranges(hints, self.synced() as usize)?;
            return Ok(0);
        }
        if let Some(branch) = self.segmented.get() {
            return branch.release(hints);
        }
        let mut last = self.cursor.lock().unwrap();
        let through = self.synced() as usize;
        if through != last.end {
            return Err(invalid("unsynced WAL publication"));
        }
        let ranges = release_ranges(hints, through)?;
        self.advance_recovery(&mut last, window, through)?;
        let mut released = 0;
        let shared = self
            .template
            .history
            .read()
            .unwrap()
            .as_ref()
            .map_or(0, |h| h.end);
        for range in ranges {
            // The shared prefix stays pinned until the last branch drops it.
            let start = range.start.max(shared);
            if start >= range.end {
                continue;
            }
            let len = range.end - start;
            if let Some(index) = &self.handoff {
                index.release(window, start, len)?;
            } else {
                punch(window, wal_spool_offset(start), len)?;
            }
            released += len;
        }
        Ok(released)
    }

    fn advance_recovery(
        &self,
        last: &mut Publication,
        window: &File,
        through: usize,
    ) -> io::Result<()> {
        if last.recovery.as_ref().is_none_or(|base| base.end < through) {
            // The refresh worker may still be reading the prefix. Its completed
            // spare also protects the previous checkpoint while advancing it.
            let spare = match last.wait_for_spare_blocking()? {
                Some(spare) => spare,
                None if self
                    .template
                    .checkpoint
                    .get()
                    .is_some_and(|c| c.end() == through) =>
                {
                    Replica::new(&self.template)?
                }
                None => return Err(invalid("missing WAL spare")),
            };
            if spare.end != through {
                return Err(invalid("stale WAL spare"));
            }
            let updated = match last.recovery.take() {
                Some(base) => Ok(base),
                None => Replica::new(&self.template),
            }
            .and_then(|mut base| {
                base.apply_batch(
                    through,
                    through,
                    &last.mapped,
                    window,
                    &self.template,
                    Versions::None,
                )?;
                Ok(base)
            });
            match updated {
                Ok(base) => {
                    last.recovery = Some(base);
                    last.ready = Some(spare);
                }
                Err(error) => {
                    last.recovery = Some(spare);
                    log::warn!("using refreshed spare as WAL checkpoint: {error}");
                }
            }
        }
        Ok(())
    }

    fn publish(
        &self,
        last: &mut Publication,
        window: &Arc<File>,
        end: usize,
        barrier: impl FnOnce(&Barrier) -> io::Result<()>,
    ) -> io::Result<()> {
        // Preserve the incremental replica during an outage. Otherwise each failed
        // exchange discards it and the next attempt replays the entire history.
        if !self.target.symlink_metadata()?.is_dir() {
            return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
        }
        let mut candidate = match last.wait_for_spare_blocking()? {
            Some(spare) => spare,
            None => match &last.recovery {
                Some(base) => base.fork(&self.template)?,
                None => Replica::new(&self.template)?,
            },
        };
        // All replicas start at the checkpoint cursor. A fully covered window
        // is behind every replay, including refresh and recovery.
        let checkpoint = self.template.checkpoint.get();
        let size = if checkpoint.is_some_and(|c| c.mapped_digest.is_some()) {
            0
        } else {
            end.min(WAL_MAPPED_PAYLOAD)
        };
        let accepted_end = last.end;
        let mapped = Arc::make_mut(&mut last.mapped);
        let shared = candidate.shared_objects();
        let mut ids = BTreeSet::new();
        let versions =
            if checkpoint.is_some() && candidate.end == accepted_end && last.active.is_some() {
                Versions::Capture(&mut ids)
            } else {
                Versions::None
            };
        let old_len = mapped.len();
        mapped.resize(size, 0);
        let result = window
            .read_exact_at(&mut mapped[old_len..], (WAL_HEADER_SIZE + old_len) as u64)
            .and_then(|()| {
                candidate.apply_batch(end, accepted_end, mapped, window, &self.template, versions)
            })
            .and_then(|()| {
                let detached = candidate.shared_objects() < shared;
                let links = candidate.pin_versions(ids);
                let checkpoint_only =
                    last.active.is_none() && checkpoint.is_some_and(|c| c.end() == end);
                let prepared = Barrier::prepare(
                    self,
                    &mut candidate,
                    self.synced() == accepted_end as u64 && !checkpoint_only,
                )?;
                exchange(&candidate.upper(), &self.target)?;
                Ok((detached, links, prepared))
            });
        let (detached, links, prepared) = result.inspect_err(|_| mapped.truncate(old_len))?;
        last.pending = None;
        last.end = end;
        let retired_slot = candidate.upper();
        let retired = last.active.replace(candidate);
        // The verified live checkpoint inherits the source's synced cursor.
        // Its initial private namespace contains no new guest frames.
        if retired.is_none() && accepted_end == 0 && checkpoint.is_some_and(|c| c.end() == end) {
            return Ok(());
        }
        let template = Arc::clone(&self.template);
        let mapped = Arc::clone(&last.mapped);
        let window = Arc::clone(window);
        let refresh = move || {
            let mut spare = match retired {
                Some(spare) => {
                    exchange(&retired_slot, &spare.upper())?;
                    spare
                }
                None => Replica::new(&template)?,
            };
            spare.apply_batch(
                end,
                end,
                &mapped,
                &window,
                &template,
                Versions::Refresh(&links),
            )?;
            Ok(spare)
        };
        let start_refresh = || match spawn_refresh(refresh) {
            Ok(worker) => last.refresh = Some(worker),
            Err(err) => {
                log::warn!("root WAL published; could not start private replica refresh: {err}")
            }
        };
        // A volume-wide sync can pick up a second whole-file copy. Keep
        // the spare out of that barrier when checkpoint pins were dropped.
        // Even on sync failure the exchanged tree remains the accepted one.
        let result = if detached || matches!(prepared, Barrier::ForkTree { .. }) {
            let result = barrier(&prepared);
            start_refresh();
            result
        } else {
            start_refresh();
            barrier(&prepared)
        };
        if result.is_err() {
            last.pending = Some(prepared.for_retry());
        }
        result
    }
}

fn release_ranges(hints: &[u8], through: usize) -> io::Result<Vec<std::ops::Range<u64>>> {
    const BLOCK: u64 = model::WAL_BLOCK as u64;
    if hints.is_empty() || !hints.len().is_multiple_of(8) {
        return Err(invalid("invalid WAL release length"));
    }
    let mut ranges: Vec<std::ops::Range<u64>> = Vec::new();
    for &bytes in hints.as_chunks::<8>().0 {
        let id = u64::from_le_bytes(bytes);
        if id < WAL_MAPPED_PAYLOAD as u64 / BLOCK || id >= through as u64 / BLOCK {
            return Err(invalid("WAL release outside checkpoint"));
        }
        let start = id * BLOCK;
        if let Some(prev) = ranges.last_mut() {
            if start < prev.end {
                return Err(invalid("unordered WAL release"));
            }
            if start == prev.end {
                prev.end += BLOCK;
                continue;
            }
        }
        ranges.push(start..start + BLOCK);
    }
    Ok(ranges)
}

fn punch(file: &File, offset: u64, len: u64) -> io::Result<()> {
    // SAFETY: the file stays open and the checked range excludes the guest mapping.
    #[cfg(target_os = "linux")]
    let rc = unsafe {
        libc::fallocate(
            file.as_raw_fd(),
            libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
            offset as i64,
            len as i64,
        )
    };
    #[cfg(target_os = "macos")]
    let rc = {
        let region = libc::fpunchhole_t {
            fp_flags: 0,
            reserved: 0,
            fp_offset: offset as i64,
            fp_length: len as i64,
        };
        // SAFETY: the descriptor and region live across the synchronous call.
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &region) }
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn sync_volume(volume: &File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    // SAFETY: `volume` pins the backing filesystem for the barrier.
    let rc = unsafe { libc::syncfs(volume.as_raw_fd()) };
    #[cfg(target_os = "macos")]
    let rc = {
        const SYNC_VOLUME_FULLSYNC: libc::c_int = 1;
        const SYNC_VOLUME_WAIT: libc::c_int = 2;
        unsafe extern "C" {
            fn fsync_volume_np(fd: libc::c_int, flags: libc::c_int) -> libc::c_int;
        }
        // SAFETY: `volume` pins the backing filesystem for the barrier.
        unsafe { fsync_volume_np(volume.as_raw_fd(), SYNC_VOLUME_FULLSYNC | SYNC_VOLUME_WAIT) }
    };
    match rc {
        0 => Ok(()),
        -1 => Err(io::Error::last_os_error()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(root: &RootStage, window: &Arc<File>) -> io::Result<()> {
        root.commit_batch(window, window.metadata()?.len().saturating_sub(4096))
    }

    #[cfg(target_os = "macos")]
    #[rstest::rstest]
    fn long_socket_path_preserves_existing_nodes() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().join("d".repeat(110));
        fs::create_dir(&parent)?;
        let path = parent.join("sock");
        create_socket_node(&path)?;
        let node = path.symlink_metadata()?;
        assert!(node.file_type().is_socket());
        assert_eq!(node.mode() & 0o777, 0o600);
        assert!(create_socket_node(&path).is_err());
        assert_eq!(path.symlink_metadata()?.ino(), node.ino());
        assert_eq!(fs::read_dir(parent)?.count(), 1);
        Ok(())
    }

    pub(super) fn fixture() -> io::Result<(tempfile::TempDir, RootStage, model::wire::Writer)> {
        root_fixture(false)
    }

    pub(super) fn root_fixture(
        fork: bool,
    ) -> io::Result<(tempfile::TempDir, RootStage, model::wire::Writer)> {
        root_fixture_with_limit(fork, 128)
    }

    pub(super) fn root_fixture_with_limit(
        fork: bool,
        limit: usize,
    ) -> io::Result<(tempfile::TempDir, RootStage, model::wire::Writer)> {
        let temp = tempfile::tempdir()?;
        // Match the VM builder when TMPDIR contains a symlink.
        let root = temp.path().canonicalize()?;
        let scratch = tempfile::tempdir_in(&root)?;
        let base = scratch.path().join("wal");
        for name in ["upper", "work"] {
            fs::create_dir_all(base.join(name))?;
        }
        let target = root.join("upper");
        fs::create_dir(&target)?;
        let fork_root = fork.then(|| scratch.path().to_owned());
        let root = RootStage::new(scratch, target.clone(), 1, 2, None, fork_root);
        let view = Namespace::new(
            1,
            2,
            vec![1, 2, 3],
            vec![(1, b"upper".to_vec(), 1), (1, b"work".to_vec(), 2)],
            limit,
        )
        .unwrap();
        let writer = model::wire::Writer::new(view, 64 * 1024);
        Ok((temp, root, writer))
    }

    #[rstest::rstest]
    fn fork_checks_cursor_abi_and_size_before_writing() -> io::Result<()> {
        let (_temp, stage, _) = root_fixture(true)?;
        let file = tempfile::tempfile()?;
        file.set_len(WAL_WINDOW_SIZE as u64)?;
        let mapped = WAL_MAPPED_PAYLOAD as u64;
        assert!(stage.freeze_spool(&file, mapped).is_err());
        file.write_all_at(&wal_abi_version().to_le_bytes(), 8)?;
        assert!(stage.freeze_spool(&file, mapped - 1).is_err());
        file.set_len(wal_spool_offset(mapped + 1))?;
        assert!(stage.freeze_spool(&file, mapped + 1).is_err());
        file.set_len(WAL_WINDOW_SIZE as u64)?;
        let digest = stage.freeze_spool(&file, mapped)?;
        assert_eq!(stage.freeze_spool(&file, mapped)?, digest);
        Ok(())
    }

    #[rstest::rstest]
    #[case::same(Some(4), b"viewdata", Some(4), true)]
    #[case::guest_bytes(Some(4), b"VIEWdata", Some(4), false)]
    #[case::host_table(Some(4), b"viewDATA", Some(4), false)]
    #[case::boundary(Some(4), b"viewdata", Some(5), false)]
    #[case::missing(Some(4), b"viewdata", None, false)]
    #[case::unexpected(None, b"viewdata", Some(4), false)]
    fn fork_binds_image_and_object_table(
        #[case] source: Option<usize>,
        #[case] bytes: &[u8],
        #[case] restored: Option<usize>,
        #[case] valid: bool,
    ) -> io::Result<()> {
        let (src, mut parent, _) = root_fixture(true)?;
        let (dst, mut child, _) = root_fixture(true)?;
        let bind = |stage: &mut RootStage, dir: &Path, bytes: &[u8], len| {
            let path = dir.join("index");
            fs::write(&path, bytes)?;
            fs::set_permissions(&path, Permissions::from_mode(0o400))?;
            stage.bind_image_index(&File::open(path)?, len)
        };
        if let Some(len) = source {
            bind(&mut parent, src.path(), b"viewdata", len)?;
        }
        if let Some(len) = restored {
            bind(&mut child, dst.path(), bytes, len)?;
        }
        let file = tempfile::tempfile()?;
        file.set_len(WAL_WINDOW_SIZE as u64)?;
        file.write_all_at(&wal_abi_version().to_le_bytes(), 8)?;
        let staged = WAL_MAPPED_PAYLOAD as u64;
        let digest = parent.freeze_spool(&file, staged)?;
        let root = child.template.scratch.path();
        for name in ["window", "checkpoint"] {
            fs::hard_link(parent.template.scratch.path().join(name), root.join(name))?;
        }
        let private = Arc::new(tempfile::tempfile()?);
        load_fork_window(root, &private)?;
        let result = child.restore_spool(&private, digest);
        if valid {
            assert_eq!(result?, staged);
        } else {
            assert_eq!(
                result.unwrap_err().to_string(),
                "WAL checkpoint binding mismatch"
            );
            assert!(child.template.checkpoint.get().is_none());
            assert!(fs::read_dir(&child.target)?.next().is_none());
        }
        Ok(())
    }

    #[rstest::rstest]
    fn fork_rejects_writable_or_invalid_image_range() -> io::Result<()> {
        let (temp, mut stage, _) = root_fixture(true)?;
        let path = temp.path().join("index");
        fs::write(&path, b"view")?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        let file = File::open(&path)?;
        assert!(stage.bind_image_index(&file, 4).is_err());
        fs::set_permissions(path, Permissions::from_mode(0o400))?;
        assert!(stage.bind_image_index(&file, 0).is_err());
        assert!(stage.bind_image_index(&file, 5).is_err());
        Ok(())
    }

    #[rstest::rstest]
    #[case::short(WAL_MAPPED_PAYLOAD - 1)]
    #[case::exact(WAL_MAPPED_PAYLOAD)]
    #[case::tail(WAL_MAPPED_PAYLOAD + 1)]
    fn checkpoint_coverage_controls_prefix_retention(#[case] cut: usize) -> io::Result<()> {
        let (_temp, parent, mut writer) = root_fixture(true)?;
        let mut bytes = Vec::new();
        let mut append = |bytes: &mut Vec<u8>, size| {
            writer
                .commit_stream(
                    Operation::PrivateData {
                        data: vec![42; size],
                    },
                    |frame| {
                        bytes.extend_from_slice(frame);
                        Ok::<(), model::wire::WireError>(())
                    },
                )
                .unwrap();
        };
        append(&mut bytes, model::CHUNK_BYTES);
        let overhead = bytes.len() - model::CHUNK_BYTES;
        while cut - bytes.len() > model::CHUNK_BYTES + overhead {
            append(&mut bytes, model::CHUNK_BYTES);
        }
        let remaining = cut - bytes.len() - overhead;
        append(&mut bytes, remaining);
        assert_eq!(bytes.len(), cut);
        let write = |file: &File, bytes: &[u8]| -> io::Result<u64> {
            let mapped = bytes.len().min(WAL_MAPPED_PAYLOAD);
            file.write_all_at(&bytes[..mapped], WAL_HEADER_SIZE as u64)?;
            file.write_all_at(&bytes[mapped..], WAL_WINDOW_SIZE as u64)?;
            file.write_all_at(&(bytes.len() as u64).to_le_bytes(), 0)?;
            Ok(bytes.len().max(WAL_MAPPED_PAYLOAD) as u64)
        };
        let window = Arc::new(tempfile::tempfile()?);
        window.set_len(WAL_WINDOW_SIZE as u64)?;
        window.write_all_at(&wal_abi_version().to_le_bytes(), 8)?;
        let staged = write(&window, &bytes)?;
        parent.commit_batch_with_barrier(&window, staged, |_| Ok(()))?;
        let digest = parent.freeze_spool(&window, staged)?;
        assert_eq!(
            parent.cursor.lock().unwrap().mapped.len(),
            cut.min(WAL_MAPPED_PAYLOAD)
        );

        let (_dest, child, _) = root_fixture(true)?;
        let dst = child.template.scratch.path();
        for name in ["window", "checkpoint"] {
            fs::hard_link(parent.template.scratch.path().join(name), dst.join(name))?;
        }
        let private = Arc::new(tempfile::tempfile()?);
        load_fork_window(dst, &private)?;
        child.restore_spool_with_barrier(&private, digest, |_| {
            panic!("verified checkpoint repeated the source volume barrier")
        })?;
        assert_eq!(child.synced(), cut as u64);
        let mut seed = [0; model::FORK_SEED_BYTES];
        private.read_exact_at(&mut seed, model::FORK_SEED_OFFSET as u64)?;
        assert_ne!(seed[..8], [0; 8]);
        let check_prefix = |end: usize| {
            let last = child.cursor.lock().unwrap();
            if cut >= WAL_MAPPED_PAYLOAD {
                assert_eq!(last.mapped.capacity(), 0);
            } else {
                assert_eq!(last.mapped.len(), end.min(WAL_MAPPED_PAYLOAD));
            }
        };
        check_prefix(cut);
        append(&mut bytes, 512);
        let staged = write(&private, &bytes)?;
        assert!(child
            .commit_batch_with_barrier(&private, staged, |_| Err(io::Error::other("barrier")))
            .is_err());
        assert_eq!(child.synced(), cut as u64);
        child.commit_batch_with_barrier(&private, staged, |_| Ok(()))?;
        check_prefix(bytes.len());
        let offset = (WAL_HEADER_SIZE + WAL_MAPPED_PAYLOAD - 1) as u64;
        private.write_all_at(&[bytes[WAL_MAPPED_PAYLOAD - 1] ^ 1], offset)?;
        let err = child.freeze_spool(&private, staged).unwrap_err();
        assert_eq!(err.to_string(), "accepted WAL prefix changed");
        private.write_all_at(&[bytes[WAL_MAPPED_PAYLOAD - 1]], offset)?;
        child.freeze_spool(&private, staged)?;
        // A second capture before the guest consumes the seed must redact it.
        let next = tempfile::tempfile()?;
        load_fork_window(dst, &next)?;
        next.read_exact_at(&mut seed, model::FORK_SEED_OFFSET as u64)?;
        assert_eq!(seed, [0; model::FORK_SEED_BYTES]);
        check_prefix(bytes.len());
        child.cleanup();
        parent.cleanup();
        Ok(())
    }

    #[rstest::rstest]
    fn shared_tail_survives_rotation_and_reads_cross_the_private_boundary() -> io::Result<()> {
        let (_temp, source, mut writer) = root_fixture(true)?;
        let dir = source.template.scratch.path();
        let window = Arc::new(tempfile::tempfile()?);
        window.write_all_at(&wal_abi_version().to_le_bytes(), 8)?;
        let mut history = Vec::new();
        for value in 0..80 {
            writer
                .commit_stream(
                    Operation::PrivateData {
                        data: vec![value; model::CHUNK_BYTES],
                    },
                    |frame| {
                        history.extend_from_slice(frame);
                        Ok::<(), model::wire::WireError>(())
                    },
                )
                .unwrap();
        }
        let split = history.len() as u64;
        window.write_all_at(&history[..WAL_MAPPED_PAYLOAD], WAL_HEADER_SIZE as u64)?;
        window.write_all_at(&history[WAL_MAPPED_PAYLOAD..], WAL_WINDOW_SIZE as u64)?;
        window.write_all_at(&split.to_le_bytes(), 0)?;
        source.commit_batch_with_barrier(&window, split, |_| Ok(()))?;
        let digest = source.freeze_spool(&window, split)?;
        let (_temp2, child, _) = root_fixture(true)?;
        let child_dir = child.template.scratch.path();
        fs::hard_link(dir.join("checkpoint"), child_dir.join("checkpoint"))?;
        let path = child_dir.join("window");
        let private = Arc::new(tempfile::tempfile()?);
        fs::copy(dir.join("window"), &path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        OpenOptions::new()
            .write(true)
            .open(&path)?
            .write_all_at(b"bad", WAL_WINDOW_SIZE as u64 + 32)?;
        fs::set_permissions(&path, Permissions::from_mode(0o400))?;
        load_fork_window(child_dir, &private)?;
        assert!(child.restore_spool(&private, digest).is_err());
        assert_eq!(child.synced(), 0);
        fs::remove_file(&path)?;
        fs::hard_link(dir.join("window"), &path)?;
        load_fork_window(child_dir, &private)?;
        child.restore_spool(&private, digest)?;
        writer
            .commit_stream(
                Operation::PrivateData {
                    data: vec![97; 512],
                },
                |frame| {
                    history.extend_from_slice(frame);
                    Ok::<(), model::wire::WireError>(())
                },
            )
            .unwrap();
        let end = history.len() as u64;
        window.write_all_at(&history[split as usize..], wal_spool_offset(split))?;
        window.write_all_at(&end.to_le_bytes(), 0)?;
        source.commit_batch_with_barrier(&window, end, |_| Ok(()))?;
        let mut read = vec![0; history.len()];
        source.read_wal(&window, 0, &mut read)?;
        assert_eq!(read, history);
        assert_ne!(source.freeze_spool(&window, end)?, digest);
        assert_ne!(path.metadata()?.ino(), dir.join("window").metadata()?.ino());
        fs::remove_file(path)?;
        read.fill(0);
        child.read_wal(&private, 0, &mut read[..split as usize])?;
        assert_eq!(&read[..split as usize], &history[..split as usize]);
        let id = (WAL_MAPPED_PAYLOAD / model::WAL_BLOCK) as u64;
        assert_eq!(child.reclaim(&private, &id.to_le_bytes())?, 0);
        read.fill(0);
        source.read_wal(&window, 0, &mut read)?;
        assert_eq!(read, history);
        child.cleanup();
        source.cleanup();
        Ok(())
    }

    #[rstest::rstest]
    fn fork_restores_only_a_verified_checkpoint_and_preserves_the_parent() -> io::Result<()> {
        let (_source, parent, mut writer) = root_fixture(true)?;
        let root = parent.template.scratch.path().to_owned();
        let window = Arc::new(tempfile::tempfile()?);
        window.set_len(WAL_WINDOW_SIZE as u64)?;
        window.write_all_at(&wal_abi_version().to_le_bytes(), 8)?;
        writer
            .commit(Operation::Create {
                directory: 2,
                name: b"seed".to_vec(),
                mode: 0o644,
                owner: None,
            })
            .unwrap();
        let end = writer.bytes().len() as u64;
        window.write_all_at(writer.bytes(), WAL_HEADER_SIZE as u64)?;
        window.write_all_at(&end.to_le_bytes(), 0)?;
        let staged = WAL_MAPPED_PAYLOAD as u64;
        assert!(parent.freeze_spool(&window, staged).is_err());
        assert!(parent
            .commit_batch_with_barrier(&window, staged, |_| Err(io::Error::other(
                "injected barrier failure"
            )))
            .is_err());
        assert_eq!(parent.synced(), 0);
        assert!(parent.freeze_spool(&window, staged).is_err());
        assert!(!root.join("window").exists());
        parent.commit_batch_with_barrier(&window, staged, |_| Ok(()))?;
        let digest = parent.freeze_spool(&window, staged)?;
        assert!(parent.target.join("seed").exists());
        let (_dest, child, _) = root_fixture(true)?;
        fs::hard_link(
            root.join("window"),
            child.template.scratch.path().join("window"),
        )?;
        fs::hard_link(
            root.join("checkpoint"),
            child.template.scratch.path().join("checkpoint"),
        )?;
        let private = Arc::new(tempfile::tempfile()?);
        assert_eq!(load_fork_window(&root, &private)?, parent.session_ids());
        private.write_all_at(b"!", WAL_HEADER_SIZE as u64)?;
        assert!(child.restore_spool(&private, digest).is_err());
        assert_eq!(child.synced(), 0);
        assert!(!child.target.join("seed").exists());
        load_fork_window(&root, &private)?;
        assert_eq!(child.restore_spool(&private, digest)?, staged);
        assert_eq!(child.synced(), end);
        assert!(child.target.join("seed").exists());
        fs::write(child.target.join("seed"), b"child")?;
        assert!(fs::read(parent.target.join("seed"))?.is_empty());
        assert_eq!(parent.freeze_spool(&window, staged)?, digest);
        child.cleanup();
        parent.cleanup();
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[rstest::rstest]
    fn checkpoint_restores_namespace_and_only_replays_new_frames() -> io::Result<()> {
        use std::sync::atomic::Ordering;
        let (_temp, source, mut writer) = root_fixture(true)?;
        let window = Arc::new(tempfile::tempfile()?);
        window.set_len(WAL_WINDOW_SIZE as u64)?;
        window.write_all_at(&wal_abi_version().to_le_bytes(), 8)?;
        let Outcome::Created(object) = writer
            .commit(Operation::Create {
                directory: 2,
                name: b"data".to_vec(),
                mode: 0o640,
                owner: Some((42, 43)),
            })
            .unwrap()
        else {
            unreachable!()
        };
        for op in [
            Operation::Link {
                directory: 2,
                name: b"alias".to_vec(),
                object,
            },
            Operation::Symlink {
                directory: 2,
                name: b"sym".to_vec(),
                target: "alias".into(),
                owner: (44, 45),
            },
            Operation::Whiteout {
                directory: 2,
                name: b"removed".to_vec(),
            },
            Operation::Mkdir {
                directory: 2,
                name: b"nested".to_vec(),
                mode: 0o700,
                owner: None,
            },
            Operation::Write {
                object,
                offset: 2 << 20,
                data: b"seed".to_vec(),
            },
            Operation::SetTimes {
                object,
                atime: Duration::new(100, 123),
                mtime: Duration::new(101, 456),
            },
        ] {
            writer.commit(op).unwrap();
        }
        let write = |file: &File, bytes: &[u8]| -> io::Result<()> {
            file.write_all_at(bytes, WAL_HEADER_SIZE as u64)?;
            file.write_all_at(&(bytes.len() as u64).to_le_bytes(), 0)
        };
        let staged = WAL_MAPPED_PAYLOAD as u64;
        let cut = writer.bytes().len();
        write(&window, writer.bytes())?;
        source.commit_batch_with_barrier(&window, staged, |_| Ok(()))?;
        let digest = source.freeze_spool(&window, staged)?;
        let (_temp2, child, _) = root_fixture(true)?;
        let src = source.template.scratch.path();
        let dst = child.template.scratch.path();
        let cp = dst.join("checkpoint");
        fs::hard_link(src.join("window"), dst.join("window"))?;
        let private = Arc::new(tempfile::tempfile()?);
        load_fork_window(dst, &private)?;
        fs::write(&cp, b"corrupted checkpoint")?;
        fs::set_permissions(&cp, Permissions::from_mode(0o400))?;
        assert!(child.restore_spool(&private, digest).is_err());
        assert!(child.target.read_dir()?.next().is_none());
        assert!(child.template.checkpoint.get().is_none());
        fs::remove_file(&cp)?;
        fs::hard_link(src.join("checkpoint"), &cp)?;
        let pins = dst.join("objects");
        fs::create_dir(&pins)?;
        let original = src.join("objects").join(object.to_string());
        let pin = pins.join(object.to_string());
        assert!(child.restore_spool(&private, digest).is_err());
        fs::copy(&original, &pin)?;
        fs::set_permissions(&pin, Permissions::from_mode(0o600))?;
        OpenOptions::new()
            .write(true)
            .open(&pin)?
            .write_all_at(b"bad", 0)?;
        if let Some(owner) = guest_stat::read(&original)? {
            guest_stat::write(&pin, &owner)?;
        }
        let m = original.metadata()?;
        set_times(
            &pin,
            [libc::timespec {
                tv_sec: m.mtime() as _,
                tv_nsec: m.mtime_nsec() as _,
            }; 2],
        )?;
        fs::set_permissions(&pin, Permissions::from_mode(0o400))?;
        assert!(child.restore_spool(&private, digest).is_err());
        assert!(child.template.checkpoint.get().is_none());
        fs::remove_file(&pin)?;
        fs::hard_link(&original, &pin)?;
        child.restore_spool(&private, digest)?;
        assert_eq!(child.template.replay_bytes.load(Ordering::Relaxed), 0);
        let path = child.target.join("data");
        let meta = path.metadata()?;
        assert_eq!((meta.mtime(), meta.mtime_nsec()), (101, 456));
        assert_eq!(meta.ino(), child.target.join("alias").metadata()?.ino());
        assert_eq!(meta.ino(), pin.metadata()?.ino());
        assert_eq!(meta.mode() & 0o222, 0);
        let replica = Replica::new(&child.template)?;
        let backup = replica.fork(&child.template)?;
        assert_eq!(backup.upper().join("data").metadata()?.ino(), meta.ino());
        assert_ne!(meta.ino(), source.target.join("data").metadata()?.ino());
        assert!(child.target.join(".wh.removed").is_file());
        assert_eq!(fs::read_link(child.target.join("sym"))?, Path::new("alias"));
        assert!(child.target.join("nested").is_dir());
        assert_eq!(fs::read(&path)?[2 << 20..], *b"seed");
        // A missing spare must also start at the checkpoint cursor.
        for byte in *b"xy" {
            writer
                .commit(Operation::Write {
                    object,
                    offset: 0,
                    data: vec![byte],
                })
                .unwrap();
            write(&private, writer.bytes())?;
            if byte == b'x' {
                let synced = child.synced();
                let failed = child.commit_batch_with_barrier(&private, staged, |_| {
                    Err(io::Error::other("failed after copy-up"))
                });
                assert_eq!(failed.unwrap_err().to_string(), "failed after copy-up");
                assert_eq!(child.synced(), synced);
                assert_eq!(fs::read(child.target.join("alias"))?[0], byte);
            }
            child.commit_batch_with_barrier(&private, staged, |_| Ok(()))?;
            assert_eq!(fs::read(child.target.join("alias"))?[0], byte);
            assert_ne!(path.metadata()?.ino(), meta.ino());
            assert_eq!(
                path.metadata()?.ino(),
                child.target.join("alias").metadata()?.ino()
            );
            assert_eq!(path.metadata()?.mode() & 0o777, 0o640);
            assert_eq!(fs::read(&pin)?[0], 0);
            assert!(path.metadata()?.blocks() * 512 < 1 << 20);
            assert_eq!(fs::read(source.target.join("alias"))?[0], 0);
            let mut state = child.cursor.lock().unwrap();
            let spare = state.wait_for_spare(REFRESH_TIMEOUT)?.unwrap();
            let other = spare.upper().join("alias");
            assert_eq!(fs::read(&other)?[0], byte);
            if byte == b'x' {
                assert_eq!(path.metadata()?.ino(), other.metadata()?.ino());
                assert_eq!(path.metadata()?.nlink(), 4);
            }
        }
        assert!(
            child.template.replay_bytes.load(Ordering::Relaxed) <= 4 * (writer.bytes().len() - cut)
        );
        child.cleanup();
        source.cleanup();
        Ok(())
    }

    #[rstest::rstest]
    fn whiteout_rename_preserves_times_and_publishes_both_names_together() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let window = Arc::new(tempfile::tempfile()?);
        writer
            .commit(Operation::Create {
                directory: 2,
                name: b"old".to_vec(),
                mode: 0o644,
                owner: None,
            })
            .unwrap();
        writer
            .commit(Operation::SetTimes {
                object: 3,
                atime: Duration::new(123, 456),
                mtime: Duration::new(789, 123),
            })
            .unwrap();
        let first = writer.bytes().len();
        writer
            .commit(Operation::Rename {
                from_directory: 2,
                from: b"old".to_vec(),
                to_directory: 2,
                to: b"new".to_vec(),
                replace: true,
                whiteout: Some(4),
            })
            .unwrap();
        let end = writer.bytes().len();
        window.write_all_at(writer.bytes(), WAL_HEADER_SIZE as u64)?;
        let publish = |n: usize| {
            window.write_all_at(&(n as u64).to_le_bytes(), 0)?;
            root.commit_batch_with_barrier(&window, end as u64, |_| Ok(()))
        };
        publish(first)?;
        assert!(publish(end - 1).is_err());
        assert!(root.target.join("old").is_file());
        assert!(!root.target.join("new").exists());
        publish(end)?;
        assert!(root.target.join(".wh.old").is_file());
        assert!(!root.target.join("old").exists());
        let attrs = root.target.join("new").metadata()?;
        assert_eq!((attrs.atime(), attrs.atime_nsec()), (123, 456));
        assert_eq!((attrs.mtime(), attrs.mtime_nsec()), (789, 123));
        Ok(())
    }

    #[rstest::rstest]
    fn tree_sync_tracks_moved_subtrees_across_spare_refresh() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let mut replica = Replica::new(&root.template)?;
        let apply = |replica: &mut Replica, bytes: &[u8]| {
            replica.advance(bytes.len(), replica.end, Versions::None, |buf, pos| {
                buf.copy_from_slice(&bytes[pos..pos + buf.len()]);
                Ok(())
            })
        };
        let mkdir = |directory, name: &[u8]| Operation::Mkdir {
            directory,
            name: name.to_vec(),
            mode: 0o755,
            owner: None,
        };
        writer.commit(mkdir(3, b"pending")).unwrap();
        writer.commit(mkdir(4, b"nested")).unwrap();
        writer
            .commit(Operation::Whiteout {
                directory: 3,
                name: b"temp".to_vec(),
            })
            .unwrap();
        apply(&mut replica, writer.bytes())?;
        assert_eq!(
            replica.sync_dirs().cloned().collect::<Vec<_>>(),
            [replica.upper()]
        );
        replica.dirty_dirs = Some(BTreeSet::new());
        writer
            .commit(Operation::Rename {
                from_directory: 3,
                from: b"pending".to_vec(),
                to_directory: 2,
                to: b"visible".to_vec(),
                replace: false,
                whiteout: None,
            })
            .unwrap();
        apply(&mut replica, writer.bytes())?;
        writer.commit(mkdir(2, b"other")).unwrap();
        apply(&mut replica, writer.bytes())?;
        let dirs = replica.sync_dirs().cloned().collect::<BTreeSet<_>>();
        assert_eq!(
            dirs,
            ["", "visible", "visible/nested", "other"]
                .map(|p| replica.upper().join(p))
                .into_iter()
                .collect()
        );
        Ok(())
    }

    #[rstest::rstest]
    fn a_failed_durability_barrier_is_retried_without_exchanging_again() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        writer
            .commit(Operation::Mkdir {
                directory: 2,
                name: b"published".to_vec(),
                mode: 0o755,
                owner: None,
            })
            .unwrap();
        let window = Arc::new(tempfile::tempfile()?);
        let end = writer.bytes().len() as u64;
        window.write_all_at(writer.bytes(), WAL_HEADER_SIZE as u64)?;
        window.write_all_at(&end.to_le_bytes(), 0)?;
        let first = root.commit_batch_with_barrier(&window, end, |_| {
            Err(io::Error::from_raw_os_error(libc::EIO))
        });
        assert_eq!(first.unwrap_err().raw_os_error(), Some(libc::EIO));
        let inode = root.target.join("published").metadata()?.ino();
        assert_eq!(root.cursor.lock().unwrap().end as u64, end);
        assert_eq!(root.synced(), 0);
        let mut retries = 0;
        root.commit_batch_with_barrier(&window, end, |_| {
            retries += 1;
            Ok(())
        })?;
        assert_eq!(retries, 1);
        assert_eq!(root.target.join("published").metadata()?.ino(), inode);
        root.commit_batch_with_barrier(&window, end, |_| panic!("already synchronized"))?;
        Ok(())
    }

    #[rstest::rstest]
    fn refresh_deadline_keeps_the_worker_available_for_retry() -> io::Result<()> {
        let (release, gate) = mpsc::channel();
        let mut publication = Publication {
            refresh: Some(spawn_refresh(move || {
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
                Err(io::Error::from_raw_os_error(libc::EIO))
            })?),
            ..Default::default()
        };
        assert!(matches!(
            publication.wait_for_spare(Duration::ZERO),
            Err(err) if err.kind() == io::ErrorKind::TimedOut
        ));
        assert!(publication.refresh.is_some());
        release.send(()).unwrap();
        assert!(publication.wait_for_spare(REFRESH_TIMEOUT)?.is_none());
        assert!(publication.refresh.is_none());
        Ok(())
    }

    #[rstest::rstest]
    fn refresh_retry_consumes_the_completed_replica_once() -> io::Result<()> {
        let (_temp, root, _) = fixture()?;
        let replica = Replica::new(&root.template)?;
        let path = replica.upper();
        let (sender, receiver) = mpsc::sync_channel(1);
        let mut publication = Publication {
            refresh: Some(receiver),
            ..Default::default()
        };
        assert!(matches!(
            publication.wait_for_spare(Duration::ZERO),
            Err(err) if err.raw_os_error() == Some(libc::ETIMEDOUT)
        ));
        sender.send(Ok(replica)).unwrap();
        let spare = publication.wait_for_spare(Duration::ZERO)?.unwrap();
        assert_eq!(spare.upper(), path);
        assert!(publication.wait_for_spare(Duration::ZERO)?.is_none());
        Ok(())
    }

    #[rstest::rstest]
    fn unavailable_upper_preserves_the_spare_for_retry() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let window = Arc::new(tempfile::tempfile()?);
        for name in [b"first".as_slice(), b"second"] {
            writer
                .commit(Operation::Create {
                    directory: 2,
                    name: name.to_vec(),
                    mode: 0o600,
                    owner: None,
                })
                .unwrap();
            window.write_all_at(writer.bytes(), 4096)?;
            window.write_all_at(&(writer.bytes().len() as u64).to_le_bytes(), 0)?;
            if name == b"first" {
                commit(&root, &window)?;
            }
        }
        let saved = root.target.with_file_name("saved-upper");
        fs::rename(&root.target, &saved)?;
        for _ in 0..2 {
            assert_eq!(
                commit(&root, &window).unwrap_err().raw_os_error(),
                Some(libc::ENOENT)
            );
            assert!(root.cursor.lock().unwrap().refresh.is_some());
            assert!(saved.join("first").is_file());
            assert!(!saved.join("second").exists());
        }
        fs::rename(saved, &root.target)?;
        commit(&root, &window)?;
        assert!(root.target.join("first").is_file());
        assert!(root.target.join("second").is_file());
        Ok(())
    }

    #[rstest::rstest]
    fn checkpoint_keeps_the_last_publication_on_failure_and_retries() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let target = &root.target;
        writer
            .commit(Operation::Mkdir {
                directory: 2,
                name: b"rebuilt".to_vec(),
                mode: 0o755,
                owner: None,
            })
            .unwrap();
        writer
            .commit(Operation::DirectoryXattr {
                directory: 4,
                name: b"user.overlay.opaque".to_vec(),
                value: Some(b"y".to_vec()),
            })
            .unwrap();
        writer
            .commit(Operation::Whiteout {
                directory: 3,
                name: b"tmp".to_vec(),
            })
            .unwrap();
        writer
            .commit(Operation::Exchange {
                from_directory: 2,
                from: b"rebuilt".to_vec(),
                to_directory: 3,
                to: b"tmp".to_vec(),
            })
            .unwrap();
        let file = Arc::new(tempfile::tempfile()?);
        file.write_all_at(writer.bytes(), 4096)?;
        let first = writer.bytes().len();
        file.write_all_at(&(first as u64).to_le_bytes(), 0)?;
        commit(&root, &file)?;
        assert!(target.join(".wh.rebuilt").is_file());
        assert_eq!(fs::read_dir(target)?.count(), 1);
        // A subsequent publication cannot revise already acknowledged mapped frames.
        file.write_all_at(b"abcd", 4096)?;
        writer
            .commit(Operation::Rename {
                from_directory: 3,
                from: b"tmp".to_vec(),
                to_directory: 2,
                to: b"new".to_vec(),
                replace: false,
                whiteout: None,
            })
            .unwrap();
        let end = writer.bytes().len();
        let mut damaged = writer.bytes()[first..].to_vec();
        *damaged.last_mut().unwrap() ^= 1;
        file.write_all_at(&damaged, 4096 + first as u64)?;
        file.write_all_at(&(end as u64).to_le_bytes(), 0)?;
        assert!(commit(&root, &file).is_err());
        assert!(target.join(".wh.rebuilt").is_file());
        assert!(!target.join("new").exists());
        file.write_all_at(&writer.bytes()[first..], 4096 + first as u64)?;
        assert!(root.commit_batch(&file, (end - 1) as u64).is_err());
        assert!(target.join(".wh.rebuilt").is_file());
        assert!(!target.join("new").exists());
        commit(&root, &file)?;
        commit(&root, &file)?;
        assert!(target.join("new/.wh..wh..opq").is_file());
        assert!(target.join(".wh.rebuilt").is_file());
        Ok(())
    }

    #[rstest::rstest]
    fn release_validates_the_whole_batch_and_excludes_the_tail() {
        let first = WAL_MAPPED_PAYLOAD / model::WAL_BLOCK;
        let through = (first + 3) * model::WAL_BLOCK - 1;
        let encode = |ids: &[usize]| {
            ids.iter()
                .flat_map(|n| (*n as u64).to_le_bytes())
                .collect::<Vec<_>>()
        };
        for bad in [
            vec![],
            vec![first - 1],
            vec![first, first + 2],
            vec![first, first],
            vec![first + 1, first],
            vec![usize::MAX],
        ] {
            assert!(release_ranges(&encode(&bad), through).is_err());
        }
        assert!(release_ranges(&[0; 7], through).is_err());
        assert_eq!(
            release_ranges(&encode(&[first, first + 1]), through).unwrap(),
            vec![WAL_MAPPED_PAYLOAD as u64..((first + 2) * model::WAL_BLOCK) as u64]
        );
    }

    #[rstest::rstest]
    fn checkpoint_survives_holes_a_lost_spare_and_a_failed_exchange() -> io::Result<()> {
        let (temp, root, mut writer) = fixture()?;
        let window = Arc::new(tempfile::tempfile()?);
        window.set_len(WAL_WINDOW_SIZE as u64)?;
        let mut end = 0;
        let mut append = |op| {
            let outcome = writer
                .commit_stream(op, |frame| {
                    let mapped = WAL_MAPPED_PAYLOAD.saturating_sub(end).min(frame.len());
                    if mapped != 0 {
                        window
                            .write_all_at(&frame[..mapped], (WAL_HEADER_SIZE + end) as u64)
                            .unwrap();
                    }
                    if mapped < frame.len() {
                        window
                            .write_all_at(&frame[mapped..], wal_spool_offset((end + mapped) as u64))
                            .unwrap();
                    }
                    end += frame.len();
                    Ok::<(), model::wire::WireError>(())
                })
                .unwrap();
            window.write_all_at(&(end as u64).to_le_bytes(), 0).unwrap();
            (outcome, end as u64)
        };
        let (Outcome::Created(object), _) = append(Operation::Create {
            directory: 2,
            name: b"data".to_vec(),
            mode: 0o640,
            owner: Some((42, 43)),
        }) else {
            unreachable!()
        };
        append(Operation::Link {
            directory: 2,
            name: b"alias".to_vec(),
            object,
        });
        append(Operation::Symlink {
            directory: 2,
            name: b"sym".to_vec(),
            target: "alias".into(),
            owner: (45, 46),
        });
        for i in 0..75 {
            append(Operation::Write {
                object,
                offset: 0,
                data: vec![i; model::CHUNK_BYTES],
            });
        }
        append(Operation::SetTimes {
            object,
            atime: Duration::new(100, 123),
            mtime: Duration::new(101, 456),
        });
        let (_, first) = append(Operation::PrivateData {
            data: vec![0x56; 512],
        });
        let id = (WAL_MAPPED_PAYLOAD / model::WAL_BLOCK) as u64;
        let hint = id.to_le_bytes();
        assert!(root
            .commit_batch_with_barrier(&window, first, |_| Err(io::Error::other("barrier")))
            .is_err());
        assert_eq!(root.synced(), 0);
        assert!(root.reclaim(&window, &hint).is_err());
        let mut data = vec![0; model::WAL_BLOCK];
        window.read_exact_at(&mut data, WAL_WINDOW_SIZE as u64)?;
        assert!(data.iter().any(|&byte| byte != 0));
        root.commit_batch(&window, first)?;
        assert_eq!(root.reclaim(&window, &hint)?, model::WAL_BLOCK as u64);
        window.read_exact_at(&mut data, WAL_WINDOW_SIZE as u64)?;
        assert!(data.iter().all(|&byte| byte == 0));
        assert_eq!(root.reclaim(&window, &hint)?, model::WAL_BLOCK as u64);
        drop(
            root.cursor
                .lock()
                .unwrap()
                .wait_for_spare(REFRESH_TIMEOUT)?
                .unwrap(),
        );
        let (_, second) = append(Operation::Create {
            directory: 2,
            name: b"new".to_vec(),
            mode: 0o600,
            owner: None,
        });
        let old = temp.path().join("saved");
        fs::rename(&root.target, &old)?;
        assert!(root.commit_batch(&window, second).is_err());
        assert_eq!(root.synced(), first);
        assert_eq!(fs::read(old.join("data"))?, vec![74; model::CHUNK_BYTES]);
        fs::rename(&old, &root.target)?;
        root.commit_batch(&window, second)?;
        assert!(root.target.join("new").is_file());
        let data = root.target.join("data");
        let info = data.metadata()?;
        assert_eq!((info.atime(), info.atime_nsec()), (100, 123));
        assert_eq!((info.mtime(), info.mtime_nsec()), (101, 456));
        let sym = root.target.join("sym");
        #[cfg(target_os = "linux")]
        assert_eq!(
            crate::devices::virtio::fs::wal_special_attrs(&root.target, &sym)?,
            (45, 46, 0o777)
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            guest_stat::read(&sym)?.as_deref(),
            Some(b"45:46:0777".as_slice())
        );
        assert_eq!(fs::read(sym)?, vec![74; model::CHUNK_BYTES]);
        assert_eq!(
            data.metadata()?.ino(),
            root.target.join("alias").metadata()?.ino()
        );
        assert_eq!(
            guest_stat::read(&data)?.as_deref(),
            Some(b"42:43:0640".as_slice())
        );
        root.reclaim(&window, &(id + 1).to_le_bytes())?;
        assert_eq!(
            root.cursor.lock().unwrap().recovery.as_ref().unwrap().end,
            second as usize
        );
        Ok(())
    }

    #[rstest::rstest]
    fn a_batch_crossing_the_shared_window_is_replayed_into_both_replicas() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let window = Arc::new(tempfile::tempfile()?);
        window.set_len(WAL_WINDOW_SIZE as u64)?;
        let mut end = 0;
        let mut stage = |op| {
            let mut bytes = Vec::new();
            let outcome = writer
                .commit_stream(op, |frame| {
                    bytes.extend_from_slice(frame);
                    Ok::<(), model::wire::WireError>(())
                })
                .unwrap();
            let mapped = WAL_MAPPED_PAYLOAD.saturating_sub(end).min(bytes.len());
            if mapped != 0 {
                window.write_all_at(&bytes[..mapped], (WAL_HEADER_SIZE + end) as u64)?;
            }
            if mapped < bytes.len() {
                let spool = WAL_WINDOW_SIZE + (end + mapped - WAL_MAPPED_PAYLOAD);
                window.write_all_at(&bytes[mapped..], spool as u64)?;
            }
            end += bytes.len();
            Ok::<_, io::Error>((outcome, end))
        };
        let (Outcome::Created(object), _) = stage(Operation::Create {
            directory: 2,
            name: b"data".to_vec(),
            mode: 0o644,
            owner: None,
        })?
        else {
            unreachable!()
        };
        let publish = |end: usize| {
            window.write_all_at(&(end as u64).to_le_bytes(), 0)?;
            root.commit_batch(&window, end as u64)
        };
        let mut expected = Vec::new();
        let mut previous = 0;
        for byte in 0..=65 {
            let (_, end) = stage(Operation::Write {
                object,
                offset: expected.len() as u64,
                data: vec![byte; model::CHUNK_BYTES],
            })?;
            expected.resize(expected.len() + model::CHUNK_BYTES, byte);
            let crossed = previous < WAL_MAPPED_PAYLOAD && end >= WAL_MAPPED_PAYLOAD;
            if byte == 0 || crossed || byte == 65 {
                publish(end)?;
                assert_eq!(fs::read(root.target.join("data"))?, expected);
            }
            previous = end;
        }
        let mut publication = root.cursor.lock().unwrap();
        assert_eq!(publication.mapped.len(), WAL_MAPPED_PAYLOAD);
        let spare = publication
            .wait_for_spare(REFRESH_TIMEOUT)?
            .expect("refresh must succeed");
        assert_eq!(fs::read(spare.upper().join("data"))?, expected);
        Ok(())
    }

    #[rstest::rstest]
    fn alternating_batches_reuse_uppers_and_retry_after_partial_application() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let window = Arc::new(tempfile::tempfile()?);
        let publish = |bytes: &[u8]| -> io::Result<()> {
            window.write_all_at(bytes, 4096)?;
            window.write_all_at(&(bytes.len() as u64).to_le_bytes(), 0)?;
            commit(&root, &window)
        };
        let id = match writer
            .commit(Operation::Create {
                directory: 2,
                name: b"data".to_vec(),
                mode: 0o640,
                owner: Some((42, 43)),
            })
            .unwrap()
        {
            Outcome::Created(id) => id,
            _ => unreachable!(),
        };
        writer
            .commit(Operation::Link {
                directory: 2,
                name: b"alias".to_vec(),
                object: id,
            })
            .unwrap();
        let mut ids = Vec::new();
        for byte in 0..5u8 {
            writer
                .commit(Operation::Write {
                    object: id,
                    offset: u64::from(byte),
                    data: vec![byte],
                })
                .unwrap();
            publish(writer.bytes())?;
            let data = root.target.join("data");
            let ino = fs::metadata(&data)?.ino();
            ids.push(ino);
            assert_eq!(fs::metadata(root.target.join("alias"))?.ino(), ino);
            assert_eq!(fs::read(&data)?, (0..=byte).collect::<Vec<_>>());
            assert_eq!(
                guest_stat::read(&data)?.as_deref(),
                Some(b"42:43:0640".as_slice())
            );
        }
        assert_ne!(ids[0], ids[1]);
        assert_eq!(ids[0..3], ids[2..5]);
        let end = writer.bytes().len();
        writer
            .commit(Operation::Resize {
                object: id,
                size: 1,
            })
            .unwrap();
        writer
            .commit(Operation::Write {
                object: id,
                offset: 4,
                data: vec![9],
            })
            .unwrap();
        writer
            .commit(Operation::Write {
                object: id,
                offset: 5,
                data: vec![8],
            })
            .unwrap();
        let bytes = writer.bytes();
        assert!(bytes.len() > end);
        assert!(publish(&bytes[..bytes.len() - 1]).is_err());
        assert_eq!(fs::read(root.target.join("data"))?, [0, 1, 2, 3, 4]);
        publish(bytes)?;
        assert_eq!(fs::read(root.target.join("alias"))?, [0, 0, 0, 0, 9, 8]);
        Ok(())
    }

    #[rstest::rstest]
    fn replay_keeps_pending_bytes_when_it_evicts_and_reopens_a_file() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let mut objects = Vec::new();
        for name in b'a'..=b'i' {
            let Outcome::Created(id) = writer
                .commit(Operation::Create {
                    directory: 2,
                    name: vec![name],
                    mode: 0o640,
                    owner: None,
                })
                .unwrap()
            else {
                unreachable!()
            };
            objects.push(id);
        }
        for offset in [0, 1] {
            for (index, &object) in objects.iter().enumerate() {
                writer
                    .commit(Operation::Write {
                        object,
                        offset,
                        data: vec![b'a' + index as u8],
                    })
                    .unwrap();
            }
        }
        for offset in [4, 2] {
            writer
                .commit(Operation::Write {
                    object: objects[0],
                    offset,
                    data: vec![b'a'],
                })
                .unwrap();
        }
        let window = Arc::new(tempfile::tempfile()?);
        window.write_all_at(writer.bytes(), 4096)?;
        window.write_all_at(&(writer.bytes().len() as u64).to_le_bytes(), 0)?;
        commit(&root, &window)?;
        for name in b'a'..=b'i' {
            let path = root.target.join(char::from(name).to_string());
            let expected = if name == b'a' {
                b"aaa\0a".as_slice()
            } else {
                &[name, name]
            };
            assert_eq!(fs::read(&path)?, expected);
            assert_eq!(fs::metadata(path)?.mode() & 0o777, 0o640);
        }
        Ok(())
    }

    #[rstest::rstest]
    fn replay_writes_follow_the_object_across_name_replacement() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let mut create = |name: &[u8]| {
            let Outcome::Created(id) = writer
                .commit(Operation::Create {
                    directory: 2,
                    name: name.to_vec(),
                    mode: 0o644,
                    owner: None,
                })
                .unwrap()
            else {
                unreachable!()
            };
            id
        };
        let old = create(b"target");
        let new = create(b"source");
        for op in [
            Operation::Link {
                object: old,
                directory: 2,
                name: b"alias".to_vec(),
            },
            Operation::Write {
                object: old,
                offset: 0,
                data: b"prior".to_vec(),
            },
            Operation::Rename {
                from_directory: 2,
                from: b"source".to_vec(),
                to_directory: 2,
                to: b"target".to_vec(),
                replace: true,
                whiteout: None,
            },
            Operation::Resize {
                object: old,
                size: 1,
            },
            Operation::Write {
                object: new,
                offset: 0,
                data: b"new".to_vec(),
            },
        ] {
            writer.commit(op).unwrap();
        }
        let first = writer.bytes().len();
        let window = Arc::new(tempfile::tempfile()?);
        window.write_all_at(writer.bytes(), 4096)?;
        window.write_all_at(&(first as u64).to_le_bytes(), 0)?;
        commit(&root, &window)?;
        assert_eq!(fs::read(root.target.join("target"))?, b"new");
        assert_eq!(fs::read(root.target.join("alias"))?, b"p");
        assert!(!root.target.join("source").exists());

        for op in [
            Operation::Unlink {
                directory: 2,
                name: b"alias".to_vec(),
            },
            Operation::Write {
                object: new,
                offset: 3,
                data: b"er".to_vec(),
            },
            Operation::PrivateData {
                data: b"old inode, no host name".to_vec(),
            },
            Operation::Write {
                object: new,
                offset: 5,
                data: b"!".to_vec(),
            },
        ] {
            writer.commit(op).unwrap();
        }
        window.write_all_at(&writer.bytes()[first..], 4096 + first as u64)?;
        window.write_all_at(&(writer.bytes().len() as u64).to_le_bytes(), 0)?;
        commit(&root, &window)?;
        assert_eq!(fs::read(root.target.join("target"))?, b"newer!");
        assert!(!root.target.join("alias").exists());
        Ok(())
    }

    #[rstest::rstest]
    #[case::aligned(0)]
    #[case::split_header(3)]
    #[case::split_payload(91)]
    fn replay_reads_contiguous_blocks_up_to_the_checkpoint(#[case] split: usize) -> io::Result<()> {
        let start = 123;
        let mut bytes = vec![0; start];
        let mut ends = Vec::new();
        for i in 0..513 {
            let length = if i == 0 { 128 - split } else { 128 };
            let offset = bytes.len();
            bytes.resize(offset + length, i as u8);
            bytes[offset + 4..offset + 8].copy_from_slice(&(length as u32).to_le_bytes());
            ends.push(bytes.len());
        }
        let end = bytes.len();
        bytes.extend_from_slice(b"not published");
        let mut cursor = start;
        let mut next_read = start;
        let mut reads = 0;
        let mut previous = start;
        let mut expected = ends.into_iter();
        read_frames(
            &mut cursor,
            end,
            |buf, offset| {
                assert_eq!(offset, next_read);
                next_read += buf.len();
                assert!(next_read <= end);
                buf.copy_from_slice(&bytes[offset..next_read]);
                reads += 1;
                Ok(())
            },
            |frame, next| {
                assert_eq!(expected.next(), Some(next));
                assert_eq!(frame, &bytes[previous..next]);
                previous = next;
                Ok(())
            },
        )?;
        assert_eq!(reads, 2);
        assert_eq!((cursor, next_read, previous), (end, end, end));
        assert_eq!(expected.next(), None);
        Ok(())
    }

    #[rstest::rstest]
    #[case::short_header(7, 8)]
    #[case::short_payload(8, 9)]
    #[case::undersized(8, 7)]
    #[case::oversized(model::wire::MAX_FRAME + 1, model::wire::MAX_FRAME + 1)]
    fn replay_rejects_bad_tail_without_advancing(#[case] available: usize, #[case] length: usize) {
        let mut bytes = vec![0; 8 + available.max(8)];
        bytes[4..8].copy_from_slice(&8u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&(length as u32).to_le_bytes());
        let mut cursor = 0;
        let error = read_frames(
            &mut cursor,
            8 + available,
            |buf, offset| {
                buf.copy_from_slice(&bytes[offset..offset + buf.len()]);
                Ok(())
            },
            |_, next| {
                assert_eq!(next, 8);
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(cursor, 8);
    }

    #[rstest::rstest]
    fn advanced_replica_reads_only_new_frames() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let mut replica = Replica::new(&root.template)?;
        let mut start = 0;
        for byte in b'a'..=b'f' {
            writer
                .commit(Operation::Create {
                    directory: 2,
                    name: vec![byte],
                    mode: 0o644,
                    owner: None,
                })
                .unwrap();
            let bytes = writer.bytes();
            let mut read = 0;
            replica.advance(bytes.len(), 0, Versions::None, |buf, offset| {
                assert_eq!(offset, start + read);
                buf.copy_from_slice(&bytes[offset..offset + buf.len()]);
                read += buf.len();
                Ok(())
            })?;
            assert_eq!(read, bytes.len() - start);
            start = bytes.len();
        }
        Ok(())
    }
    #[rstest::rstest]
    fn retired_tree_failure_cannot_uncommit_a_batch() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let window = Arc::new(tempfile::tempfile()?);
        for (i, &name) in b"abc".iter().enumerate() {
            writer
                .commit(Operation::Mkdir {
                    directory: 2,
                    name: vec![name],
                    mode: 0o750,
                    owner: None,
                })
                .unwrap();
            window.write_all_at(writer.bytes(), 4096)?;
            window.write_all_at(&(writer.bytes().len() as u64).to_le_bytes(), 0)?;
            if i == 1 {
                let state = root.cursor.lock().unwrap();
                let retired_slot = state.active.as_ref().unwrap().upper();
                fs::rename(&retired_slot, retired_slot.with_file_name("unavailable"))?;
            }
            commit(&root, &window)?;
            assert_eq!(fs::read_dir(&root.target)?.count(), i + 1);
            let mut state = root.cursor.lock().unwrap();
            assert_eq!(state.end, writer.bytes().len());
            if i == 1 {
                assert!(state.wait_for_spare(REFRESH_TIMEOUT)?.is_none());
            }
        }
        Ok(())
    }

    #[rstest::rstest]
    #[case::changed_batch(false)]
    #[case::cleanup(true)]
    fn pending_refresh_allows_unchanged_sync_and_serializes_reuse(
        #[case] cleanup: bool,
    ) -> io::Result<()> {
        use std::{sync::mpsc, time::Duration};
        let timeout = Duration::from_secs(5);
        let (_temp, root, mut writer) = fixture()?;
        let target = root.target.clone();
        let scratch = root.template.scratch.path().to_owned();
        let window = Arc::new(tempfile::tempfile()?);
        let mut append = |name: &[u8]| -> io::Result<()> {
            writer
                .commit(Operation::Mkdir {
                    directory: 2,
                    name: name.to_vec(),
                    mode: 0o755,
                    owner: None,
                })
                .unwrap();
            window.write_all_at(writer.bytes(), 4096)?;
            window.write_all_at(&(writer.bytes().len() as u64).to_le_bytes(), 0)
        };
        append(b"first")?;
        commit(&root, &window)?;
        let (release, gate) = mpsc::channel();
        {
            let mut state = root.cursor.lock().unwrap();
            let worker = state.refresh.take().unwrap();
            state.refresh = Some(spawn_refresh(move || {
                gate.recv_timeout(timeout).expect("refresh gate timed out");
                worker.recv_timeout(timeout).unwrap()
            })?);
        }
        commit(&root, &window)?;
        assert!(root.cursor.lock().unwrap().refresh.is_some());
        append(b"next")?;
        let (started, entered) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                started.send(()).unwrap();
                let result = if cleanup {
                    root.cleanup();
                    Ok(())
                } else {
                    commit(&root, &window)
                };
                done.send(result).unwrap();
            });
            entered.recv_timeout(timeout).unwrap();
            assert!(matches!(
                finished.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            assert!(target.join("first").is_dir());
            assert!(!target.join("next").exists());
            assert!(scratch.is_dir());
            release.send(()).unwrap();
            finished.recv_timeout(timeout).unwrap()
        })?;
        assert_eq!(target.join("next").is_dir(), !cleanup);
        assert_eq!(scratch.is_dir(), !cleanup);
        Ok(())
    }

    #[rstest::rstest]
    fn moving_an_opaque_subtree_between_work_and_upper_updates_markers() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let window = Arc::new(tempfile::tempfile()?);
        let publish = |bytes: &[u8]| -> io::Result<()> {
            window.write_all_at(bytes, 4096)?;
            window.write_all_at(&(bytes.len() as u64).to_le_bytes(), 0)?;
            commit(&root, &window)
        };
        writer
            .commit(Operation::Mkdir {
                directory: 3,
                name: b"dir".to_vec(),
                mode: 0o555,
                owner: None,
            })
            .unwrap();
        writer
            .commit(Operation::Whiteout {
                directory: 4,
                name: b"old".to_vec(),
            })
            .unwrap();
        writer
            .commit(Operation::DirectoryXattr {
                directory: 4,
                name: b"user.overlay.opaque".to_vec(),
                value: Some(b"y".to_vec()),
            })
            .unwrap();
        publish(writer.bytes())?;
        for (from, to) in [(3, 2), (2, 3), (3, 2)] {
            writer
                .commit(Operation::Rename {
                    from_directory: from,
                    from: b"dir".to_vec(),
                    to_directory: to,
                    to: b"dir".to_vec(),
                    replace: false,
                    whiteout: None,
                })
                .unwrap();
            publish(writer.bytes())?;
            for name in [".wh.old", ".wh..wh..opq"] {
                assert_eq!(root.target.join("dir").join(name).try_exists()?, to == 2);
            }
        }
        writer
            .commit(Operation::Unlink {
                directory: 4,
                name: b"old".to_vec(),
            })
            .unwrap();
        writer
            .commit(Operation::DirectoryXattr {
                directory: 4,
                name: b"user.overlay.opaque".to_vec(),
                value: None,
            })
            .unwrap();
        publish(writer.bytes())?;
        assert_eq!(fs::read_dir(root.target.join("dir"))?.count(), 0);
        Ok(())
    }
}
