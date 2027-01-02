//! Owned stage persistence. The supervisor must hold its stage lease and stop
//! all writers before sealing. A seal is a completion boundary, not a snapshot
//! of an upper that continues to change; live checkpoints seal their own copy.
use crate::apply::baseline::Workspace;
#[cfg(test)]
use crate::load_preimages;
use crate::{apply::ChangeSet, preimage_journal_is_complete};
use pvisor_core::overlay::PathPreimage;
pub use pvisor_core::overlay::{StageDurability, StageRecording};
use pvisor_core::persistence::Persistence;
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[cfg(feature = "lsm-stage")]
pub mod lsm;

/// Copy the original first observations of a sealed project into a private
/// branch seed. The caller holds the stopped source lease; never refresh
/// fingerprints from a host project that may have changed since launch.
#[cfg(feature = "lsm-stage")]
pub fn export_observations(journal: &Path, seed: &Path) -> io::Result<()> {
    let (_, workspace) = check_sealed(journal, None)?;
    crate::preimage_log::PreimageLog::seed(seed, workspace.into_observations())
}

/// Freeze first observations under the launch owner's exclusive lease, after
/// capture and sync but before exposing the immutable lower to a WAL writer.
/// Not a stage seal or authorization to apply the active proposal.
#[cfg(feature = "lsm-stage")]
pub fn freeze_observations(journal: &Path, seed: &Path) -> io::Result<()> {
    require_persistent(journal)?;
    crate::preimage_log::PreimageLog::seed(seed, validate_journal(journal, None)?)
}

/// Populate a fresh compact journal under the new execution's exclusive lease.
/// On failure the caller must not launch the child or publish its stage.
#[cfg(feature = "lsm-stage")]
pub fn inherit_observations(seed: &Path, journal: &Path) -> io::Result<()> {
    use crate::preimage_log::PreimageLog;
    if !crate::core::compact_preimages(journal)? || has_seal(journal)? {
        return Err(invalid("expected a fresh compact branch journal"));
    }
    let mut log = PreimageLog::open(&journal.join(crate::core::PREIMAGE_LOG_NAME))?;
    if !log.observations()?.is_empty() {
        return Err(invalid("branch journal already contains observations"));
    }
    for entry in PreimageLog::read_complete(seed)? {
        log.publish_observation(&entry.relative_path(), false, entry.state)?;
    }
    log.sync_all()
}

const POLICY: &str = "durability-v1";
const SNAPSHOT: &str = "workspace-v1";
const SEAL: &str = "sealed-v1";
const SEALED: &[u8] = b"pvisor.stage.changeset/1\n";
const VOLATILE: &str = "completed-volatile-v1";
const COMPLETED_VOLATILE: &[u8] = b"pvisor.stage.completed-volatile/1\n";

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn open(path: &Path, directory: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(
            libc::O_NOFOLLOW | libc::O_NONBLOCK | if directory { libc::O_DIRECTORY } else { 0 },
        )
        .open(path)
}

// The policy inode survives atomic replacement of the workspace manifest.
pub(crate) fn lock_writer(journal: &Path) -> io::Result<File> {
    let file = open(&journal.join(POLICY), false)?;
    fs2::FileExt::try_lock_exclusive(&file)?;
    Ok(file)
}

/// Read an existing stage policy. Missing or invalid metadata is an error.
pub fn policy(journal: &Path) -> io::Result<StageDurability> {
    settings(journal).map(|(durability, _)| durability)
}

/// Recording policy bound atomically to durability before writers start.
pub fn recording(journal: &Path) -> io::Result<StageRecording> {
    settings(journal).map(|(_, recording)| recording)
}

pub(crate) fn settings(journal: &Path) -> io::Result<(StageDurability, StageRecording)> {
    let mut file = open(journal, true)
        .and_then(|_| open(&journal.join(POLICY), false))
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => {
                invalid("STAGE_INCOMPLETE: missing stage journal or durability policy")
            }
            _ => error,
        })?;
    use std::io::Read;
    if !file.metadata()?.is_file() {
        return Err(invalid("stage policy must be a regular file"));
    }
    let mut bytes = Vec::new();
    file.by_ref().take(128).read_to_end(&mut bytes)?;
    match bytes.as_slice() {
        b"pvisor.stage.checkpoint/1\n" => Ok((StageDurability::Checkpoint, StageRecording::On)),
        b"pvisor.stage.strict/1\n" => Ok((StageDurability::Strict, StageRecording::On)),
        b"pvisor.stage.ephemeral/1\n" => Ok((StageDurability::Ephemeral, StageRecording::On)),
        b"pvisor.stage.ephemeral-unrecorded/1\n" => {
            Ok((StageDurability::Ephemeral, StageRecording::Off))
        }
        _ => Err(invalid("unsupported stage durability policy")),
    }
}

/// Create a fresh journal before admitting writers. The caller owns the
/// stage exclusively. Use [resume] for an existing sealed checkpoint.
///
/// ```
/// use std::{fs, path::Path};
/// use pvisor_overlay_core::{OverlayCore, stage::{self, StageDurability}};
///
/// let root = tempfile::tempdir()?;
/// let journal = root.path().join("journal");
/// let upper = root.path().join("upper");
/// let lower = root.path().join("lower");
/// fs::create_dir(&lower)?;
/// fs::write(lower.join("file"), b"original")?;
/// stage::begin(&journal, StageDurability::Ephemeral)?;
/// let core = OverlayCore::new_with_exclusions_and_preimages(
///     vec![lower], upper.clone(), None, vec![], Some(journal.clone()),
/// )?;
/// fs::write(core.copy_up(Path::new("file"))?, b"staged")?;
/// drop(core);
/// assert!(stage::require_sealed(&journal).is_err());
/// stage::complete(&upper, &journal)?;
/// assert_eq!(fs::read(upper.join("file"))?, b"staged");
/// assert!(stage::require_persistent(&journal).is_err());
/// assert!(stage::require_sealed(&journal).is_err());
/// assert!(stage::begin(&journal, StageDurability::Strict).is_err());
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn begin(journal: &Path, durability: StageDurability) -> io::Result<()> {
    begin_with_recording(journal, durability, StageRecording::On)
}

/// Admit a fresh stage with explicit recording. Off requires ephemeral and a
/// fresh metadata directory. Retain this directory in host/VM configurations:
/// it carries lifecycle and checkpoint prohibitions even without a journal.
pub fn begin_with_recording(
    journal: &Path,
    durability: StageDurability,
    recording: StageRecording,
) -> io::Result<()> {
    recording.validate(durability).map_err(invalid)?;
    let parent = journal
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    fs::create_dir(journal)?;
    Persistence::atomic_write(
        &journal.join(POLICY),
        policy_bytes(durability, recording),
        0o600,
    )
    .map_err(io::Error::other)?;
    open(parent, true)?.sync_all()
}

fn policy_bytes(durability: StageDurability, recording: StageRecording) -> &'static [u8] {
    match durability {
        StageDurability::Checkpoint => b"pvisor.stage.checkpoint/1\n",
        StageDurability::Strict => b"pvisor.stage.strict/1\n",
        StageDurability::Ephemeral if recording == StageRecording::Off => {
            b"pvisor.stage.ephemeral-unrecorded/1\n"
        }
        StageDurability::Ephemeral => b"pvisor.stage.ephemeral/1\n",
    }
}

/// Reopen a sealed persistent stage for an exclusive writer. Validate the
/// original settings and all journal data before consuming its seal.
/// The upper must be a sibling named `upper`. Retry interrupted materialization
/// while the seal exists. After seal removal, an interrupted writer needs a
/// checkpoint restore or discard.
pub fn resume(
    journal: &Path,
    durability: StageDurability,
    recording: StageRecording,
) -> io::Result<()> {
    let stage = journal
        .parent()
        .ok_or_else(|| invalid("missing stage parent"))?;
    resume_at(&stage.join("upper"), journal, durability, recording)
}

/// Resume a workspace with an explicitly owned upper, including custom backing paths.
/// Hold the exclusive stage lease through materialization and writer construction.
/// Retry an interrupted projection with the same paths before exposing a writer.
pub fn resume_at(
    upper: &Path,
    journal: &Path,
    durability: StageDurability,
    recording: StageRecording,
) -> io::Result<()> {
    if settings(journal)? != (durability, recording) {
        return Err(invalid("cannot change an existing stage's policy"));
    }
    let (changes, observations) = check_sealed(journal, None)?;
    let snapshot = observations.is_snapshot();
    crate::apply::workspace::prepare_writer(upper, journal, changes, observations)
        .map_err(io::Error::other)?;
    if snapshot {
        let Some((mut workspace, Some(set))) = read_snapshot(journal)? else {
            return Err(invalid("workspace seal changed during resume"));
        };
        workspace.activate(&set);
        return write_snapshot(journal, &workspace, None);
    }
    fs::remove_file(journal.join(SEAL))?;
    // Remove the old acknowledgement durably before any writer is exposed.
    open(journal, true)?.sync_all()
}

/// Require a durable stage completion. Ephemeral stages are never accepted,
/// even if a seal file is present; their policy cannot be upgraded by reopening.
pub fn require_sealed(journal: &Path) -> io::Result<()> {
    check_sealed(journal, None).map(drop)
}

pub(crate) fn check_sealed(
    journal: &Path,
    apply_log_end: Option<u64>,
) -> io::Result<(ChangeSet, Workspace)> {
    require_persistent(journal)?;
    if let Some((mut workspace, seal)) = read_snapshot(journal)? {
        if apply_log_end.is_some() {
            return Err(invalid("unexpected apply log"));
        }
        let changes =
            seal.ok_or_else(|| invalid("STAGE_INCOMPLETE: unsealed snapshot workspace"))?;
        workspace.restore(Some(&changes))?;
        return Ok((changes, workspace));
    }
    let changes: ChangeSet = read_manifest(journal, SEAL)?.ok_or_else(|| invalid(
            "STAGE_INCOMPLETE: no durable stage completion; restore a committed checkpoint or discard this stage",
        ))?;
    let observations = Workspace::recorded(validate_journal(journal, apply_log_end)?);
    changes
        .verify_baseline(&observations)
        .map_err(io::Error::other)?;
    Ok((changes, observations))
}

pub(crate) fn has_seal(journal: &Path) -> io::Result<bool> {
    if let Some((_, seal)) = read_snapshot(journal)? {
        return Ok(seal.is_some());
    }
    match fs::symlink_metadata(journal.join(SEAL)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) fn read_changeset(journal: &Path) -> io::Result<Option<ChangeSet>> {
    if let Some((_, seal)) = read_snapshot(journal)? {
        return Ok(seal);
    }
    read_manifest(journal, SEAL)
}

pub(crate) fn read_snapshot(journal: &Path) -> io::Result<Option<(Workspace, Option<ChangeSet>)>> {
    let Some((mut workspace, seal)) =
        read_manifest::<(Workspace, Option<ChangeSet>)>(journal, SNAPSHOT)?
    else {
        return Ok(None);
    };
    workspace.validate_source(journal)?;
    require_absent(
        journal,
        &[
            SEAL,
            "entries",
            "complete-v1",
            crate::core::PREIMAGE_LOG_NAME,
        ],
    )?;
    Ok(Some((workspace, seal)))
}

pub(crate) fn write_snapshot(
    journal: &Path,
    workspace: &Workspace,
    seal: Option<&ChangeSet>,
) -> io::Result<()> {
    Persistence::atomic_write(
        &journal.join(SNAPSHOT),
        &seal_bytes(&(workspace, seal))?,
        0o600,
    )
    .map_err(io::Error::other)
}

fn read_manifest<T: serde::de::DeserializeOwned>(
    journal: &Path,
    name: &str,
) -> io::Result<Option<T>> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = match open(&journal.join(name), false) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(invalid("stage completion marker must be a regular file"));
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    let (digest, body) = data
        .strip_prefix(SEALED)
        .and_then(|b| b.split_at_checked(32))
        .ok_or_else(|| invalid("invalid stage completion marker"))?;
    if Sha256::digest(body)[..] != *digest {
        return Err(invalid("corrupt sealed changeset"));
    }
    serde_json::from_slice(body)
        .map(Some)
        .map_err(|_| invalid("invalid sealed changeset"))
}

pub(crate) fn admits_writes(journal: &Path, durability: StageDurability) -> io::Result<bool> {
    if durability == StageDurability::Ephemeral {
        return match open(&journal.join(VOLATILE), false) {
            Ok(mut file) => {
                use std::io::Read;
                let mut bytes = Vec::new();
                file.by_ref().take(128).read_to_end(&mut bytes)?;
                if !file.metadata()?.is_file() || bytes != COMPLETED_VOLATILE {
                    return Err(invalid("invalid volatile stage completion marker"));
                }
                Ok(false)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
        };
    }
    if has_seal(journal)? {
        require_sealed(journal)?;
        return Ok(false);
    }
    Ok(true)
}

/// Reject operations requiring durable or reusable backing before side effects.
/// Missing or corrupt metadata fails admission.
pub fn require_persistent(journal: &Path) -> io::Result<()> {
    if policy(journal)? == StageDurability::Ephemeral {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "EPHEMERAL_STAGE: apply, checkpoint and stage reuse require checkpoint or strict durability",
        ));
    }
    Ok(())
}

/// Finish an exclusively owned stage after stopping every writer. Persistent
/// modes seal normally. Ephemeral mode validates enabled observations and retains upper
/// bytes, but publishes only a volatile completion marker, never a durable seal.
/// Normal writes, explicit workload fsync and metadata/audit persistence remain.
/// On failure the stage must not be reported complete. This is not a checkpoint.
pub fn complete(upper: &Path, journal: &Path) -> io::Result<()> {
    if policy(journal)? != StageDurability::Ephemeral {
        return seal(upper, journal);
    }
    if recording(journal)? == StageRecording::Off {
        require_no_observations(journal)?;
    } else if read_snapshot(journal)?.is_none() {
        validate_journal(journal, None)?;
    }
    open(upper, true)?;
    // Keep an explicit non-durable marker. Do not publish sealed-v1 or call a
    // durable writer: normal exit is not a promise about storage after a crash.
    use std::io::Write;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(journal.join(VOLATILE))?
        .write_all(COMPLETED_VOLATILE)
}

pub(crate) fn require_no_observations(journal: &Path) -> io::Result<()> {
    require_absent(
        journal,
        &[
            SNAPSHOT,
            crate::apply::baseline::LOCAL,
            "entries",
            "complete-v1",
            crate::core::PREIMAGE_LOG_NAME,
        ],
    )
}

fn require_absent(journal: &Path, names: &[&str]) -> io::Result<()> {
    for name in names {
        match fs::symlink_metadata(journal.join(name)) {
            Ok(_) => return Err(invalid("unrecorded stage contains observation data")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn validate_journal(journal: &Path, apply_log_end: Option<u64>) -> io::Result<Vec<PathPreimage>> {
    if !preimage_journal_is_complete(journal) {
        return Err(invalid(
            "STAGE_INCOMPLETE: missing or invalid journal initialization",
        ));
    }
    open(&journal.join("entries"), true)?;
    if crate::core::compact_preimages(journal)? {
        use crate::preimage_log::PreimageLog;
        let log = journal.join(crate::core::PREIMAGE_LOG_NAME);
        if let Some(end) = apply_log_end {
            PreimageLog::recover_apply(&log, end)
        } else {
            PreimageLog::read_complete(&log)
        }
    } else if apply_log_end.is_some() {
        Err(invalid("missing compact apply log"))
    } else {
        crate::core::read_journal(journal)
    }
}

/// Persist all observations before an explicit workload fsync or snapshot.
pub fn sync_journal(journal: &Path) -> io::Result<()> {
    if recording(journal)? == StageRecording::Off {
        return require_no_observations(journal);
    }
    drain(journal).map(drop)
}

pub(crate) fn drain(journal: &Path) -> io::Result<Workspace> {
    let workspace = match read_snapshot(journal)? {
        Some((workspace, None)) => workspace,
        Some((_, Some(_))) => return Err(invalid("resume the sealed workspace before writing")),
        None => Workspace::recorded(validate_journal(journal, None)?),
    };
    sync_tree(journal, &mut HashSet::new())?;
    Ok(workspace)
}

/// Sync the journal and upper, then atomically seal a new ChangeSet generation.
/// The seal fixes classification, payload fingerprints and hardlink membership.
/// Call only with all writers stopped. A generation with apply decisions must
/// first be resumed under the exclusive lease. On failure check the seal before retrying.
/// `PVISOR_STAGE_SYNC_WORKERS=2|4|8` opts into bounded parallel upper-file
/// drains; unset or `1` retains serial traversal. Other values are errors.
/// Parallel drains join before bottom-up directory sync and seal publication.
pub fn seal(upper: &Path, journal: &Path) -> io::Result<()> {
    let workers = sync_workers(std::env::var_os("PVISOR_STAGE_SYNC_WORKERS"))?;
    seal_with_upper(upper, journal, |upper| {
        if workers == 1 {
            sync_tree(upper, &mut HashSet::new())
        } else {
            sync_upper_parallel(upper, workers, &|file, _, _| file.sync_all())
        }
    })
}

// Experimental opt-in. The default retains the original traversal, allowing a
// same-binary control. Reject typos rather than silently changing durability.
fn sync_workers(value: Option<std::ffi::OsString>) -> io::Result<usize> {
    match value.as_deref().and_then(|value| value.to_str()) {
        None if value.is_none() => Ok(1),
        Some("1") => Ok(1),
        Some("2") => Ok(2),
        Some("4") => Ok(4),
        Some("8") => Ok(8),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "PVISOR_STAGE_SYNC_WORKERS must be 1, 2, 4 or 8",
        )),
    }
}

fn seal_with_upper(
    upper: &Path,
    journal: &Path,
    sync_upper: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    require_persistent(journal)?;
    let _writer = lock_writer(journal)?;
    crate::apply::workspace::require_unbound(journal)?;
    let mut workspace = drain(journal)?;
    open(upper, true)?;
    sync_upper(upper)?;
    if let Some(parent) = upper.parent() {
        open(parent, true)?.sync_all()?;
    }
    let set = ChangeSet::capture(upper, &mut workspace).map_err(io::Error::other)?;
    if workspace.is_snapshot() {
        return write_snapshot(journal, &workspace, Some(&set));
    }
    Persistence::atomic_write(&journal.join(SEAL), &seal_bytes(&set)?, 0o600)
        .map_err(io::Error::other)
}

fn seal_bytes(set: &impl serde::Serialize) -> io::Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let body = serde_json::to_vec(set).map_err(io::Error::other)?;
    let mut seal = Vec::with_capacity(SEALED.len() + 32 + body.len());
    seal.extend_from_slice(SEALED);
    seal.extend_from_slice(&Sha256::digest(&body));
    seal.extend_from_slice(&body);
    Ok(seal)
}

// Only the enclosing directory is published. Order each private file before
// the final directory sync, including the seal.
pub(crate) fn seed(
    journal: &Path,
    policy: StageDurability,
    mut set: ChangeSet,
    workspace: Workspace,
) -> io::Result<()> {
    set.detach(&workspace)?;
    write_private(
        &journal.join(POLICY),
        policy_bytes(policy, StageRecording::On),
    )?;
    #[cfg(test)]
    crate::apply::crash_process::interrupt("journal-building");
    if workspace.is_snapshot() {
        workspace.share_index(journal)?;
        write_private(
            &journal.join(SNAPSHOT),
            &seal_bytes(&(workspace, Some(set)))?,
        )?;
    } else {
        crate::core::seed_preimages(journal, workspace.into_observations())?;
        write_private(&journal.join(SEAL), &seal_bytes(&set)?)?;
    }
    File::open(journal)?.sync_all()
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    crate::sys::order_before_publish(&file)
}

struct UpperEntry {
    path: PathBuf,
    identity: (u64, u64),
}

impl UpperEntry {
    fn open_checked(&self, directory: bool) -> io::Result<File> {
        let file = open(&self.path, directory)?;
        let metadata = file.metadata()?;
        if (metadata.dev(), metadata.ino()) != self.identity
            || if directory {
                !metadata.is_dir()
            } else {
                !metadata.is_file()
            }
        {
            return Err(invalid("stage entry changed during persistence"));
        }
        Ok(file)
    }
}

fn collect_upper(
    path: &Path,
    seen: &mut HashSet<(u64, u64)>,
    files: &mut Vec<UpperEntry>,
    directories: &mut Vec<UpperEntry>,
) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    let identity = (metadata.dev(), metadata.ino());
    let entry = UpperEntry {
        path: path.to_owned(),
        identity,
    };
    if metadata.is_dir() {
        // Validate now and again when syncing. Do not keep an FD per entry.
        entry.open_checked(true)?;
        for child in fs::read_dir(path)? {
            collect_upper(&child?.path(), seen, files, directories)?;
        }
        directories.push(entry); // Children must be durable before parents.
    } else if metadata.is_file() && seen.insert(identity) {
        files.push(entry);
    }
    // Symlinks and special files are persisted by their directory entries.
    Ok(())
}

fn sync_upper_parallel(
    upper: &Path,
    workers: usize,
    sync: &(impl Fn(&File, &Path, bool) -> io::Result<()> + Sync),
) -> io::Result<()> {
    let mut files = Vec::new();
    let mut directories = Vec::new();
    collect_upper(upper, &mut HashSet::new(), &mut files, &mut directories)?;
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        let mut error = None;
        for _ in 0..workers.min(files.len()) {
            let task = || -> io::Result<()> {
                while !failed.load(Ordering::Relaxed) {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(entry) = files.get(index) else { break };
                    let result = entry
                        .open_checked(false)
                        .and_then(|file| sync(&file, &entry.path, false));
                    if let Err(error) = result {
                        failed.store(true, Ordering::Relaxed);
                        return Err(error);
                    }
                }
                Ok(())
            };
            match std::thread::Builder::new()
                .name("stage-sync".into())
                .spawn_scoped(scope, task)
            {
                Ok(handle) => handles.push(handle),
                Err(cause) => {
                    failed.store(true, Ordering::Relaxed);
                    error = Some(cause);
                    break;
                }
            }
        }
        // Join every worker even after an error. No background writes survive
        // this boundary, and no directories/seal are committed after failure.
        for handle in handles {
            if let Err(cause) = handle
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("stage sync worker panicked")))
            {
                failed.store(true, Ordering::Relaxed);
                error.get_or_insert(cause);
            }
        }
        error.map_or(Ok(()), Err)
    })?;
    for entry in directories {
        sync(&entry.open_checked(true)?, &entry.path, true)?;
    }
    Ok(())
}

// Never open a symlink target or block on a FIFO/device. Directory fsync
// persists their entries; hard-linked regular files need only one data drain.
fn sync_tree(path: &Path, seen: &mut HashSet<(u64, u64)>) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        let directory = open(path, true)?;
        for entry in fs::read_dir(path)? {
            sync_tree(&entry?.path(), seen)?;
        }
        directory.sync_all()
    } else if metadata.is_file() && seen.insert((metadata.dev(), metadata.ino())) {
        let file = open(path, false)?;
        if !file.metadata()?.is_file() {
            return Err(invalid("stage entry changed during persistence"));
        }
        file.sync_all()
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OverlayCore, OverlayLayout, apply::apply_overlay, fingerprint_at};
    use pvisor_core::overlay::{OverlayRecord, OverlayState, OverlayUpper};

    #[rstest::rstest]
    fn ephemeral_completion_retains_bytes_but_cannot_seal_apply_or_reuse(
        #[values(StageRecording::On, StageRecording::Off)] recording: StageRecording,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let (core, mut record) =
            fixture_with_recording(temp.path(), StageDurability::Ephemeral, recording);
        fs::write(core.copy_up(Path::new("value")).unwrap(), b"staged").unwrap();
        // Explicit workload journal synchronization still works in this mode.
        core.sync_preimages().unwrap();
        drop(core);
        let journal = temp.path().join("preimages");
        assert!(admits_writes(&journal, StageDurability::Ephemeral).unwrap());
        assert!(require_sealed(&journal).is_err());
        // A durable seal must fail before invoking the upper sync callback.
        let error = seal_with_upper(record.upper.path(), &journal, |_| {
            panic!("ephemeral stage must not enter durable sealing")
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        complete(record.upper.path(), &journal).unwrap();
        assert_eq!(
            fs::read(record.upper.path().join("value")).unwrap(),
            b"staged"
        );
        assert_eq!(fs::read(record.target.join("value")).unwrap(), b"original");
        assert_eq!(
            load_preimages(&journal).unwrap().len(),
            usize::from(recording == StageRecording::On)
        );
        assert!(!journal.join(SEAL).exists());
        assert_eq!(
            fs::read(journal.join(VOLATILE)).unwrap(),
            COMPLETED_VOLATILE
        );
        assert!(!admits_writes(&journal, StageDurability::Ephemeral).unwrap());
        assert!(
            apply_overlay(&mut record)
                .unwrap_err()
                .to_string()
                .contains("EPHEMERAL_STAGE")
        );
        for mode in [
            StageDurability::Ephemeral,
            StageDurability::Checkpoint,
            StageDurability::Strict,
        ] {
            assert!(begin(&journal, mode).is_err());
        }
        // Neither a forged/stale seal nor a clean process reopen upgrades it.
        fs::write(journal.join(SEAL), SEALED).unwrap();
        assert!(require_sealed(&journal).is_err());
        let reopened = OverlayCore::open_existing(
            vec![record.target.clone()],
            record.upper.upper_dir.clone(),
            Some(record.upper.work_dir.clone()),
            vec![],
            Some(journal),
        )
        .unwrap();
        assert_eq!(
            reopened
                .copy_up(Path::new("value"))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EROFS)
        );
    }

    #[test]
    fn ephemeral_completion_rejects_corruption_and_unsafe_markers() {
        use std::io::Write;
        for corrupt_log in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let (core, record) = fixture(temp.path(), StageDurability::Ephemeral);
            core.observe_read(Path::new("value")).unwrap();
            drop(core);
            let journal = temp.path().join("preimages");
            if corrupt_log {
                OpenOptions::new()
                    .append(true)
                    .open(journal.join(crate::core::PREIMAGE_LOG_NAME))
                    .unwrap()
                    .write_all(b"PVR2")
                    .unwrap();
            } else {
                fs::remove_file(journal.join("complete-v1")).unwrap();
            }
            assert!(complete(record.upper.path(), &journal).is_err());
            assert!(!journal.join(VOLATILE).exists());
            assert!(!journal.join(SEAL).exists());
        }
        let temp = tempfile::tempdir().unwrap();
        let (core, record) = fixture(temp.path(), StageDurability::Ephemeral);
        drop(core);
        let journal = temp.path().join("preimages");
        let outside = temp.path().join("outside");
        fs::write(&outside, b"untouched").unwrap();
        std::os::unix::fs::symlink(&outside, journal.join(VOLATILE)).unwrap();
        assert!(complete(record.upper.path(), &journal).is_err());
        assert!(admits_writes(&journal, StageDurability::Ephemeral).is_err());
        assert_eq!(fs::read(outside).unwrap(), b"untouched");
    }

    #[test]
    fn ordinary_completion_still_seals_and_ephemeral_cannot_adopt_legacy() {
        for durability in [StageDurability::Checkpoint, StageDurability::Strict] {
            let temp = tempfile::tempdir().unwrap();
            let (core, record) = fixture(temp.path(), durability);
            drop(core);
            let journal = temp.path().join("preimages");
            complete(record.upper.path(), &journal).unwrap();
            require_sealed(&journal).unwrap();
            assert!(!journal.join(VOLATILE).exists());
        }
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("entries")).unwrap();
        assert!(begin(temp.path(), StageDurability::Ephemeral).is_err());
        assert!(policy(temp.path()).is_err());
    }

    #[rstest::rstest]
    #[case::default(None, 1)]
    #[case::serial(Some("1"), 1)]
    #[case::two(Some("2"), 2)]
    #[case::four(Some("4"), 4)]
    #[case::eight(Some("8"), 8)]
    fn worker_configuration_accepts_bounded_counts(
        #[case] input: Option<&str>,
        #[case] expected: usize,
    ) {
        assert_eq!(sync_workers(input.map(Into::into)).unwrap(), expected);
    }

    #[rstest::rstest]
    fn worker_configuration_rejects_invalid_counts(
        #[values("", "0", "3", "9", "-1", "unlimited")] input: &str,
    ) {
        assert!(sync_workers(Some(input.into())).is_err());
    }

    #[test]
    fn parallel_sync_is_bounded_deduplicates_and_orders_directories_after_files() {
        use std::sync::{Barrier, Mutex};
        let temp = tempfile::tempdir().unwrap();
        let upper = temp.path().join("upper");
        fs::create_dir_all(upper.join("child/grandchild")).unwrap();
        for index in 0..8 {
            fs::write(upper.join(format!("child/grandchild/{index}")), b"payload").unwrap();
        }
        fs::hard_link(upper.join("child/grandchild/0"), upper.join("alias")).unwrap();
        std::os::unix::fs::symlink("/does-not-exist", upper.join("symlink")).unwrap();
        let fifo =
            std::ffi::CString::new(upper.join("fifo").as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let first_wave = Barrier::new(4);
        let started = AtomicUsize::new(0);
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let completed = AtomicUsize::new(0);
        let directories = Mutex::new(Vec::new());
        sync_upper_parallel(&upper, 4, &|file, path, directory| {
            if directory {
                assert_eq!(completed.load(Ordering::SeqCst), 8);
                assert_eq!(active.load(Ordering::SeqCst), 0);
                directories.lock().unwrap().push(path.to_owned());
            } else {
                let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(count, Ordering::SeqCst);
                if started.fetch_add(1, Ordering::SeqCst) < 4 {
                    first_wave.wait();
                }
            }
            file.sync_all()?;
            if !directory {
                active.fetch_sub(1, Ordering::SeqCst);
                completed.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(started.load(Ordering::SeqCst), 8);
        assert_eq!(peak.load(Ordering::SeqCst), 4);
        assert_eq!(
            *directories.lock().unwrap(),
            vec![upper.join("child/grandchild"), upper.join("child"), upper]
        );
    }

    #[test]
    fn parallel_file_error_joins_workers_and_never_syncs_directories_or_seals() {
        use std::sync::Barrier;
        let temp = tempfile::tempdir().unwrap();
        let (core, record) = fixture(temp.path(), StageDurability::Checkpoint);
        for index in 0..4 {
            fs::write(record.upper.path().join(index.to_string()), b"payload").unwrap();
        }
        drop(core);
        let journal = temp.path().join("preimages");
        let barrier = Barrier::new(4);
        let joined_work = AtomicUsize::new(0);
        let directories = AtomicUsize::new(0);
        let result = seal_with_upper(record.upper.path(), &journal, |upper| {
            sync_upper_parallel(upper, 4, &|file, path, directory| {
                if directory {
                    directories.fetch_add(1, Ordering::SeqCst);
                    return file.sync_all();
                }
                barrier.wait();
                let result = if path.file_name().unwrap() == "0" {
                    Err(io::Error::from_raw_os_error(libc::EIO))
                } else {
                    file.sync_all()
                };
                joined_work.fetch_add(1, Ordering::SeqCst);
                result
            })
        });
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
        assert_eq!(joined_work.load(Ordering::SeqCst), 4);
        assert_eq!(directories.load(Ordering::SeqCst), 0);
        assert!(!journal.join(SEAL).exists());
        assert!(require_sealed(&journal).is_err());
    }

    #[rstest::rstest]
    fn parallel_directory_failure_or_worker_panic_never_publishes_seal(
        #[values(false, true)] panic_worker: bool,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let (core, record) = fixture(temp.path(), StageDurability::Checkpoint);
        fs::write(record.upper.path().join("payload"), b"data").unwrap();
        drop(core);
        let journal = temp.path().join("preimages");
        let result = seal_with_upper(record.upper.path(), &journal, |upper| {
            sync_upper_parallel(upper, 2, &|file, _, directory| {
                assert!(!panic_worker, "injected worker panic");
                if directory {
                    Err(io::Error::from_raw_os_error(libc::EIO))
                } else {
                    file.sync_all()
                }
            })
        });
        assert!(result.is_err());
        assert!(!journal.join(SEAL).exists());
        assert!(resume(&journal, StageDurability::Checkpoint, StageRecording::On).is_err());
    }

    #[rstest::rstest]
    fn parallel_seal_supports_empty_uppers_and_both_durability_modes(
        #[values(StageDurability::Strict, StageDurability::Checkpoint)] durability: StageDurability,
        #[values(false, true)] populated: bool,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let (core, record) = fixture(temp.path(), durability);
        if populated {
            fs::write(core.copy_up(Path::new("value")).unwrap(), b"staged").unwrap();
        }
        drop(core);
        let journal = temp.path().join("preimages");
        seal_with_upper(record.upper.path(), &journal, |upper| {
            sync_upper_parallel(upper, 4, &|file, _, _| file.sync_all())
        })
        .unwrap();
        require_sealed(&journal).unwrap();
    }

    #[test]
    fn parallel_inventory_rejects_inode_replacement_before_sync() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("value");
        fs::write(&path, b"original").unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        let entry = UpperEntry {
            path: path.clone(),
            identity: (metadata.dev(), metadata.ino()),
        };
        fs::rename(&path, temp.path().join("old")).unwrap();
        fs::write(&path, b"replacement").unwrap();
        assert!(entry.open_checked(false).is_err());
    }

    fn fixture(root: &Path, durability: StageDurability) -> (OverlayCore, OverlayRecord) {
        fixture_with_recording(root, durability, StageRecording::On)
    }

    fn fixture_with_recording(
        root: &Path,
        durability: StageDurability,
        recording: StageRecording,
    ) -> (OverlayCore, OverlayRecord) {
        let target = root.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("value"), b"original").unwrap();
        let journal = root.join("preimages");
        begin_with_recording(&journal, durability, recording).unwrap();
        let core = OverlayCore::new_for_layout_with_compact_preimages(
            OverlayLayout::new(vec![target.clone()], target.clone()).unwrap(),
            root.join("upper"),
            Some(root.join("work")),
            vec![],
            Some(journal),
        )
        .unwrap();
        let record = OverlayRecord {
            id: "boundary".into(),
            generation: 0,
            target,
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: root.join("upper"),
                work_dir: root.join("work"),
            },
            merged_dir: root.join("merged"),
            stage_dir: root.to_owned(),
            excluded_paths: vec![],
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        (core, record)
    }

    #[rstest::rstest]
    fn apply_requires_a_seal_and_preserves_exact_content_conflicts_in_both_modes(
        #[values(StageDurability::Checkpoint, StageDurability::Strict)] durability: StageDurability,
        #[values(false, true)] external_edit: bool,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let (core, mut record) = fixture(temp.path(), durability);
        let original = fingerprint_at(&record.target, Path::new("value")).unwrap();
        core.observe_read(Path::new("value")).unwrap();
        if external_edit {
            fs::write(record.target.join("value"), b"external").unwrap();
        }
        fs::write(core.copy_up(Path::new("value")).unwrap(), b"staged").unwrap();
        drop(core);
        let journal = temp.path().join("preimages");
        assert_eq!(load_preimages(&journal).unwrap()[0].state, original);
        assert!(
            apply_overlay(&mut record)
                .unwrap_err()
                .to_string()
                .contains("STAGE_INCOMPLETE")
        );
        seal(record.upper.path(), &journal).unwrap();
        require_sealed(&journal).unwrap();
        if external_edit {
            assert!(apply_overlay(&mut record).is_err());
            assert_eq!(fs::read(record.target.join("value")).unwrap(), b"external");
        } else {
            apply_overlay(&mut record).unwrap();
            assert_eq!(fs::read(record.target.join("value")).unwrap(), b"staged");
            apply_overlay(&mut record).unwrap();
        }
    }

    #[test]
    fn interrupted_stages_cannot_be_reopened_as_completed_and_reuse_removes_the_seal() {
        let temp = tempfile::tempdir().unwrap();
        let (core, record) = fixture(temp.path(), StageDurability::Checkpoint);
        fs::write(core.copy_up(Path::new("value")).unwrap(), b"staged").unwrap();
        drop(core);
        let journal = temp.path().join("preimages");
        assert!(resume(&journal, StageDurability::Checkpoint, StageRecording::On).is_err());
        seal(record.upper.path(), &journal).unwrap();
        let reopened = OverlayCore::open_existing(
            vec![record.target.clone()],
            record.upper.upper_dir.clone(),
            Some(record.upper.work_dir.clone()),
            vec![],
            Some(journal.clone()),
        )
        .unwrap();
        assert_eq!(
            reopened
                .copy_up(Path::new("value"))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EROFS)
        );
        drop(reopened);
        assert!(resume(&journal, StageDurability::Strict, StageRecording::On).is_err());
        require_sealed(&journal).unwrap();
        resume(&journal, StageDurability::Checkpoint, StageRecording::On).unwrap();
        assert!(!journal.join(SEAL).exists());
        assert!(require_sealed(&journal).is_err());
    }

    #[test]
    fn seal_rejects_truncated_or_corrupt_logs_without_repair_or_acknowledgement() {
        use std::io::Write;
        for corruption in [b"PVR2".as_slice(), b"bad-header".as_slice()] {
            let temp = tempfile::tempdir().unwrap();
            let (core, record) = fixture(temp.path(), StageDurability::Checkpoint);
            core.observe_read(Path::new("value")).unwrap();
            drop(core);
            let journal = temp.path().join("preimages");
            let log = journal.join(crate::core::PREIMAGE_LOG_NAME);
            OpenOptions::new()
                .append(true)
                .open(&log)
                .unwrap()
                .write_all(corruption)
                .unwrap();
            let before = fs::read(&log).unwrap();
            assert!(seal(record.upper.path(), &journal).is_err());
            assert_eq!(fs::read(log).unwrap(), before);
            assert!(!journal.join(SEAL).exists());
            assert!(resume(&journal, StageDurability::Checkpoint, StageRecording::On).is_err());
        }
    }

    #[test]
    fn persistence_failure_does_not_publish_completion_and_symlinks_are_not_followed() {
        let temp = tempfile::tempdir().unwrap();
        let (core, record) = fixture(temp.path(), StageDurability::Checkpoint);
        drop(core);
        let journal = temp.path().join("preimages");
        assert!(seal(&temp.path().join("missing-upper"), &journal).is_err());
        assert!(!journal.join(SEAL).exists());
        let outside = temp.path().join("outside");
        fs::write(&outside, b"external data").unwrap();
        std::os::unix::fs::symlink(&outside, record.upper.path().join("link")).unwrap();
        seal(record.upper.path(), &journal).unwrap();
        assert_eq!(fs::read(outside).unwrap(), b"external data");
        fs::remove_file(journal.join(SEAL)).unwrap();
        std::os::unix::fs::symlink(temp.path().join("outside"), journal.join(SEAL)).unwrap();
        assert!(require_sealed(&journal).is_err());
        assert!(resume(&journal, StageDurability::Checkpoint, StageRecording::On).is_err());
        fs::write(journal.join(POLICY), b"unknown version").unwrap();
        assert!(policy(&journal).is_err());
    }

    #[rstest::rstest]
    fn lost_stage_metadata_cannot_authorize_deletion(
        #[values(StageDurability::Checkpoint, StageDurability::Strict)] durability: StageDurability,
        #[values(true, false)] lose_directory: bool,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let (core, mut record) = fixture(temp.path(), durability);
        core.remove(Path::new("value"), false).unwrap();
        drop(core);
        let journal = temp.path().join("preimages");
        complete(record.upper.path(), &journal).unwrap();
        let target = record.target.join("value");
        fs::write(&target, b"external").unwrap();
        let missing = if lose_directory {
            journal.clone()
        } else {
            journal.join(POLICY)
        };
        fs::rename(missing, temp.path().join("aside")).unwrap();
        assert!(require_sealed(&journal).is_err());
        assert!(apply_overlay(&mut record).is_err());
        assert_eq!(fs::read(target).unwrap(), b"external");
        assert!(resume(&journal, durability, StageRecording::On).is_err());
        assert_eq!(journal.exists(), !lose_directory);
    }

    #[test]
    fn absent_or_uninitialized_journal_never_authorizes_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let journal = temp.path().join("custom-journal");
        for _ in 0..2 {
            assert!(policy(&journal).is_err());
            assert!(recording(&journal).is_err());
            assert!(require_persistent(&journal).is_err());
            assert!(require_sealed(&journal).is_err());
            assert!(seal(temp.path(), &journal).is_err());
            assert!(resume(&journal, StageDurability::Strict, StageRecording::On).is_err());
            assert!(!journal.join(POLICY).exists());
            fs::create_dir_all(journal.join("entries")).unwrap();
        }
        assert!(resume(&journal, StageDurability::Checkpoint, StageRecording::On).is_err());
    }
}
