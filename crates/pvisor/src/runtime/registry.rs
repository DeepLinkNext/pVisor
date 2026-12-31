//! Durable Run identity, project association, and liveness metadata.
use super::completion::{Completion, Observation};
use super::execution::ExecutionRecordState;

use super::overlay::{OverlayRecord, load_overlay_record};
#[cfg(test)]
#[path = "../../../../tests/crash_process.rs"]
pub(super) mod crash_process;
use anyhow::Context;
use pvisor_core::persistence::Persistence;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[cfg(test)]
use pvisor_core::overlay::OverlayStatus as ControlOverlayStatus;
use pvisor_core::{ExecutorIdentity, ExecutorPlan, ResourceLimits};

pub const EXECUTION_RECORD_FILENAME: &str = "run.json";
pub(crate) const EXECUTION_RECORD_SCHEMA_VERSION: u32 = 3;
pub const LEASE_FILENAME: &str = "lease.lock";
pub(super) const LEASE_IDENTITY: &[u8] = b"pvisor-run-lease/v1\n";
pub fn default_session_home() -> PathBuf {
    if let Some(root) = std::env::var_os("PVISOR_RUN_HOME") {
        return PathBuf::from(root);
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".pvisor").join("runs");
    }
    std::env::temp_dir().join("pvisor-runs")
}

/// Provenance for a Run started from a logical or full execution checkpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLineage {
    #[serde(rename = "parent_run_id")]
    pub parent_session_id: String,
    pub checkpoint_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnvironmentProjection {
    #[serde(default)]
    pub inherits_host: bool,
    #[serde(default)]
    pub projected_keys: Vec<String>,
    #[serde(default)]
    pub runtime_injected_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionRecord {
    pub schema_version: u32,
    /// Required version of the receipt binding the result to the Bundle.
    pub completion_protocol: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_control: Option<super::host_transport::LiveControlRecord>,
    #[serde(rename = "run_id")]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "parent_run_id")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(rename = "session_id")]
    pub owner_session_id: String,
    pub agent: String,
    pub pid: u32,
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<ExecutorIdentity>,
    /// Admission-only data carried in memory to the authoritative Bundle.
    #[serde(skip)]
    pub executor_plan: Option<ExecutorPlan>,
    pub state: ExecutionRecordState,
    pub started_at_unix_ms: u64,
    pub finished_at_unix_ms: Option<u64>,
    pub storage: PathBuf,
    /// Project path associated with this Session; CLI launches record its canonical path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
    /// Launch-time writeback directory, bound to the completion Bundle. Ordinary
    /// stages record their target; root stages require explicit project opt-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_apply_scope: Option<super::session_service::ProjectApplyScope>,
    #[serde(default)]
    pub overlaynet_listen: Option<String>,
    #[serde(default)]
    pub network_interception: Option<pvisor_overlaynet::api::InterceptionProfile>,
    #[serde(default)]
    pub network_interception_metrics: Option<pvisor_overlaynet::api::InterceptionSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem_observation: Option<pvisor_core::operation::FilesystemObservation>,
    pub gateway_listen: Option<String>,
    pub network: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_policy: Option<serde_json::Value>,
    #[serde(default)]
    pub environment: EnvironmentProjection,
    #[serde(default)]
    pub resource_limits: ResourceLimits,
    pub overlay: Option<OverlayRecord>,
    #[serde(default)]
    pub overlay_lowers: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<SessionLineage>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub orchestration: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(skip)]
    pub operation: Option<pvisor_core::operation::Operation>,
}

/// Exclusive caller-side ownership of a durable Session operation. The root's
/// `session.lock` is never unlinked, so concurrent binaries lock the same inode.
/// Mutation ownership clears its diagnostic record on drop while holding flock.
/// Observation only releases flock by closing its read-only descriptor.
pub struct SessionDirectoryLock {
    file: File,
    clear_owner: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirectoryAccess {
    Mutation,
    Preview,
    Query,
}

#[derive(Serialize, Deserialize)]
struct SessionLockOwner {
    protocol: String,
    pid: u32,
    operation: String,
}

impl SessionDirectoryLock {
    /// Lock a recognized Session without following a lock symlink or accepting hard
    /// links/foreign ownership. Refuses a live owner, busy lock, unknown schema,
    /// or residual diagnostic owner whose process has not died. No retries.
    pub fn acquire(record: &ExecutionRecord, operation: &str) -> anyhow::Result<Self> {
        Self::lock(record, operation, DirectoryAccess::Mutation)
    }

    /// Exclude mutations for status or review. Checks identity, generation and
    /// liveness, not completion. The query must validate evidence under its own
    /// Execution lease. May create a missing lock inode; never writes an owner.
    pub fn acquire_read(record: &ExecutionRecord) -> anyhow::Result<Self> {
        Self::lock(record, "query", DirectoryAccess::Query)
    }

    /// Exclusively observe an existing Session lock without creating it, updating its
    /// owner record, syncing or truncating it on release. Missing locks fail closed.
    /// Uses the same inode, validation and lock order as mutation ownership.
    pub fn observe_existing(record: &ExecutionRecord) -> anyhow::Result<Self> {
        Self::lock(record, "apply-preview", DirectoryAccess::Preview)
    }

    fn lock(
        record: &ExecutionRecord,
        operation: &str,
        access: DirectoryAccess,
    ) -> anyhow::Result<Self> {
        use std::io::{Read, Seek, Write};
        use std::os::unix::fs::OpenOptionsExt;
        const PROTOCOL: &str = "pvisor-session-lock-1";
        let check_owner = || -> anyhow::Result<ExecutionRecord> {
            let stage = record.stage_dir();
            let current = if access == DirectoryAccess::Query {
                ExecutionRecord::read_query_target(&stage)?
            } else {
                ExecutionRecord::read(&stage)?
            };
            super::session_service::check_selected_record(record, &current)?;
            anyhow::ensure!(
                !current
                    .live_control
                    .as_ref()
                    .is_some_and(|endpoint| endpoint.is_available()),
                "Session owner still holds stage; operation {operation} refused"
            );
            Ok(current)
        };
        let current = check_owner()?;
        let root = crate::Session::read(&current)?
            .map(|session| session.root().to_path_buf())
            .unwrap_or_else(|| current.stage_dir());
        let path = root.join("session.lock");
        let create = access != DirectoryAccess::Preview;
        let mut file = OpenOptions::new()
            .read(true)
            .write(create)
            .create(create)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| {
                format!(
                    "open existing Session operation lock {} (preview never initializes locks)",
                    path.display()
                )
            })?;
        let metadata = file.metadata()?;
        anyhow::ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o7777 == 0o600
                && metadata.nlink() == 1,
            "session.lock must be an owned 0600 file with one link"
        );
        anyhow::ensure!(
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "Session operation already in progress: {}",
            std::io::Error::last_os_error()
        );
        let checked = fs::symlink_metadata(&path)?;
        anyhow::ensure!(
            checked.dev() == metadata.dev() && checked.ino() == metadata.ino(),
            "session.lock changed while locking"
        );
        let mut bytes = Vec::new();
        std::io::Read::by_ref(&mut file)
            .take(4097)
            .read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() <= 4096, "invalid session.lock owner record");
        if !bytes.is_empty() {
            let owner: SessionLockOwner = serde_json::from_slice(&bytes)?;
            anyhow::ensure!(owner.protocol == PROTOCOL, "unknown session.lock protocol");
            anyhow::ensure!(
                owner.pid > 0
                    && owner.pid <= i32::MAX as u32
                    && unsafe { libc::kill(owner.pid as i32, 0) } < 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
                "residual Session lock owner {} may still be alive",
                owner.pid
            );
        }
        check_owner()?;
        if access == DirectoryAccess::Mutation {
            file.rewind()?;
            file.set_len(0)?;
            file.write_all(&serde_json::to_vec(&SessionLockOwner {
                protocol: PROTOCOL.into(),
                pid: std::process::id(),
                operation: operation.into(),
            })?)?;
            file.sync_all()?;
        }
        Ok(Self {
            file,
            clear_owner: access == DirectoryAccess::Mutation,
        })
    }
}
impl Drop for SessionDirectoryLock {
    fn drop(&mut self) {
        if self.clear_owner {
            let _ = self.file.set_len(0);
            let _ = self.file.sync_all();
        }
    }
}

impl ExecutionRecord {
    pub(super) fn validate_schema(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.schema_version == EXECUTION_RECORD_SCHEMA_VERSION
                && self.completion_protocol == super::completion::VERSION,
            "unsupported execution record schema {} / completion protocol {}; expected {EXECUTION_RECORD_SCHEMA_VERSION}/{}",
            self.schema_version,
            self.completion_protocol,
            super::completion::VERSION
        );
        anyhow::ensure!(
            self.execution_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty()),
            "missing Execution identity"
        );
        Ok(())
    }
    /// A missing process/lease is insufficient evidence of a completed Execution.
    pub fn require_stopped(&self) -> anyhow::Result<()> {
        super::session_execution::require_mutable(self)?;
        anyhow::ensure!(
            self.state.is_stopped() && self.finished_at_unix_ms.is_some(),
            "EXECUTION_UNKNOWN: Session {} has no confirmed stopped Execution (state={}); refuse workspace mutation or capture",
            self.session_id,
            self.state.as_str()
        );
        Ok(())
    }
    /// Read the authoritative record only after obtaining mutation ownership.
    /// A selector's earlier snapshot is not safe input to apply/drop/recovery.
    pub fn lock_current(&self) -> anyhow::Result<(Self, StageLease)> {
        let (record, lease, _) = self.lock_with_evidence(false)?;
        Ok((record, lease))
    }
    /// Observe the current Execution under its existing exclusive lease, without
    /// creating directories or lease files. Completion validation remains mandatory.
    pub fn observe_current(&self) -> anyhow::Result<(Self, StageLease)> {
        let (record, lease, _) = self.lock_with_evidence(true)?;
        Ok((record, lease))
    }
    pub(super) fn lock_with_evidence(
        &self,
        observe: bool,
    ) -> anyhow::Result<(Self, StageLease, Observation)> {
        let stage = self.stage_dir();
        let lease = if observe {
            StageLease::observe_existing(&stage)?
        } else {
            StageLease::acquire(&stage)?
        };
        let (mut current, _) = Self::read_metadata(&stage)?;
        anyhow::ensure!(
            current.session_id == self.session_id,
            "Run identity changed while acquiring its lease"
        );
        anyhow::ensure!(
            current.stage_dir() == stage,
            "Run backing changed while acquiring its lease"
        );
        // Our own lease is not evidence of liveness. Always check the current files.
        let observation = Completion::observe_record(&mut current)?;
        current.reconcile_overlay()?;
        Ok((current, lease, observation))
    }
    pub fn stage_dir(&self) -> PathBuf {
        self.overlay
            .as_ref()
            .map(|record| record.stage_dir.clone())
            .unwrap_or_else(|| self.storage.clone())
    }

    /// Initialize preview lock inodes while launching a new staged workspace.
    /// The caller owns the new Execution lease; previews must never call this method.
    pub(crate) fn initialize_apply_observation_locks(&self) -> anyhow::Result<()> {
        if self.overlay.is_none() {
            return Ok(());
        }
        use std::os::unix::fs::OpenOptionsExt;
        let stage = self.stage_dir();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(stage.join("session.lock"))?;
        let metadata = file.metadata()?;
        anyhow::ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o7777 == 0o600
                && metadata.nlink() == 1,
            "session.lock must be an owned 0600 file with one link"
        );
        file.sync_all()?;
        // All native ExecutionSession mutators use this same StageLease inode. Initialize
        // it before Session publication, not on the first read-only command.
        drop(StageLease::acquire(&stage.join("execution-operation"))?);
        Persistence::sync_directory(&stage)?;
        Ok(())
    }

    pub fn write(&self) -> anyhow::Result<()> {
        self.validate_schema()?;
        let stage = self.stage_dir();
        let path = stage.join(EXECUTION_RECORD_FILENAME);
        #[cfg(test)]
        crash_process::interrupt("before-run");
        crate::util::write_execution_json(&path, self, &self.session_id, "execution_record")?;
        #[cfg(test)]
        crash_process::interrupt("after-run");

        let index_path = session_index_path(&self.storage, &self.session_id);
        let index_dir = index_path.parent().expect("Run index has a parent");
        let contents =
            crate::util::persistence_step(&self.session_id, "run_index", "serialize", || {
                serde_json::to_vec_pretty(&SessionIndex {
                    session_id: self.session_id.clone(),
                    stage_dir: stage,
                })
            })?;
        // State updates do not move the Run. Keep the existing index inode,
        // but still confirm durability (including a prior failed directory sync).
        let unchanged = match fs::symlink_metadata(&index_path) {
            Ok(metadata)
                if metadata.is_file() && metadata.permissions().mode() & 0o777 == 0o600 =>
            {
                fs::read(&index_path)? == contents
            }
            Ok(_) => false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        if unchanged {
            crate::util::persistence_step(&self.session_id, "run_index", "file_sync", || {
                File::open(&index_path)?.sync_all()
            })?;
            crate::util::persistence_step(&self.session_id, "run_index", "directory_sync", || {
                Persistence::sync_directory(index_dir)
            })?;
        } else {
            crate::util::write_session_bytes(
                &index_path,
                &contents,
                &self.session_id,
                "run_index",
            )?;
        }
        Ok(())
    }

    /// Register this existing Run in a caller-selected discovery root.
    ///
    /// `root` may be relative to the current directory. Missing root/index
    /// directories are created durably; a nondirectory or unsupported filesystem
    /// operation fails. The caller must own and trust the root and its ancestors.
    /// No HOME/default-root selection or Run-state update is performed.
    ///
    /// The complete mode-0600 index is synced before atomic no-replace publication.
    /// Concurrent registration of the same Run ID and canonical stage is idempotent;
    /// an existing different, malformed or nonregular entry is never replaced.
    /// A different owner at the root or its ID-named child also blocks registration.
    /// State updates at the same stage require no index update. The referenced Run
    /// record remains authoritative; registration grants no mutation authority.
    ///
    /// Errors can leave created directories or a complete published index (if the
    /// final directory sync fails). They do not roll back or stop an Execution.
    /// The caller owns cancellation/draining after an accepted launch.
    pub fn register_discovery(&self, root: &Path) -> anyhow::Result<()> {
        self.validate_schema()?;
        SessionIndex::register(root, &self.session_id, &self.stage_dir())
    }

    pub(super) fn register_in_home(&self, home: &Path) -> anyhow::Result<()> {
        prepare_run_home(home)?;
        // Only initialize the fallback home when it actually contains this Run.
        if let Some(parent) = self.storage.parent()
            && parent != home
            && parent == std::env::temp_dir().join("pvisor-runs")
        {
            let meta = fs::symlink_metadata(parent)?;
            anyhow::ensure!(
                meta.is_dir()
                    && meta.uid() == unsafe { libc::geteuid() }
                    && meta.mode() & 0o022 == 0,
                "unsafe temporary Run home: {}",
                parent.display()
            );
            prepare_run_home(parent)?;
        }
        self.register_discovery(home)
    }

    pub fn read(stage: &Path) -> anyhow::Result<Self> {
        let (mut record, active_stage) = Self::read_metadata(stage)?;
        if record.state.is_stopped() || !is_live(&active_stage)? {
            Completion::observe_record(&mut record)?;
        }
        record.reconcile_overlay()?;
        Ok(record)
    }

    pub(super) fn read_status_target(stage: &Path) -> anyhow::Result<Self> {
        let (mut record, active_stage) = Self::read_metadata(stage)?;
        if !is_live(&active_stage)? {
            super::execution::project_record(&mut record, None)?;
        }
        record.reconcile_overlay()?;
        Ok(record)
    }

    /// Recheck a pinned query's routing fields without claiming an offline result.
    /// Live queries may not take the lease, so a terminal publication in progress
    /// still needs the normal receipt check here.
    pub(super) fn read_query_target(stage: &Path) -> anyhow::Result<Self> {
        let mut record = Self::read_status_target(stage)?;
        if record.state.is_stopped() {
            Completion::observe_record(&mut record)?;
        }
        Ok(record)
    }

    /// Raw terminal fields are not evidence. Only for routing and lease acquisition.
    fn read_metadata(stage: &Path) -> anyhow::Result<(Self, PathBuf)> {
        // A Session's original stage remains a stable selector across Executions.
        // The active Execution owns its own run.json, Bundle and storage lease.
        let active = crate::Session::read_stage(stage)?;
        let stage = active.as_ref().map_or(stage, |session| {
            if session.state() == crate::SessionState::Restoring
                && !session
                    .active_stage()
                    .join(EXECUTION_RECORD_FILENAME)
                    .exists()
            {
                session.previous_stage()
            } else {
                session.active_stage()
            }
        });
        let path = stage.join(EXECUTION_RECORD_FILENAME);
        let record: Self = serde_json::from_slice(&super::completion::read_file(&path)?)?;
        record.validate_schema()?;
        if let Some(session) = &active {
            anyhow::ensure!(
                record.session_id == session.session_id(),
                "execution Session record owner mismatch"
            );
        }
        Ok((record, stage.to_owned()))
    }

    fn reconcile_overlay(&mut self) -> anyhow::Result<()> {
        if let Some(overlay) = self.overlay.as_mut()
            && pvisor_overlay_core::apply::reconcile_terminal_overlay(overlay)?
        {
            // Applied is published before ledger commit. Preserve its original
            // generation while pending so locked recovery can still match it.
            if !pvisor_overlay_core::apply::has_pending_applies(overlay)? {
                overlay.generation = overlay
                    .generation
                    .checked_add(1)
                    .context("workspace generation exhausted")?;
            }
            if let Some(lower) = self.overlay_lowers.last_mut() {
                *lower = overlay.target.clone();
            }
        }
        Ok(())
    }

    pub fn remove_index(&self) -> anyhow::Result<()> {
        let path = session_index_path(&self.storage, &self.session_id);
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SessionIndex {
    #[serde(rename = "run_id")]
    session_id: String,
    stage_dir: PathBuf,
}

impl SessionIndex {
    fn register(root: &Path, id: &str, stage: &Path) -> anyhow::Result<()> {
        exact_id(Path::new(id))?;
        let stage = stage.canonicalize()?;
        let current = ExecutionRecord::read(&stage)?;
        anyhow::ensure!(current.session_id == id, "Run discovery owner mismatch");
        let direct = root.join(id);
        for path in [root, &direct] {
            if path != stage && stage_identity(path)?.as_deref() == Some(id) {
                anyhow::ensure!(
                    ExecutionRecord::read(path)?.stage_dir().canonicalize()?
                        == current.stage_dir().canonicalize()?,
                    "Run discovery owner conflicts with {}",
                    path.display()
                );
            }
        }
        if let Some(local) = indexed_stage(&direct, id)? {
            anyhow::ensure!(
                local.canonicalize()? == stage,
                "Run discovery index conflicts with {}",
                direct.display()
            );
        }
        Self {
            session_id: id.to_owned(),
            stage_dir: stage,
        }
        .publish(root)
    }

    fn read(path: &Path) -> anyhow::Result<(Self, File)> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;

        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        anyhow::ensure!(
            file.metadata()?.is_file(),
            "Run discovery index is not a regular file"
        );
        let mut bytes = Vec::new();
        (&file).take(65537).read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() <= 65536, "Run discovery index is oversized");
        Ok((serde_json::from_slice(&bytes)?, file))
    }

    fn publish(&self, root: &Path) -> anyhow::Result<()> {
        use std::io::Write;
        let path = session_index_path(root, &self.session_id);
        let directory = path.parent().expect("Run index has a parent");
        Persistence::create_dir_all_durable(directory)?;
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        temporary.write_all(&serde_json::to_vec_pretty(self)?)?;
        temporary.as_file().sync_all()?;
        match temporary.persist_noclobber(&path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                let (existing, file) = Self::read(&path)?;
                anyhow::ensure!(
                    existing.session_id == self.session_id
                        && existing.stage_dir.canonicalize()? == self.stage_dir,
                    "Run discovery index conflicts with {}",
                    path.display()
                );
                file.sync_all()?;
            }
            Err(error) => return Err(error.error.into()),
        }
        Persistence::sync_directory(directory)
    }
}

/// Exclusive process-lifetime lease. Its file is intentionally retained.
pub struct StageLease {
    file: File,
}

impl StageLease {
    /// Reserve a new Run's backing before any mount or metadata mutation.
    /// Invalid existing metadata is an error, never permission to overwrite it.
    pub fn acquire_new(stage_dir: &Path) -> anyhow::Result<Self> {
        let lease = Self::acquire(stage_dir)?;
        if stage_dir.join(EXECUTION_RECORD_FILENAME).try_exists()? {
            let existing = ExecutionRecord::read(stage_dir)?;
            anyhow::bail!(
                "Session storage {} already belongs to Run {}; choose unique storage",
                stage_dir.display(),
                existing.session_id
            );
        }
        Ok(lease)
    }
    /// Exclusively lock an already initialized lease using a read-only descriptor.
    /// Never mkdir/create/truncate/sync. Validates inode ownership, mode and binding;
    /// missing or unsafe leases fail closed rather than initializing a preview.
    pub fn observe_existing(stage_dir: &Path) -> anyhow::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let path = stage_dir.join(LEASE_FILENAME);
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| {
                format!(
                    "open existing observation lease {} (preview never initializes locks)",
                    path.display()
                )
            })?;
        let metadata = file.metadata()?;
        anyhow::ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o022 == 0
                && metadata.nlink() == 1,
            "observation lease must be an owned regular file without shared write access or hard links"
        );
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("acquire existing observation lease");
        }
        let checked = fs::symlink_metadata(&path)?;
        anyhow::ensure!(
            checked.dev() == metadata.dev() && checked.ino() == metadata.ino(),
            "observation lease changed while locking"
        );
        Ok(Self { file })
    }

    pub fn acquire(stage_dir: &Path) -> anyhow::Result<Self> {
        use std::io::{Read, Seek, Write};
        use std::os::unix::fs::OpenOptionsExt;
        Persistence::create_dir_all_durable(stage_dir)?;
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(stage_dir.join(LEASE_FILENAME))?;
        let metadata = file.metadata()?;
        anyhow::ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1
                && metadata.mode() & 0o022 == 0,
            "Run lease must be an owned regular file without shared write access or hard links"
        );
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result != 0 {
            return Err(std::io::Error::last_os_error()).with_context(|| {
                format!("acquire Session storage lease: {}", stage_dir.display())
            });
        }
        let mut identity = Vec::new();
        (&mut file)
            .take(LEASE_IDENTITY.len() as u64 + 1)
            .read_to_end(&mut identity)?;
        anyhow::ensure!(
            LEASE_IDENTITY.starts_with(&identity),
            "unrecognized Run lease identity"
        );
        if !stage_dir.join(EXECUTION_RECORD_FILENAME).try_exists()?
            && (identity != LEASE_IDENTITY || metadata.mode() & 0o777 != 0o600)
        {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.rewind()?;
            file.write_all(LEASE_IDENTITY)?;
            file.sync_all()?;
            Persistence::sync_directory(stage_dir)?;
        }
        Ok(Self { file })
    }
}

impl Drop for StageLease {
    fn drop(&mut self) {
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn control_request(
    stage: &Path,
    command: super::host_transport::InstanceCommand,
) -> anyhow::Result<serde_json::Value> {
    let record = ExecutionRecord::read(stage)?;
    if let Some(owner) = super::instance_control::local_owner(&record) {
        return Ok(owner.workspace(command)?);
    }
    remote_control_request(&record, command)
}

fn remote_control_request(
    record: &ExecutionRecord,
    command: super::host_transport::InstanceCommand,
) -> anyhow::Result<serde_json::Value> {
    let endpoint = record
        .live_control
        .as_ref()
        .context("owning Session control endpoint unavailable")?;
    anyhow::ensure!(
        endpoint.pid != std::process::id(),
        "local Session owner unavailable"
    );
    endpoint.exchange(
        &record.session_id,
        record
            .execution_id
            .as_deref()
            .context("control requires an Execution identity")?,
        command,
    )
}

pub fn control_ping(stage: &Path) -> bool {
    control_request(stage, super::host_transport::InstanceCommand::Ping {}).is_ok()
}

pub fn control_mount_inspect(stage: &Path) -> anyhow::Result<(String, PathBuf)> {
    let record = ExecutionRecord::read(stage)?;
    if let Some(owner) = super::instance_control::local_owner(&record) {
        return Ok(owner.mount_inspect(None)?);
    }
    let value = remote_control_request(
        &record,
        super::host_transport::InstanceCommand::Inspect { checkpoint: None },
    )?;
    Ok((
        value["id"]
            .as_str()
            .context("control response missing inspect id")?
            .into(),
        serde_json::from_value(value["mountpoint"].clone())?,
    ))
}

#[cfg(test)]
fn control_overlay_status(stage: &Path) -> anyhow::Result<ControlOverlayStatus> {
    let record = ExecutionRecord::read(stage)?;
    if let Some(owner) = super::instance_control::local_owner(&record) {
        return owner.overlay_status();
    }
    Ok(serde_json::from_value(remote_control_request(
        &record,
        super::host_transport::InstanceCommand::OverlayStatus {},
    )?)?)
}

pub fn control_observations(stage: &Path) -> anyhow::Result<serde_json::Value> {
    control_request(
        stage,
        super::host_transport::InstanceCommand::Observations {},
    )
}

pub fn control_unmount_inspect(stage: &Path, id: String) -> anyhow::Result<()> {
    control_request(
        stage,
        super::host_transport::InstanceCommand::UnmountInspect { id },
    )?;
    Ok(())
}

pub fn is_live(stage_dir: &Path) -> anyhow::Result<bool> {
    let path = stage_dir.join(LEASE_FILENAME);
    if !path.exists() {
        return Ok(false);
    }
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        Ok(false)
    } else {
        let error = std::io::Error::last_os_error();
        if error
            .raw_os_error()
            .is_some_and(|code| code == libc::EWOULDBLOCK || code == libc::EAGAIN)
        {
            Ok(true)
        } else {
            Err(error.into())
        }
    }
}

/// Failure to establish a unique Session identity. Never permits container fallback.
///
/// Includes corrupt records/indexes, conflicting identities, ambiguity and I/O
/// failures. The source retains diagnostic context; no discovery state is changed.
#[derive(Debug)]
pub struct SessionLookupError(anyhow::Error);

impl std::fmt::Display for SessionLookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot safely resolve Session identity: {:#}", self.0)
    }
}

impl std::error::Error for SessionLookupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

/// Strictly discover an exact Session ID, without interpreting paths or `last`.
///
/// Searches the selected storage and both default roots. Indexed homes use
/// the ID-named child and exact index paths; unconverted homes retain strict
/// legacy discovery. `Ok(None)` alone establishes absence and
/// permits a caller to try another namespace. All candidate identities must be
/// readable; index and record owners must agree. Multiple canonical stages for
/// one ID are errors, even if selected storage contains a matching index.
/// This read-only lookup neither locks nor reserves the result against changes.
pub fn lookup_session_id(
    id: &Path,
    storage: &Path,
) -> Result<Option<ExecutionRecord>, SessionLookupError> {
    lookup_session_id_using(ExecutionRecord::read, id, storage)
}

pub(super) fn lookup_session_id_using(
    read: ReadExecution,
    id: &Path,
    storage: &Path,
) -> Result<Option<ExecutionRecord>, SessionLookupError> {
    lookup_run_id_in(read, id, storage, &default_run_roots()).map_err(SessionLookupError)
}

fn default_run_roots() -> Vec<PathBuf> {
    let mut roots = vec![
        default_session_home(),
        std::env::temp_dir().join("pvisor-runs"),
    ];
    roots.sort();
    roots.dedup();
    roots
}

fn session_index_path(storage: &Path, id: &str) -> PathBuf {
    storage
        .join(".pvisor/runs")
        .join(format!("{}.json", crate::util::encode_hex(id.as_bytes())))
}

fn discovery_present(path: &Path) -> anyhow::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn indexed_stage(storage: &Path, id: &str) -> anyhow::Result<Option<PathBuf>> {
    let path = session_index_path(storage, id);
    if !discovery_present(&path)? {
        return Ok(None);
    }
    let (index, _) = SessionIndex::read(&path)
        .with_context(|| format!("read Session index {}", path.display()))?;
    anyhow::ensure!(index.session_id == id, "Session index owner mismatch");
    Ok(Some(index.stage_dir))
}

pub(super) type ReadExecution = fn(&Path) -> anyhow::Result<ExecutionRecord>;

fn exact_id(id: &Path) -> anyhow::Result<&str> {
    let id = id.to_str().context("Session ID must be UTF-8")?;
    anyhow::ensure!(
        !id.is_empty() && Path::new(id).file_name().and_then(|name| name.to_str()) == Some(id),
        "expected an exact Session ID"
    );
    Ok(id)
}

fn stage_identity(stage: &Path) -> anyhow::Result<Option<String>> {
    #[derive(Deserialize)]
    struct Identity {
        run_id: String,
    }
    let path = stage.join(EXECUTION_RECORD_FILENAME);
    if !discovery_present(&path)? {
        return Ok(None);
    }
    let identity: Identity = serde_json::from_slice(&super::completion::read_file(&path)?)
        .with_context(|| format!("read Session identity {}", stage.display()))?;
    anyhow::ensure!(!identity.run_id.trim().is_empty(), "empty Session identity");
    Ok(Some(identity.run_id))
}

const RUN_LAYOUT: &str = ".pvisor/run-layout";
const INDEXED: &[u8] = b"pvisor-run-index/v1\n";

fn indexed_home(root: &Path) -> anyhow::Result<bool> {
    let path = root.join(RUN_LAYOUT);
    if !discovery_present(&path)? {
        return Ok(false);
    }
    anyhow::ensure!(
        super::completion::read_file(&path)? == INDEXED,
        "unsupported Run home layout: {}",
        root.display()
    );
    Ok(true)
}

fn legacy_stores(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut stores = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            stores.push(entry.path());
        }
    }
    Ok(stores)
}

// Only managed registration upgrades a home. Publish the marker last: a
// partial promotion is safe to retry and cannot hide a legacy collision.
fn prepare_run_home(root: &Path) -> anyhow::Result<()> {
    if indexed_home(root)? {
        return Ok(());
    }
    let directory = root.join(".pvisor");
    Persistence::create_dir_all_durable(&directory)?;
    let lock = File::open(&directory)?;
    fs2::FileExt::lock_exclusive(&lock)?;
    if indexed_home(root)? {
        return Ok(());
    }
    for store in legacy_stores(root)? {
        let promote = |id: &str, stage: &Path| -> anyhow::Result<()> {
            if store.file_name() == Some(id.as_ref()) {
                // Both the record and its local index are directly addressable.
                return Ok(());
            }
            SessionIndex::register(root, id, stage)
        };
        let owner = stage_identity(&store)?;
        if let Some(id) = &owner {
            promote(id, &store)?;
        }
        let dir = store.join(".pvisor/runs");
        if !discovery_present(&dir)? {
            continue;
        }
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let (index, _) = SessionIndex::read(&path)?;
            anyhow::ensure!(
                session_index_path(&store, &index.session_id) == path,
                "Session index owner mismatch"
            );
            if owner.as_ref() != Some(&index.session_id) || index.stage_dir != store {
                promote(&index.session_id, &index.stage_dir)?;
            }
        }
    }
    Persistence::atomic_write(&root.join(RUN_LAYOUT), INDEXED, 0o600)
}

fn lookup_run_id_in(
    read: ReadExecution,
    id: &Path,
    storage: &Path,
    roots: &[PathBuf],
) -> anyhow::Result<Option<ExecutionRecord>> {
    let id = exact_id(id)?;
    let mut stores = std::collections::BTreeSet::from([storage.to_path_buf()]);
    for root in roots {
        if !discovery_present(root)? {
            continue;
        }
        stores.insert(root.clone());
        if indexed_home(root)? {
            stores.insert(root.join(id));
        } else {
            stores.extend(legacy_stores(root)?);
        }
    }
    // Multiple indexes and the Run directory can name the same stage. Check
    // every index owner, then validate each distinct path's evidence once.
    let mut candidates = std::collections::BTreeSet::new();
    for store in stores {
        if stage_identity(&store)?.as_deref() == Some(id) {
            candidates.insert(store.clone());
        }
        candidates.extend(indexed_stage(&store, id)?);
    }
    let mut matches = std::collections::BTreeMap::new();
    for stage in candidates {
        let record = read(&stage).with_context(|| format!("read Session {}", stage.display()))?;
        anyhow::ensure!(record.session_id == id, "Session record owner mismatch");
        matches.insert(record.stage_dir().canonicalize()?, record);
    }
    anyhow::ensure!(
        matches.len() <= 1,
        "ambiguous existing Session selector: {id}"
    );
    Ok(matches.into_values().next())
}

/// Resolve a unique Session ID, stage or view path. A stage takes precedence
/// over its discovery index. `last` and omitted selectors use the enclosing
/// stage or nearest registered workspace in the current working directory.
pub fn resolve_session(selector: Option<&Path>, storage: &Path) -> anyhow::Result<ExecutionRecord> {
    resolve_session_using(ExecutionRecord::read, selector, storage)
}

pub(super) fn resolve_session_using(
    read: ReadExecution,
    selector: Option<&Path>,
    storage: &Path,
) -> anyhow::Result<ExecutionRecord> {
    let Some(selector) = selector.filter(|selector| *selector != Path::new("last")) else {
        let current = std::env::current_dir().context("resolve current workspace for `last`")?;
        return resolve_last(read, &current);
    };
    if selector.exists() || selector.components().count() > 1 {
        return resolve_path(read, selector);
    }
    lookup_session_id_using(read, selector, storage)?
        .with_context(|| format!("pVisor Run not found: {}", selector.display()))
}

fn resolve_last(read: ReadExecution, current: &Path) -> anyhow::Result<ExecutionRecord> {
    for stage in current.ancestors() {
        if stage.join(EXECUTION_RECORD_FILENAME).is_file() {
            let record = read(stage)?;
            let recorded_stage = record.stage_dir();
            anyhow::ensure!(
                recorded_stage == stage || recorded_stage.starts_with(stage.join("executions")),
                "Run metadata does not belong to the enclosing stage: {}",
                stage.display()
            );
            return Ok(record);
        }
    }
    let matching_depth = |record: &ExecutionRecord| {
        let root = record.workspace.as_deref()?;
        // Resolving a stored root again could follow a replacement symlink.
        if !root.is_absolute() || !current.starts_with(root) {
            return None;
        }
        if let Some(scope) = &record.project_apply_scope
            && scope.root == root
            && scope.validate().is_err()
        {
            return None;
        }
        Some(root.components().count())
    };
    if let Some(record) = latest_workspace_run(discover_runs(read, Some(current))?, matching_depth)
    {
        return Ok(record);
    }
    anyhow::bail!(
        "no pVisor Run found for the current workspace ({}); `last` requires an enclosing \
         stage or a Run registered for this workspace. Pass the Session id or an explicit stage \
         path, for example `pvisor review PATH --details`",
        current.display()
    );
}

fn discover_runs(
    read: ReadExecution,
    mut local_index: Option<&Path>,
) -> anyhow::Result<Vec<ExecutionRecord>> {
    let strict = local_index.is_some();
    let mut records = Vec::new();
    for root in default_run_roots() {
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) if !strict && !root.is_dir() => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("read Run home {}", root.display()));
            }
        };
        if local_index.is_some_and(|index| {
            root == index || root.canonicalize().is_ok_and(|root| root == index)
        }) {
            local_index = None;
        }
        records.extend(read_run_index(read, &root, strict)?);
        for entry in entries {
            let storage = entry?.path();
            if let Ok(record) = read(&storage) {
                records.push(record);
            } else if storage.is_dir() {
                records.extend(read_run_index(read, &storage, strict)?);
            }
        }
    }
    if let Some(index) = local_index {
        records.extend(read_run_index(read, index, strict)?);
    }
    records.sort_by_key(|record| std::cmp::Reverse(record.started_at_unix_ms));
    let mut stages = std::collections::BTreeSet::new();
    records.retain(|record| stages.insert(record.stage_dir()));
    Ok(records)
}

fn latest_workspace_run(
    records: Vec<ExecutionRecord>,
    matching_depth: impl Fn(&ExecutionRecord) -> Option<usize>,
) -> Option<ExecutionRecord> {
    records
        .into_iter()
        .filter_map(|record| {
            let depth = matching_depth(&record)?;
            Some((depth, record))
        })
        // Runs are sorted newest first. Keep the first run at the greatest depth.
        .min_by_key(|(depth, _)| std::cmp::Reverse(*depth))
        .map(|(_, record)| record)
}

fn resolve_path(read: ReadExecution, path: &Path) -> anyhow::Result<ExecutionRecord> {
    // Preserve the recorded spelling of an explicit stage. A rebound workspace
    // must be rejected by the project scope check, not retarget the Session.
    let absolute = if path.is_absolute() && path.join(EXECUTION_RECORD_FILENAME).is_file() {
        path.to_owned()
    } else {
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
    };
    if absolute.join(".pvisor/runs").is_dir() {
        // A damaged stage must never fall through to another registered Session.
        if discovery_present(&absolute.join(EXECUTION_RECORD_FILENAME))? {
            return read(&absolute).with_context(|| format!("read Session {}", absolute.display()));
        }
        return read_run_index(read, &absolute, false)?
            .into_iter()
            .next()
            .with_context(|| format!("no pVisor Runs found under {}", absolute.display()));
    }
    let mut candidates = Vec::new();
    if absolute.is_file() {
        if absolute
            .file_name()
            .is_some_and(|name| name == EXECUTION_RECORD_FILENAME)
        {
            candidates.push(absolute.parent().unwrap_or(Path::new(".")).to_path_buf());
        } else if let Some(parent) = absolute.parent() {
            candidates.push(parent.to_path_buf());
        }
    } else {
        candidates.push(absolute.clone());
        if absolute.file_name().is_some_and(|name| name == "upper")
            && let Some(parent) = absolute.parent()
        {
            candidates.push(parent.to_path_buf());
        }
    }
    candidates.extend(absolute.ancestors().map(Path::to_path_buf));
    for stage in candidates {
        if stage.join(EXECUTION_RECORD_FILENAME).is_file() {
            return read(&stage);
        }
        if stage.join("overlay.json").is_file() {
            let overlay = load_overlay_record(&stage)?;
            if let Ok(record) = read(&overlay.stage_dir) {
                return Ok(record);
            }
        }
    }

    if let Some(record) =
        latest_workspace_run(discover_runs(read, None).unwrap_or_default(), |record| {
            let root = record.workspace.as_deref()?;
            let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
            absolute
                .starts_with(&root)
                .then(|| root.components().count())
        })
    {
        return Ok(record);
    }

    anyhow::bail!("no pVisor Run metadata found for {}", path.display())
}

fn read_run_index(
    read: ReadExecution,
    storage: &Path,
    strict: bool,
) -> anyhow::Result<Vec<ExecutionRecord>> {
    let dir = storage.join(".pvisor").join("runs");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) if !strict && !dir.is_dir() => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("read Run index {}", dir.display()));
        }
    };
    let mut records = Vec::new();
    for entry in entries {
        let path = entry
            .with_context(|| format!("list Run index {}", dir.display()))?
            .path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if strict && error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("read Run index entry {}", path.display()));
                }
            };
            let index: SessionIndex = match serde_json::from_slice(&bytes) {
                Ok(index) => index,
                Err(_) => continue,
            };
            match read(&index.stage_dir) {
                Ok(record) if record.session_id == index.session_id => records.push(record),
                Err(error)
                    if strict
                        && error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|error| error.kind() != std::io::ErrorKind::NotFound) =>
                {
                    return Err(error).with_context(|| {
                        format!("read Run stage referenced by {}", path.display())
                    });
                }
                _ => {}
            }
        }
    }
    records.sort_by_key(|record| std::cmp::Reverse(record.started_at_unix_ms));
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_transport::allocate_host_directory;

    fn record(storage: &Path, stage: &Path, upper: &Path) -> ExecutionRecord {
        let target = storage.join("target");
        let mut record =
            crate::execution_fixture::record(stage, "run-test", "execution-test", Some(&target));
        record.owner_session_id = "session-test".into();
        record.pid = 1;
        record.command = vec!["true".into()];
        record.started_at_unix_ms = 1;
        record.finished_at_unix_ms = Some(2);
        record.storage = storage.to_owned();
        record.workspace = None;
        record.overlay_lowers = vec![target];
        let overlay = record.overlay.as_mut().unwrap();
        overlay.id.clone_from(&record.owner_session_id);
        overlay.generation = 0;
        overlay.upper.upper_dir = upper.to_owned();
        record
    }

    #[test]
    fn discovery_registration_is_atomic_idempotent_and_never_replaces_an_owner() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("custom/stage");
        fs::create_dir_all(stage.join("upper")).unwrap();
        let original = record(&stage, &stage, &stage.join("upper"));
        original.write().unwrap();
        let root = temp.path().join("discovery");
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| original.register_discovery(&root).unwrap()))
                .collect();
            for thread in threads {
                thread.join().unwrap();
            }
        });
        let path = session_index_path(&root, &original.session_id);
        let bytes = fs::read(&path).unwrap();
        let inode = fs::metadata(&path).unwrap().ino();
        original.register_discovery(&root).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        let alias = SessionIndex {
            session_id: original.session_id.clone(),
            stage_dir: stage.join("."),
        };
        fs::write(&path, serde_json::to_vec(&alias).unwrap()).unwrap();
        let alias_bytes = fs::read(&path).unwrap();
        original.register_discovery(&root).unwrap();
        assert_eq!(fs::read(&path).unwrap(), alias_bytes);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            read_run_index(ExecutionRecord::read, &root, false).unwrap()[0].stage_dir(),
            stage
        );
        assert_eq!(
            lookup_run_id_in(
                ExecutionRecord::read,
                Path::new(&original.session_id),
                &temp.path().join("unused"),
                std::slice::from_ref(&root)
            )
            .unwrap()
            .unwrap()
            .stage_dir(),
            stage
        );
        let other = temp.path().join("different/stage");
        fs::create_dir_all(other.join("upper")).unwrap();
        let collision = record(&other, &other, &other.join("upper"));
        collision.write().unwrap();
        assert!(collision.register_discovery(&root).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_dir_all(&stage).unwrap();
        assert!(
            read_run_index(ExecutionRecord::read, &root, false)
                .unwrap()
                .is_empty()
        );
        assert!(collision.register_discovery(&root).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn discovery_registration_preserves_invalid_entries_and_checks_the_record() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        fs::create_dir_all(stage.join("upper")).unwrap();
        let run = record(&stage, &stage, &stage.join("upper"));
        run.write().unwrap();
        let root = temp.path().join("discovery");
        let path = session_index_path(&root, &run.session_id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"malformed").unwrap();
        assert!(run.register_discovery(&root).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"malformed");
        fs::remove_file(&path).unwrap();
        symlink(stage.join(EXECUTION_RECORD_FILENAME), &path).unwrap();
        let authority = fs::read(stage.join(EXECUTION_RECORD_FILENAME)).unwrap();
        assert!(run.register_discovery(&root).is_err());
        assert_eq!(
            fs::read(stage.join(EXECUTION_RECORD_FILENAME)).unwrap(),
            authority
        );
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(run.register_discovery(&root).is_err());
        assert!(path.is_dir());
        fs::remove_dir(&path).unwrap();
        let mut wrong_owner = run.clone();
        wrong_owner.session_id = "different".into();
        assert!(wrong_owner.register_discovery(&root).is_err());
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 0);
        let nondirectory = temp.path().join("file");
        fs::write(&nondirectory, b"keep").unwrap();
        assert!(run.register_discovery(&nondirectory).is_err());
        assert_eq!(fs::read(nondirectory).unwrap(), b"keep");
    }

    #[test]
    fn stale_control_with_a_reused_live_pid_reports_disk_state() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        fs::create_dir_all(stage.join("upper")).unwrap();
        fs::create_dir_all(temp.path().join("target")).unwrap();
        let private = allocate_host_directory("stale-control-").unwrap();
        let _lease = StageLease::acquire_new(&stage).unwrap();
        let path = private.path().join("control.sock");
        let listener = super::super::host_transport::bind_instance_socket(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        drop(listener);
        for pid in [std::process::id(), unsafe { libc::getppid() } as u32] {
            let mut run = record(temp.path(), &stage, &stage.join("upper"));
            run.state = ExecutionRecordState::Running;
            run.finished_at_unix_ms = None;
            run.pid = pid;
            run.execution_id = Some("old-execution".into());
            run.live_control = Some(super::super::host_transport::LiveControlRecord {
                path: path.clone(),
                device: metadata.dev(),
                inode: metadata.ino(),
                pid,
                protocol: super::super::host_transport::INSTANCE_CONTROL_PROTOCOL.into(),
                binary: PathBuf::from("/old/pvisor"),
                binary_digest: "old-owner".into(),
            });
            run.write().unwrap();
            let status = super::super::session_service::SessionService::status(
                &Default::default(),
                super::super::session_service::StatusRequest {
                    session: super::super::session_service::SessionSelection {
                        selector: Some(stage.clone()),
                        storage: temp.path().to_owned(),
                    },
                },
            )
            .unwrap();
            assert!(!status.live);
            assert!(status.live_execution.is_none());
            assert_eq!(status.record.state, ExecutionRecordState::Running);
        }
    }

    #[test]
    fn an_unregistered_local_owner_never_routes_queries_back_to_its_socket() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        fs::create_dir_all(stage.join("upper")).unwrap();
        fs::create_dir_all(temp.path().join("target")).unwrap();
        let directory = allocate_host_directory("orphan-control-").unwrap();
        let _lease = StageLease::acquire_new(&stage).unwrap();
        let path = directory.path().join("control.sock");
        let listener = super::super::host_transport::bind_instance_socket(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        let mut run = record(temp.path(), &stage, &stage.join("upper"));
        run.execution_id = Some("orphan-execution".into());
        run.state = ExecutionRecordState::Running;
        run.finished_at_unix_ms = None;
        run.live_control = Some(super::super::host_transport::LiveControlRecord {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
            pid: std::process::id(),
            protocol: super::super::host_transport::INSTANCE_CONTROL_PROTOCOL.into(),
            binary: std::env::current_exe().unwrap(),
            binary_digest: "test".into(),
        });
        run.write().unwrap();
        assert!(run.live_control.as_ref().unwrap().is_available());
        let stop = AtomicBool::new(false);
        let connections = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let server = scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(2);
                while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            connections.fetch_add(1, Ordering::Relaxed);
                            drop(stream);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(1))
                        }
                        Err(error) => panic!("accept probe: {error}"),
                    }
                }
            });
            let status = super::super::session_service::SessionService::status(
                &Default::default(),
                super::super::session_service::StatusRequest {
                    session: super::super::session_service::SessionSelection {
                        selector: Some(stage.clone()),
                        storage: temp.path().to_owned(),
                    },
                },
            );
            let ping = control_ping(&stage);
            let observations = control_observations(&stage);
            stop.store(true, Ordering::Release);
            server.join().unwrap();
            let status = status.unwrap();
            assert!(!status.live);
            assert_eq!(status.state, crate::StatusState::Unknown);
            assert!(!ping);
            assert!(
                observations
                    .unwrap_err()
                    .to_string()
                    .contains("local Session owner unavailable")
            );
            assert_eq!(connections.load(Ordering::Relaxed), 0);
        });
    }

    #[test]
    fn session_directory_lock_serializes_and_rejects_unsafe_or_unknown_records() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        let run = record(temp.path(), &stage, &stage.join("upper"));
        run.write().unwrap();
        let path = stage.join("session.lock");
        let held = SessionDirectoryLock::acquire(&run, "apply").unwrap();
        let owner: SessionLockOwner = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(owner.operation, "apply");
        assert!(SessionDirectoryLock::acquire(&run, "drop").is_err());
        drop(held);
        assert!(fs::read(&path).unwrap().is_empty());
        drop(SessionDirectoryLock::acquire(&run, "review").unwrap());
        fs::hard_link(&path, stage.join("alias.lock")).unwrap();
        assert!(SessionDirectoryLock::acquire(&run, "apply").is_err());
        fs::remove_file(stage.join("alias.lock")).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(stage.join("run.json"), &path).unwrap();
        assert!(SessionDirectoryLock::acquire(&run, "drop").is_err());
        fs::remove_file(&path).unwrap();
        let mut unknown = run.clone();
        unknown.schema_version = 99;
        fs::write(
            stage.join(EXECUTION_RECORD_FILENAME),
            serde_json::to_vec(&unknown).unwrap(),
        )
        .unwrap();
        assert!(SessionDirectoryLock::acquire(&run, "apply").is_err());
    }

    #[test]
    fn execution_records_require_exact_versions_and_identity() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        let mut run = record(temp.path(), &stage, &stage.join("upper"));
        assert!(run.validate_schema().is_ok());
        let mut value = serde_json::to_value(&run).unwrap();
        value.as_object_mut().unwrap().remove("completion_protocol");
        assert!(serde_json::from_value::<ExecutionRecord>(value).is_err());
        for version in [1, 2, EXECUTION_RECORD_SCHEMA_VERSION + 1] {
            run.schema_version = version;
            assert!(run.write().is_err());
        }
        run.schema_version = EXECUTION_RECORD_SCHEMA_VERSION;
        for version in [1, super::super::completion::VERSION + 1] {
            run.completion_protocol = version;
            assert!(run.write().is_err());
        }
        run.completion_protocol = super::super::completion::VERSION;
        run.execution_id = None;
        assert!(run.write().is_err());
        assert!(!stage.exists());
    }

    #[test]
    fn staged_workspace_initializes_observation_locks_without_project_scope() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        let run = record(temp.path(), &stage, &stage.join("upper"));
        let _lease = StageLease::acquire_new(&stage).unwrap();
        assert!(run.project_apply_scope.is_none());
        run.initialize_apply_observation_locks().unwrap();
        for path in [
            stage.join("session.lock"),
            stage.join("execution-operation").join(LEASE_FILENAME),
        ] {
            assert!(
                path.is_file(),
                "launch did not initialize {}",
                path.display()
            );
        }
        assert_eq!(
            fs::metadata(stage.join("session.lock")).unwrap().mode() & 0o7777,
            0o600
        );
        drop(StageLease::observe_existing(&stage.join("execution-operation")).unwrap());
    }

    #[test]
    fn unstaged_workspace_does_not_initialize_observation_locks() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("unstaged");
        let mut run = record(&stage, &stage, &stage.join("upper"));
        run.overlay = None;
        run.initialize_apply_observation_locks().unwrap();
        assert!(!stage.exists());
    }

    #[test]
    fn observation_preserves_residual_owner_and_lease_identity_without_initialization() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        let run = record(temp.path(), &stage, &stage.join("upper"));
        run.write().unwrap();
        assert!(SessionDirectoryLock::observe_existing(&run).is_err());
        assert!(!stage.join("session.lock").exists());
        assert!(StageLease::observe_existing(&stage.join("missing")).is_err());
        assert!(!stage.join("missing").exists());
        drop(SessionDirectoryLock::acquire(&run, "seed").unwrap());
        drop(StageLease::acquire(&stage).unwrap());
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let dead_pid = child.id();
        child.wait().unwrap();
        let path = stage.join("session.lock");
        fs::write(
            &path,
            serde_json::to_vec(&SessionLockOwner {
                protocol: "pvisor-session-lock-1".into(),
                pid: dead_pid,
                operation: "interrupted".into(),
            })
            .unwrap(),
        )
        .unwrap();
        fn snapshot(path: &Path) -> (Vec<u8>, u64, u64, i64, i64, i64, i64) {
            let m = fs::symlink_metadata(path).unwrap();
            (
                fs::read(path).unwrap(),
                m.dev(),
                m.ino(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
        }
        let lease_path = stage.join(LEASE_FILENAME);
        let owner_before = snapshot(&path);
        let lease_before = snapshot(&lease_path);
        {
            let _owner = SessionDirectoryLock::observe_existing(&run).unwrap();
            let _lease = StageLease::observe_existing(&stage).unwrap();
            assert!(SessionDirectoryLock::acquire(&run, "contender").is_err());
            assert!(StageLease::acquire(&stage).is_err());
        }
        assert_eq!(owner_before, snapshot(&path));
        assert_eq!(lease_before, snapshot(&lease_path));
        {
            let _query = SessionDirectoryLock::acquire_read(&run).unwrap();
            assert!(SessionDirectoryLock::acquire(&run, "contender").is_err());
        }
        assert_eq!(owner_before, snapshot(&path));
        // Observation retains legacy owner validation, without clearing bad bytes.
        fs::write(&path, b"unknown-owner").unwrap();
        assert!(SessionDirectoryLock::observe_existing(&run).is_err());
        assert!(SessionDirectoryLock::acquire_read(&run).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"unknown-owner");
        fs::remove_file(&lease_path).unwrap();
        std::os::unix::fs::symlink(&path, &lease_path).unwrap();
        assert!(StageLease::observe_existing(&stage).is_err());
        fs::remove_file(&lease_path).unwrap();
        fs::hard_link(&path, &lease_path).unwrap();
        assert!(StageLease::observe_existing(&stage).is_err());
    }

    #[test]
    fn residual_session_lock_is_cleared_only_after_its_process_dies() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        let run = record(temp.path(), &stage, &stage.join("upper"));
        run.write().unwrap();
        let path = stage.join("session.lock");
        drop(SessionDirectoryLock::acquire(&run, "seed").unwrap());
        let mut owner = SessionLockOwner {
            protocol: "pvisor-session-lock-1".into(),
            pid: std::process::id(),
            operation: "apply".into(),
        };
        fs::write(&path, serde_json::to_vec(&owner).unwrap()).unwrap();
        assert!(SessionDirectoryLock::acquire(&run, "drop").is_err());
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        owner.pid = child.id();
        child.wait().unwrap();
        fs::write(&path, serde_json::to_vec(&owner).unwrap()).unwrap();
        drop(SessionDirectoryLock::acquire(&run, "drop").unwrap());
        owner.protocol = "future-lock".into();
        fs::write(&path, serde_json::to_vec(&owner).unwrap()).unwrap();
        assert!(SessionDirectoryLock::acquire(&run, "drop").is_err());
    }

    #[test]
    fn state_updates_reuse_index_and_moves_republish_it() {
        use std::os::unix::fs::MetadataExt;
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        let mut run = record(temp.path(), &stage, &stage.join("upper"));
        run.write().unwrap();
        let index = temp.path().join(".pvisor/runs").join(format!(
            "{}.json",
            crate::util::encode_hex(run.session_id.as_bytes())
        ));
        let original = fs::metadata(&index).unwrap().ino();
        run.state = ExecutionRecordState::Failed;
        fs::create_dir_all(stage.join("upper")).unwrap();
        crate::execution_fixture::publish(&run, None);
        assert_eq!(fs::metadata(&index).unwrap().ino(), original);
        assert_eq!(
            ExecutionRecord::read(&stage).unwrap().state,
            ExecutionRecordState::Failed
        );
        let moved = temp.path().join("moved");
        run.overlay.as_mut().unwrap().stage_dir = moved.clone();
        run.write().unwrap();
        let updated: SessionIndex = serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
        assert_eq!(updated.stage_dir, moved);
        // An otherwise identical index with public permissions must be repaired.
        fs::set_permissions(&index, fs::Permissions::from_mode(0o644)).unwrap();
        run.write().unwrap();
        assert_eq!(
            fs::metadata(&index).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::write(&index, b"broken").unwrap();
        run.write().unwrap();
        assert!(serde_json::from_slice::<SessionIndex>(&fs::read(&index).unwrap()).is_ok());
    }

    #[tokio::test]
    async fn local_control_serves_shared_overlay_contracts_without_a_socket() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        let mut spec = pvisor_core::SessionSpec::process("local-overlay", "test", "/bin/sleep");
        let process = &mut spec.invocation;
        process.args = vec!["60".into()];
        let handle = crate::PVisor::builder()
            .storage(&stage)
            .instance_control(false)
            .network(crate::NetworkDriverConfig {
                mode: crate::OverlayNetMode::Off,
                ..Default::default()
            })
            .build()
            .start_session(spec)
            .await
            .unwrap();
        let upper = stage.join("upper");
        fs::create_dir_all(&upper).unwrap();
        fs::write(upper.join("new.txt"), b"new").unwrap();
        fs::write(upper.join(".wh.removed.txt"), b"").unwrap();
        let mut selected = ExecutionRecord::read(&stage).unwrap();
        selected.overlay = record(temp.path(), &stage, &upper).overlay;
        selected.write().unwrap();
        assert!(selected.live_control.is_none());
        assert!(!stage.join("control.sock").exists());
        assert!(control_ping(&stage));
        let status = control_overlay_status(&stage).unwrap();
        assert_eq!(status.changed_files, 1);
        assert_eq!(status.whiteouts, 1);
        assert!(status.sample_paths.contains(&"new.txt".to_string()));
        assert!(
            control_unmount_inspect(&stage, "missing".into())
                .unwrap_err()
                .to_string()
                .contains("unknown inspect session missing")
        );
        use crate::session_service::{SessionSelection, SessionService, StatusRequest};
        let mut unconfirmed = selected.clone();
        unconfirmed.state = ExecutionRecordState::Completed;
        unconfirmed.finished_at_unix_ms = Some(crate::unix_now_ms());
        unconfirmed.write().unwrap();
        let request = || StatusRequest {
            session: SessionSelection {
                selector: Some(stage.clone()),
                storage: stage.clone(),
            },
        };
        let full = SessionService::status(&Default::default(), request()).unwrap();
        let lifecycle = SessionService::lifecycle_status(&Default::default(), request()).unwrap();
        assert!(full.live && lifecycle.live);
        assert_eq!(full.record.state, ExecutionRecordState::Unknown);
        assert_eq!(lifecycle.task.state, ExecutionRecordState::Unknown);
        selected.write().unwrap();
        handle.execution().cancel();
        handle.wait().await.unwrap();
        assert!(!control_ping(&stage));
    }

    #[test]
    fn lease_reports_live_only_while_held() {
        let temp = tempfile::tempdir().unwrap();
        assert!(!is_live(temp.path()).unwrap());
        let lease = StageLease::acquire(temp.path()).unwrap();
        assert!(is_live(temp.path()).unwrap());
        drop(lease);
        assert!(!is_live(temp.path()).unwrap());
    }

    #[test]
    fn lease_identity_recovers_interrupted_initialization_and_preserves_foreign_content() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(LEASE_FILENAME);
        for length in 0..=LEASE_IDENTITY.len() {
            fs::write(&path, &LEASE_IDENTITY[..length]).unwrap();
            let lease = StageLease::acquire(temp.path()).unwrap();
            assert_eq!(fs::read(&path).unwrap(), LEASE_IDENTITY);
            assert!(StageLease::acquire(temp.path()).is_err());
            drop(lease);
            assert!(!is_live(temp.path()).unwrap());
            drop(StageLease::acquire(temp.path()).unwrap());
        }
        fs::write(&path, b"foreign lease").unwrap();
        assert!(StageLease::acquire(temp.path()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"foreign lease");
    }

    #[test]
    fn lease_identity_refuses_linked_files_without_changing_the_target() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("project-file");
        fs::write(&target, b"").unwrap();
        let stage = temp.path().join("stage");
        fs::create_dir(&stage).unwrap();
        let lease = stage.join(LEASE_FILENAME);
        std::os::unix::fs::symlink(&target, &lease).unwrap();
        assert!(StageLease::acquire(&stage).is_err());
        assert!(fs::read(&target).unwrap().is_empty());
        fs::remove_file(&lease).unwrap();
        fs::hard_link(&target, &lease).unwrap();
        assert!(StageLease::acquire(&stage).is_err());
        assert!(fs::read(&target).unwrap().is_empty());
    }

    #[test]
    fn lease_identity_preserves_initialized_legacy_records_on_repeated_admission() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        fs::create_dir_all(&stage).unwrap();
        record(temp.path(), &stage, &stage.join("upper"))
            .write()
            .unwrap();
        let path = stage.join(LEASE_FILENAME);
        fs::write(&path, b"").unwrap();
        let before = fs::metadata(&path).unwrap();
        for _ in 0..3 {
            drop(StageLease::acquire(&stage).unwrap());
            let after = fs::metadata(&path).unwrap();
            assert!(fs::read(&path).unwrap().is_empty());
            assert_eq!(
                (after.dev(), after.ino(), after.mode()),
                (before.dev(), before.ino(), before.mode())
            );
            assert_eq!(
                (
                    after.mtime(),
                    after.mtime_nsec(),
                    after.ctime(),
                    after.ctime_nsec()
                ),
                (
                    before.mtime(),
                    before.mtime_nsec(),
                    before.ctime(),
                    before.ctime_nsec()
                )
            );
        }
    }

    #[test]
    fn workspace_snapshot_recognizes_legacy_records_without_a_lease_marker() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("project");
        let stage = workspace.join("legacy");
        fs::create_dir_all(&stage).unwrap();
        let legacy = record(&workspace, &stage, &stage.join("upper"));
        legacy.write().unwrap();
        fs::write(stage.join(LEASE_FILENAME), b"").unwrap();
        fs::write(workspace.join("keep"), b"user data").unwrap();
        let storage = workspace.join("current");
        let mut current = record(&workspace, &storage, &storage.join("upper"))
            .overlay
            .unwrap();
        current.target = workspace.clone();
        let config = pvisor_core::overlay::OverlayConfig {
            target: Some(workspace.display().to_string()),
            ..Default::default()
        };
        let lowers =
            super::super::overlay::lower_stack_from_config(&config, &storage, &mut current, true)
                .unwrap();
        let snapshot = lowers.last().unwrap();
        assert_eq!(fs::read(snapshot.join("keep")).unwrap(), b"user data");
        assert!(!snapshot.join("legacy").exists());
    }

    #[test]
    fn ownership_rereads_current_state_and_rejects_existing_or_invalid_storage() {
        let temp = tempfile::tempdir().unwrap();
        let mut current = record(temp.path(), temp.path(), &temp.path().join("upper"));
        current.write().unwrap();
        let selected = current.clone();
        current.state = ExecutionRecordState::Failed;
        fs::create_dir_all(temp.path().join("upper")).unwrap();
        crate::execution_fixture::publish(&current, None);
        let (locked, lease) = selected.lock_current().unwrap();
        assert_eq!(locked.state, ExecutionRecordState::Failed);
        assert!(selected.lock_current().is_err());
        drop(lease);
        assert!(StageLease::acquire_new(temp.path()).is_err());

        let path = temp.path().join(EXECUTION_RECORD_FILENAME);
        let mut wire = serde_json::to_value(&current).unwrap();
        wire["state"] = "unrecognized-state".into();
        fs::write(&path, serde_json::to_vec(&wire).unwrap()).unwrap();
        assert!(ExecutionRecord::read(temp.path()).is_err());
        wire["state"] = "completed".into();
        wire["schema_version"] = 99.into();
        fs::write(&path, serde_json::to_vec(&wire).unwrap()).unwrap();
        assert!(ExecutionRecord::read(temp.path()).is_err());
        assert!(StageLease::acquire_new(temp.path()).is_err());
    }

    #[test]
    fn indexed_home_resolves_hits_and_misses_without_opening_siblings() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("runs");
        let roots = std::slice::from_ref(&root);
        let lookup =
            |id: &str| lookup_run_id_in(ExecutionRecord::read, Path::new(id), &root, roots);
        let publish = |path: &Path, id: &str| -> anyhow::Result<ExecutionRecord> {
            fs::create_dir_all(path)?;
            let run = crate::execution_fixture::record(path, id, "execution", None);
            crate::execution_fixture::publish(&run, None);
            Ok(run)
        };
        let direct = publish(&root.join("run-direct"), "run-direct")?;
        let legacy = publish(&root.join("old-name"), "run-legacy")?;
        let nested = publish(&temp.path().join("outside"), "run-nested")?;
        nested.register_discovery(&root.join("old-store"))?;
        assert_eq!(
            lookup("run-legacy")?.unwrap().stage_dir(),
            legacy.stage_dir()
        );
        assert!(!root.join(RUN_LAYOUT).exists());
        let external = publish(&temp.path().join("external"), "run-external")?;
        external.register_in_home(&root)?;

        // Neither a miss nor a hit may try to parse an unrelated identity.
        let unrelated = root.join("unrelated");
        fs::create_dir(&unrelated)?;
        fs::write(unrelated.join(EXECUTION_RECORD_FILENAME), b"corrupt")?;
        external.register_in_home(&root)?;
        for run in [direct, legacy, nested, external] {
            assert_eq!(
                lookup(&run.session_id)?.unwrap().stage_dir(),
                run.stage_dir()
            );
        }
        assert!(lookup("absent")?.is_none());
        assert!(lookup("unrelated").is_err());
        fs::write(session_index_path(&root, "run-direct"), b"corrupt")?;
        assert!(lookup("run-direct").is_err());
        fs::write(root.join(RUN_LAYOUT), b"unknown version")?;
        assert!(lookup("absent").is_err());
        assert!(prepare_run_home(&root).is_err());
        Ok(())
    }

    #[test]
    fn registration_indexes_the_selected_and_used_temporary_homes() -> anyhow::Result<()> {
        isolated_discovery(|storage| {
            fs::create_dir(&storage)?;
            let home = default_session_home();
            let fallback = std::env::temp_dir().join("pvisor-runs");
            let stage = fallback.join("run-fallback");
            fs::create_dir_all(&stage)?;
            let run = crate::execution_fixture::record(&stage, "run-fallback", "exec", None);
            crate::execution_fixture::publish(&run, None);
            run.register_in_home(&home)?;
            for root in [&home, &fallback] {
                assert!(indexed_home(root)?);
                fs::create_dir(root.join("unrelated"))?;
                fs::write(root.join("unrelated/run.json"), b"corrupt")?;
            }
            assert!(lookup_session_id(Path::new("absent"), &storage)?.is_none());
            let found = lookup_session_id(Path::new("run-fallback"), &storage)?.unwrap();
            assert_eq!(found.stage_dir(), stage);
            Ok(())
        })
    }

    #[test]
    fn migration_does_not_hide_a_legacy_collision_or_replace_an_owner() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("home");
        let first = root.join("one");
        let second = root.join("two");
        for stage in [&first, &second] {
            fs::create_dir_all(stage.join("upper"))?;
            record(stage, stage, &stage.join("upper")).write()?;
        }
        let original = record(&first, &first, &first.join("upper"));
        original.register_discovery(&root)?;
        let index = session_index_path(&root, &original.session_id);
        let bytes = fs::read(&index)?;
        assert!(prepare_run_home(&root).is_err());
        assert!(!root.join(RUN_LAYOUT).exists());
        assert_eq!(fs::read(&index)?, bytes);
        let lookup = || {
            lookup_run_id_in(
                ExecutionRecord::read,
                Path::new("run-test"),
                &root,
                std::slice::from_ref(&root),
            )
        };
        assert!(lookup().unwrap_err().to_string().contains("ambiguous"));
        fs::remove_dir_all(&second)?;
        prepare_run_home(&root)?;
        assert_eq!(lookup()?.unwrap().stage_dir(), first);
        let conflict = root.join("run-test");
        fs::create_dir_all(conflict.join("upper"))?;
        record(&conflict, &conflict, &conflict.join("upper")).write()?;
        assert!(original.register_discovery(&root).is_err());
        assert!(lookup().unwrap_err().to_string().contains("ambiguous"));
        assert_eq!(fs::read(&index)?, bytes);
        Ok(())
    }

    #[test]
    fn migration_rejects_an_unreadable_legacy_owner_and_preserves_the_index() -> anyhow::Result<()>
    {
        let temp = tempfile::tempdir()?;
        let stage = temp.path().join("stage");
        fs::create_dir_all(stage.join("upper"))?;
        let run = record(&stage, &stage, &stage.join("upper"));
        run.write()?;
        let local = session_index_path(&stage, &run.session_id);
        let foreign = temp.path().join("foreign");
        fs::rename(&local, &foreign)?;
        std::os::unix::fs::symlink(&foreign, &local)?;
        assert!(prepare_run_home(temp.path()).is_err());
        assert!(!temp.path().join(RUN_LAYOUT).exists());
        assert!(local.is_symlink());
        assert!(foreign.is_file());
        Ok(())
    }

    #[test]
    fn strict_session_lookup_rejects_path_inputs_and_unreadable_discovery_roots() {
        let temp = tempfile::tempdir().unwrap();
        for id in [
            "",
            ".",
            "..",
            "/",
            "/run-test",
            "run-test/",
            "nested/run-test",
        ] {
            assert!(
                lookup_run_id_in(ExecutionRecord::read, Path::new(id), temp.path(), &[]).is_err(),
                "{id}"
            );
        }
        let root = temp.path().join("not-a-directory");
        fs::write(&root, b"not a discovery directory").unwrap();
        assert!(
            lookup_run_id_in(
                ExecutionRecord::read,
                Path::new("absent"),
                temp.path(),
                &[root]
            )
            .is_err()
        );
    }

    #[test]
    fn strict_session_lookup_distinguishes_absence_corruption_and_collisions() {
        let temp = tempfile::tempdir().unwrap();
        let storage = temp.path().join("storage");
        let root = temp.path().join("default");
        let roots = [root.clone(), root.clone()];
        let id = Path::new("run-test");
        assert!(
            lookup_run_id_in(ExecutionRecord::read, id, &storage, &roots)
                .unwrap()
                .is_none()
        );

        let stage = storage.join("stage");
        fs::create_dir_all(stage.join("upper")).unwrap();
        record(&storage, &stage, &stage.join("upper"))
            .write()
            .unwrap();
        assert_eq!(
            lookup_run_id_in(ExecutionRecord::read, id, &storage, &roots)
                .unwrap()
                .unwrap()
                .stage_dir(),
            stage
        );
        let other = root.join("other");
        fs::create_dir_all(other.join("upper")).unwrap();
        record(&other, &other, &other.join("upper"))
            .write()
            .unwrap();
        assert!(lookup_run_id_in(ExecutionRecord::read, id, &storage, &roots).is_err());
        fs::write(other.join(EXECUTION_RECORD_FILENAME), b"corrupt").unwrap();
        assert!(
            lookup_run_id_in(ExecutionRecord::read, Path::new("absent"), &storage, &roots).is_err()
        );
    }

    #[test]
    fn exact_lookup_does_not_decode_other_sessions_or_accept_an_unsupported_match() {
        let temp = tempfile::tempdir().unwrap();
        let storage = temp.path().join("storage");
        let root = temp.path().join("default");
        let other = root.join("other");
        fs::create_dir_all(&other).unwrap();
        let stage = storage.join("stage");
        record(&storage, &stage, &stage.join("upper"))
            .write()
            .unwrap();
        let path = other.join(EXECUTION_RECORD_FILENAME);
        let roots = [root];
        for version in [1, EXECUTION_RECORD_SCHEMA_VERSION + 1] {
            fs::write(
                &path,
                serde_json::to_vec(&serde_json::json!({
                    "schema_version":version, "run_id":"other"
                }))
                .unwrap(),
            )
            .unwrap();
            let selected = lookup_run_id_in(
                ExecutionRecord::read,
                Path::new("run-test"),
                &storage,
                &roots,
            )
            .unwrap()
            .unwrap();
            assert_eq!(selected.stage_dir(), stage);
            assert!(
                lookup_run_id_in(ExecutionRecord::read, Path::new("other"), &storage, &roots)
                    .is_err()
            );
        }
        fs::write(path, br#"{"run_id":"other","run_id":"run-test"}"#).unwrap();
        assert!(
            lookup_run_id_in(
                ExecutionRecord::read,
                Path::new("run-test"),
                &storage,
                &roots
            )
            .is_err()
        );
    }

    #[test]
    fn strict_session_lookup_rejects_corrupt_and_dangling_indexes() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let storage = temp.path().join("storage");
        let path = session_index_path(&storage, "run-test");
        fs::create_dir_all(path.parent().unwrap())?;
        let id = Path::new("run-test");
        fs::write(&path, b"corrupt")?;
        let error = lookup_run_id_in(ExecutionRecord::read, id, &storage, &[]).unwrap_err();
        assert!(
            error.to_string().contains("read Session index"),
            "{error:#}"
        );
        let index = SessionIndex {
            session_id: "run-test".into(),
            stage_dir: temp.path().join("missing"),
        };
        fs::write(&path, serde_json::to_vec(&index)?)?;
        let error = lookup_run_id_in(ExecutionRecord::read, id, &storage, &[]).unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        Ok(())
    }

    // Public selectors consult the working directory and both default discovery roots.
    fn isolated_discovery(check: impl FnOnce(PathBuf) -> anyhow::Result<()>) -> anyhow::Result<()> {
        use std::time::{Duration, Instant};

        let thread = std::thread::current();
        let test = thread.name().unwrap();
        const CHILD: &str = "PVISOR_TEST_DISCOVERY_CHILD";
        if let Ok(name) = std::env::var(CHILD) {
            assert_eq!(name, test);
            return check(std::env::current_dir()?.join("storage"));
        }
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", test, "--nocapture"])
            .current_dir(&root)
            .env(CHILD, test)
            .env("HOME", &root)
            .env("PVISOR_RUN_HOME", root.join("runs"))
            .env("TMPDIR", &root)
            .stdout(std::process::Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                child.wait()?;
                anyhow::bail!("{test} timed out");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        anyhow::ensure!(status.success(), "{test}: {status}");
        anyhow::ensure!(root.join("storage").is_dir(), "{test} did not run");
        Ok(())
    }

    #[rstest::rstest]
    #[case::matching("run-test", "run-test", None)]
    #[case::foreign_index("other", "run-test", Some("Session index owner mismatch"))]
    #[case::foreign_stage("run-test", "other", Some("Session record owner mismatch"))]
    #[case::foreign_pair("other", "other", Some("Session index owner mismatch"))]
    fn exact_session_selection_checks_both_owners(
        #[case] index_id: &str,
        #[case] record_id: &str,
        #[case] expected_error: Option<&str>,
    ) -> anyhow::Result<()> {
        use crate::session_service::{ServiceContext, SessionSelection, SessionService};

        isolated_discovery(|storage| {
            let stage = storage.join("stage");
            fs::create_dir_all(stage.join("upper"))?;
            let mut stored = record(&storage, &stage, &stage.join("upper"));
            stored.session_id = record_id.into();
            stored.write()?;
            let selection = SessionSelection {
                selector: Some("run-test".into()),
                storage,
            };
            fs::write(
                session_index_path(&selection.storage, "run-test"),
                serde_json::to_vec(&SessionIndex {
                    session_id: index_id.into(),
                    stage_dir: stage.clone(),
                })?,
            )?;
            let id = selection.selector.as_deref().unwrap();
            for result in [
                lookup_run_id_in(ExecutionRecord::read, id, &selection.storage, &[])
                    .and_then(|record| record.context("missing Session")),
                resolve_session(Some(id), &selection.storage),
                SessionService::resolve(&ServiceContext::default(), &selection),
            ] {
                if let Some(expected) = expected_error {
                    let error = result.unwrap_err();
                    assert_eq!(error.root_cause().to_string(), expected, "{error:#}");
                } else {
                    let resolved = result?;
                    assert_eq!(resolved.session_id, "run-test");
                    assert_eq!(resolved.stage_dir(), stage);
                    assert_eq!(resolved.execution_id, stored.execution_id);
                }
            }
            Ok(())
        })
    }

    #[test]
    fn exact_session_selection_rejects_conflicting_stage_and_index() -> anyhow::Result<()> {
        use crate::session_service::{ServiceContext, SessionSelection, SessionService};
        isolated_discovery(|storage| {
            let other = storage.join("other");
            for stage in [&storage, &other] {
                fs::create_dir_all(stage.join("upper"))?;
                record(&storage, stage, &stage.join("upper")).write()?;
            }
            let selection = SessionSelection {
                selector: Some("run-test".into()),
                storage,
            };
            let id = selection.selector.as_deref().unwrap();
            for error in [
                anyhow::Error::from(lookup_session_id(id, &selection.storage).unwrap_err()),
                SessionService::resolve(&ServiceContext::default(), &selection).unwrap_err(),
            ] {
                assert_eq!(
                    error.root_cause().to_string(),
                    "ambiguous existing Session selector: run-test",
                    "{error:#}"
                );
            }
            Ok(())
        })
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn gateway_defaults_to_per_task_storage() -> anyhow::Result<()> {
        use pvisor_core::{ExecutionState, SessionSpec};
        use pvisor_gateway::config::ProxyConfig;

        isolated_discovery(|workspace| {
            fs::create_dir(&workspace)?;
            let proxy = ProxyConfig::from_toml_str(
                "listen = '127.0.0.1:0'\nadmin_listen = '127.0.0.1:0'\nmodels = []",
            )?;
            let visor = crate::PVisor::builder()
                .gateway(crate::GatewayDriverConfig::new(proxy))
                .instance_control(false)
                .build();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            for id in ["run-first", "run-second"] {
                let mut spec = SessionSpec::process(id, "test", "/bin/sh");
                spec.metadata
                    .insert("pvisor.workspace".into(), serde_json::json!(workspace));
                let stage = default_session_home().join(id);
                spec.invocation.inherit_env = false;
                spec.invocation.args = vec![
                    "-c".into(),
                    r#"test "$PVISOR_STORAGE" = "$1""#.into(),
                    "sh".into(),
                    stage.to_str().unwrap().into(),
                ];
                let result =
                    rt.block_on(async { visor.start_session(spec).await?.wait().await })?;
                assert_eq!(result.state, ExecutionState::Completed);
                let found = lookup_session_id(Path::new(id), &default_session_home())?.unwrap();
                assert_eq!(found.storage, stage);
                assert_eq!(found.stage_dir(), stage);
                assert!(found.gateway_listen.is_some());
                assert!(!stage.join(".capture").exists());
            }
            assert!(!Path::new(".pvisor").exists());
            Ok(())
        })
    }

    #[test]
    fn run_resolves_from_id_stage_and_upper() -> anyhow::Result<()> {
        isolated_discovery(|storage| {
            let stage = storage.join(".overlay/session-test");
            let upper = stage.join("upper");
            fs::create_dir_all(&upper)?;
            record(&storage, &stage, &upper).write()?;
            assert_eq!(
                resolve_session(Some(Path::new("run-test")), &storage)?.session_id,
                "run-test"
            );
            for path in [&stage, &upper, &storage] {
                assert_eq!(
                    resolve_path(ExecutionRecord::read, path)?.session_id,
                    "run-test"
                );
            }
            Ok(())
        })
    }

    #[test]
    fn last_scopes_a_local_run_index_to_its_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let nested = workspace.join("nested");
        fs::create_dir_all(&nested).unwrap();
        for (id, launch_dir, started_at) in [
            ("older-outer", &workspace, 1),
            ("newer-outer", &workspace, 2),
            ("nested", &nested, 3),
        ] {
            let storage = temp.path().join(id);
            let stage = storage.join("stage");
            let upper = stage.join("upper");
            fs::create_dir_all(&upper).unwrap();
            let mut run = record(&storage, &stage, &upper);
            run.session_id = id.into();
            run.workspace = Some(launch_dir.clone());
            run.started_at_unix_ms = started_at;
            run.write().unwrap();
            run.register_discovery(&workspace).unwrap();
        }
        let stale = SessionIndex {
            session_id: "stale".into(),
            stage_dir: temp.path().join("removed-stage"),
        };
        fs::write(
            session_index_path(&workspace, &stale.session_id),
            serde_json::to_vec(&stale).unwrap(),
        )
        .unwrap();
        assert_eq!(
            resolve_last(ExecutionRecord::read, &workspace)
                .unwrap()
                .session_id,
            "newer-outer"
        );
        assert_eq!(
            resolve_path(ExecutionRecord::read, &workspace)
                .unwrap()
                .session_id,
            "nested"
        );

        let unreadable = session_index_path(&workspace, "unreadable");
        fs::create_dir(&unreadable).unwrap();
        let error = resolve_last(ExecutionRecord::read, &workspace).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&unreadable.display().to_string())
        );
        assert_eq!(
            resolve_path(
                ExecutionRecord::read,
                &temp.path().join("newer-outer/stage")
            )
            .unwrap()
            .session_id,
            "newer-outer"
        );
    }

    #[test]
    fn last_does_not_fall_back_to_a_run_from_another_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();

        // No Run is registered for `workspace`; `last` must not silently return
        // a Run that belongs to some other workspace.
        let error = resolve_last(ExecutionRecord::read, &workspace)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("no pVisor Run found for the current workspace"),
            "{error}"
        );
    }
}
