//! Read-only planning and explicitly scoped apply orchestration. No terminal policy.
use super::{ServiceContext, SessionSelection, SessionService, StageAccess, check_selected_record};
use crate::runtime::{ApplySelection, ChangeEntry, ExecutionRecord, OverlayState};
use anyhow::{Context, ensure};
use pvisor_overlay_core::apply as core;
use pvisor_overlay_core::apply::CompiledApplySelection;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    os::unix::{
        fs::MetadataExt,
        io::{AsRawFd, FromRawFd},
    },
    path::{Component, Path, PathBuf},
};

/// Explicit SessionSpec metadata opt-in. Ordinary spawn does not set this key.
pub const PROJECT_APPLY_SCOPE_KEY: &str = "pvisor.project_apply_scope";

/// Versioned project directory identity captured before launching an Execution.
/// Deserialization alone grants no authority: consumers revalidate the directory
/// identity and completion binding. Symlink components and filesystem root fail.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProjectApplyScope {
    /// Contract version; only 1 is supported.
    pub version: u32,
    /// Existing canonical absolute project directory, never `/`.
    pub root: PathBuf,
    /// Device captured from the opened, no-follow directory.
    pub device: u64,
    /// Inode captured from the opened, no-follow directory.
    pub inode: u64,
}
impl ProjectApplyScope {
    /// Capture an existing canonical absolute directory without following symlinks.
    /// Does not create storage or change normal spawn behavior.
    pub fn capture(root: &Path) -> anyhow::Result<Self> {
        let file = open_project(root)?;
        let metadata = file.metadata()?;
        Ok(Self {
            version: 1,
            root: root.to_path_buf(),
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    /// Check version, canonical spelling, no-follow traversal and current identity.
    /// Rebinding fails closed; this does not reserve the path against other writers.
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(self.version == 1, "unsupported project apply scope version");
        let metadata = open_project(&self.root)?.metadata()?;
        ensure!(
            metadata.dev() == self.device && metadata.ino() == self.inode,
            "project apply root identity changed"
        );
        Ok(())
    }

    pub(crate) fn validate_target(&self, target: &Path) -> anyhow::Result<()> {
        ensure!(
            target
                .canonicalize()
                .with_context(|| format!("resolve recorded apply target {}", target.display()))?
                == self.root,
            "recorded apply target no longer resolves to the original project directory"
        );
        self.validate()
    }

    pub(crate) fn apply_selected(
        &self,
        overlay: &mut pvisor_core::overlay::OverlayRecord,
        lowers: &[PathBuf],
        selection: &ApplySelection,
    ) -> Result<pvisor_core::overlay::ApplyOutcome, core::OverlayError> {
        core::apply_overlay_selected_checked(overlay, lowers, selection, |path| {
            self.validate_target(path)
                .map_err(|error| core::OverlayError::Apply(format!("{error:#}")))
        })
    }

    fn boundary(&self) -> anyhow::Result<core::ProjectApplyBoundary> {
        self.validate()?;
        Ok(core::ProjectApplyBoundary {
            target: self.root.clone(),
            overlay_prefix: self.root.strip_prefix("/")?.to_path_buf(),
            device: self.device,
            inode: self.inode,
        })
    }
}
fn open_project(root: &Path) -> anyhow::Result<File> {
    ensure!(
        root.is_absolute() && root != Path::new("/"),
        "project root must be absolute and not '/'"
    );
    ensure!(
        !root
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir)),
        "project root must be canonical"
    );
    ensure!(
        root.canonicalize()? == root,
        "project root must use canonical spelling without symlinks"
    );
    let mut directory = File::open("/")?;
    for part in root.components() {
        if let Component::Normal(name) = part {
            use std::os::unix::ffi::OsStrExt;
            let name = std::ffi::CString::new(name.as_bytes())?;
            let fd = unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(std::io::Error::last_os_error())
                    .context("open project root without following symlinks");
            }
            directory = unsafe { File::from_raw_fd(fd) };
        }
    }
    let metadata = directory.metadata()?;
    let root_metadata = File::open("/")?.metadata()?;
    ensure!(
        metadata.dev() != root_metadata.dev() || metadata.ino() != root_metadata.ino(),
        "project root cannot have filesystem root '/' identity"
    );
    Ok(directory)
}

/// One frontend-independent preview or execution request. Empty positive
/// selection is only permitted for preview; interactive selection belongs to CLI.
pub struct ApplyCommandRequest {
    /// Selector resolved once, then pinned under all mutation locks.
    pub session: SessionSelection,

    /// Explicit privileged system-root mode with unchanged UID/storage checks.
    pub rootfs: bool,
    /// Strict scope-relative paths and existing git-style include/exclude globs.
    pub selection: ApplySelection,
    /// Select the complete scope; may combine with exclusions, not paths/includes.
    pub all: bool,
    /// Plan without recovery, ledger publication or stage consumption.
    pub dry_run: bool,
    /// Inventory `plan` or selection-bound `approval_id` from preview.
    /// A mismatch blocks execution; callers must retain the approved value.
    pub expected_plan: Option<String>,
}
/// Pinned source identity; stage is never re-resolved from `last` during execution.
#[derive(Debug, Clone, Serialize)]
pub struct ApplyCommandSource {
    /// Canonical version selected for historical writeback, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_version: Option<String>,
    pub session_id: String,
    pub stage: PathBuf,
    pub execution_id: Option<String>,
    pub generation: Option<u64>,
}
/// Resolved authority; kind is `project` or `rootfs`.
#[derive(Debug, Clone, Serialize)]
pub struct ApplyCommandScope {
    pub kind: String,
    pub target: Option<PathBuf>,
}
/// Remaining changes. Unknown observations are null, never fabricated zeroes.
#[derive(Debug, Clone, Serialize, Default)]
pub struct ApplyCommandRemaining {
    pub in_scope: Option<usize>,
    pub outside_scope: Option<usize>,
}
/// Execution evidence. Counts are reported only from confirmed committed intent.
#[derive(Debug, Clone, Serialize)]
pub struct ApplyCommandExecution {
    pub apply_id: Option<String>,
    pub applied: Option<usize>,
    /// Retain and reconcile the stage; includes committed backup-cleanup failures.
    pub recovery_required: bool,
    /// The matching attempt was read back from the durable ledger.
    pub ledger_confirmed: bool,
    pub error: Option<String>,
}
/// Admitted picker inventory for this request's scope and exclusions.
///
/// This is a read-only snapshot, not authorization to apply. Planning conflicts
/// may still block the selected set; preview and execution must revalidate it.
#[derive(Debug, Clone, Serialize)]
pub struct ApplyCommandPicker {
    /// Zero-based indices into this response's `candidates` excluded by the
    /// request, including ancestor-directory matches. Positive selection does
    /// not affect this list. Indices avoid lossy encoding of non-UTF-8 paths
    /// and are valid only for the inventory in this same response.
    pub excluded: Vec<usize>,
}
/// JSON schema 1 response. `mode` is preview/execute and `status` is
/// ready/applied/no_changes/blocked/error;
/// selected and required are separate, scope-relative change records. Candidates
/// remain available to frontend pickers even when planning detects a conflict.
#[derive(Debug, Clone, Serialize)]
pub struct ApplyCommandResponse {
    pub schema_version: u32,
    pub operation: String,
    pub mode: String,
    pub status: String,
    pub source: ApplyCommandSource,
    pub scope: ApplyCommandScope,
    pub selected: Vec<ChangeEntry>,
    pub required: Vec<ChangeEntry>,
    pub blockers: Vec<String>,
    pub remaining: ApplyCommandRemaining,
    pub execution: Option<ApplyCommandExecution>,
    pub candidates: Vec<ChangeEntry>,
    /// Inventory identity shared with review, independent of path selection.
    pub plan: Option<String>,
    /// Binds this inventory, scope, exact request, selected entries and dependencies.
    /// Only emitted for nonempty ready previews. Not proof of human approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    /// Present after inventory admission, even if the selected set conflicts.
    /// Absent when admission fails, including pending apply or discarded stage.
    /// Existing JSON fields retain their schema 1 meanings.
    pub picker: Option<ApplyCommandPicker>,
}
impl SessionService {
    /// Plan and optionally execute under Session directory, ExecutionSession and Execution
    /// leases. Admission failures after resolution are structured blocked results.
    /// No interaction, implicit recovery or scope expansion is performed.
    pub fn apply_command(
        context: &ServiceContext<'_>,
        request: ApplyCommandRequest,
    ) -> anyhow::Result<ApplyCommandResponse> {
        Self::apply_with_observer(context, request, None, |_, _| Ok(()))
    }

    /// Collect additional preview evidence while the selected stage is locked.
    /// Rejects execution requests. Calls `observe` once for a ready, nonempty
    /// selection, never for a blocked plan. The callback must not mutate the
    /// stage, acquire leases or wait for input. Its failure blocks the preview.
    /// Locks are released before returning; execution must revalidate the plan.
    pub fn observe_apply_preview(
        context: &ServiceContext<'_>,
        request: ApplyCommandRequest,
        observe: impl FnOnce(&ExecutionRecord, &ApplyCommandResponse) -> anyhow::Result<()>,
    ) -> anyhow::Result<ApplyCommandResponse> {
        ensure!(request.dry_run, "preview observation requires a dry run");
        Self::apply_with_observer(context, request, None, observe)
    }

    /// Preview or accept one stopped workspace version using the original
    /// project scope. The observer runs only during a locked preview. A write
    /// has its own ledger and never consumes the current proposal.
    pub fn apply_version(
        context: &ServiceContext<'_>,
        request: ApplyCommandRequest,
        version: &str,
        observe: impl FnOnce(&ExecutionRecord, &ApplyCommandResponse) -> anyhow::Result<()>,
    ) -> anyhow::Result<ApplyCommandResponse> {
        ensure!(!request.rootfs, "historical apply is project-only");
        Self::apply_with_observer(context, request, Some(version), observe)
    }

    fn apply_with_observer(
        context: &ServiceContext<'_>,
        request: ApplyCommandRequest,
        version: Option<&str>,
        observe: impl FnOnce(&ExecutionRecord, &ApplyCommandResponse) -> anyhow::Result<()>,
    ) -> anyhow::Result<ApplyCommandResponse> {
        let selected = Self::resolve(&ServiceContext::default(), &request.session)?;
        let mut response = ApplyCommandResponse {
            schema_version: 1,
            operation: "apply".into(),
            mode: if request.dry_run {
                "preview"
            } else {
                "execute"
            }
            .into(),
            status: "blocked".into(),
            source: ApplyCommandSource {
                workspace_version: None,
                session_id: selected.session_id.clone(),
                stage: selected.stage_dir(),
                execution_id: selected.execution_id.clone(),
                generation: selected.overlay.as_ref().map(|o| o.generation),
            },
            scope: ApplyCommandScope {
                kind: if request.rootfs { "rootfs" } else { "project" }.into(),
                target: None,
            },
            selected: vec![],
            required: vec![],
            blockers: vec![],
            remaining: Default::default(),
            execution: None,
            candidates: vec![],
            plan: None,
            approval_id: None,
            picker: None,
        };
        if let Err(error) = command(
            context,
            &selected,
            &request,
            version,
            &mut response,
            observe,
        ) {
            response.approval_id = None;
            let error = format!("{error:#}");
            response.blockers.push(error.clone());
            if let Some(execution) = &mut response.execution {
                execution.error = Some(error);
                response.status = "error".into();
            } else {
                response.status = "blocked".into();
            }
        }
        Ok(response)
    }
}
fn command(
    context: &ServiceContext<'_>,
    selected: &ExecutionRecord,
    request: &ApplyCommandRequest,
    version: Option<&str>,
    response: &mut ApplyCommandResponse,
    observe: impl FnOnce(&ExecutionRecord, &ApplyCommandResponse) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    validate_apply_source(selected, &request.session)?;
    context.check(selected)?;
    let access = if request.dry_run {
        StageAccess::Observe
    } else {
        StageAccess::Mutate
    };
    let _directory = match access {
        StageAccess::Observe => crate::runtime::SessionDirectoryLock::observe_existing(selected)?,
        StageAccess::Mutate => {
            crate::runtime::SessionDirectoryLock::acquire(selected, "apply-command")?
        }
    };
    let _session = super::lock_selected_session_mode(context, selected, access)?;
    validate_selection(request)?;
    let mut projection: Option<tempfile::TempDir> = None;
    let revision: Option<String>;
    let _lease;
    #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
    let history;
    let mut record;
    let mut overlay;
    if let Some(version) = version {
        #[cfg(not(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64")))]
        anyhow::bail!("applying version {version} requires Linux x86-64 with lsm-stage");
        #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
        {
            history = SessionService::workspace_versions(context, &request.session)?;
            record = history.record().clone();
            check_selected_record(selected, &record)?;
            super::versions::check_writebacks(&record)?;
            let root = if request.dry_run {
                record.stage_dir()
            } else {
                let root = record.stage_dir().join("version-writes");
                std::fs::create_dir_all(&root)?;
                ensure!(
                    root.canonicalize()? == root,
                    "invalid version writeback root"
                );
                root
            };
            let id = history.resolve(version)?.id.clone();
            response.source.workspace_version = Some(id.clone());
            let dir = tempfile::Builder::new()
                .prefix(&format!("{}-{id}-", crate::unix_now_ms()))
                .tempdir_in(root)?;
            let (view, key) = history.project(&id, dir.path())?;
            overlay = view;
            projection = Some(dir);
            revision = Some(key);
        }
    } else {
        revision = None;
        (record, _lease) = context.lock_stopped(selected, access)?;
        super::versions::check_writebacks(&record)?;
        overlay = record
            .overlay
            .clone()
            .context("this Session has no OverlayFS workspace")?;
    }
    let rootstage = overlay.target == Path::new("/");
    check_comparison_roots(&record, &overlay)?;
    let target_scope = record.project_apply_scope.as_ref().filter(|_| !rootstage);
    let boundary = if rootstage && !request.rootfs {
        let scope = record.project_apply_scope.as_ref().context("rootstage has no launch-time project apply contract; use explicit authorized --rootfs or recreate stage")?;
        ensure!(
            record.workspace.as_deref() == Some(scope.root.as_path()),
            "project apply scope must match recorded workspace"
        );
        Some(scope.boundary()?)
    } else {
        super::effects::validate_recorded_apply_target(&overlay.target, request.rootfs, unsafe {
            libc::geteuid()
        })?;
        if request.rootfs {
            super::effects::validate_rootfs_storage(&record.stage_dir())?;
        }
        None
    };
    let _owner = crate::runtime::owned_workspace::apply_owner(&record, &overlay)?;

    let base = record.storage.join(".overlay-lowers");
    ensure!(
        _owner.is_some()
            || (record.overlay_lowers.len() <= 1
                && record
                    .overlay_lowers
                    .first()
                    .is_none_or(|p| p == &overlay.target || p.starts_with(&base))),
        "composed read-only layers cannot be applied"
    );
    let lowers = inventory_lowers(&record, &overlay).to_vec();

    let prefix = boundary.as_ref().map(|b| b.overlay_prefix.as_path());
    response.scope.target = Some(
        boundary
            .as_ref()
            .map_or_else(|| overlay.target.clone(), |b| b.target.clone()),
    );
    let inventory = core::ApplyInventory::read(&overlay, &lowers)?;
    let changes = inventory.changes();
    response.candidates = changes
        .iter()
        .filter(|c| in_scope(&c.relative_path(), prefix))
        .map(|c| relative_change(c, prefix))
        .collect();
    let selection = &request.selection;
    let scope_selection = CompiledApplySelection::compile(selection)?;
    response.plan = Some(plan_token(
        &record,
        &overlay,
        changes,
        boundary.as_ref(),
        &core::load_apply_records(&overlay.stage_dir)?,
        revision.as_deref(),
    )?);
    let (approval, review) = match request.expected_plan.as_deref() {
        Some(id) if id.starts_with("selection-v1:") => (Some(id), None),
        id => (None, id),
    };
    if let Some(expected) = review {
        ensure!(
            Some(expected) == response.plan.as_deref(),
            "apply plan changed (reviewed source changed); review again before applying"
        );
    }
    ensure!(
        overlay.state != OverlayState::Discarded,
        "stage was dropped; changes cannot be recovered"
    );
    if overlay.state != OverlayState::Applied {
        // Offer selection adjustment only after all global Core admission checks.
        // Applied stages retain their existing successful no-op behavior below.
        core::check_apply_inventory(&overlay, boundary.as_ref())?;
    }
    response.picker = Some(ApplyCommandPicker {
        excluded: response
            .candidates
            .iter()
            .enumerate()
            .filter_map(|(index, change)| {
                scope_selection
                    .excluded(&change.relative_path())
                    .then_some(index)
            })
            .collect(),
    });
    // An empty picker requests inventory, not Core's implicit selection of all.
    let inventory_only =
        !request.all && selection.paths.is_empty() && selection.includes.is_empty();
    if overlay.state == OverlayState::Applied
        || inventory_only
        || !response
            .candidates
            .iter()
            .any(|change| scope_selection.matches(&change.relative_path()))
    {
        ensure!(
            approval.is_none(),
            "apply plan changed (approved selection no longer matches); preview again"
        );
        set_remaining(response, changes, prefix);
        response.status = if request.dry_run && selection.paths.is_empty() {
            "ready"
        } else {
            "no_changes"
        }
        .into();
        return Ok(());
    }
    let mapped = map_selection(selection, &scope_selection, prefix)?;
    let compiled = if prefix.is_some() {
        CompiledApplySelection::compile(&mapped)?
    } else {
        scope_selection
    };
    let total = changes.len();
    let preview = inventory.preview(&compiled, boundary.as_ref())?;
    let applied_paths: std::collections::HashSet<_> = preview
        .selected
        .iter()
        .chain(&preview.required)
        .map(ChangeEntry::relative_path)
        .collect();
    response.remaining = ApplyCommandRemaining {
        in_scope: Some(
            preview
                .candidates
                .iter()
                .filter(|change| !applied_paths.contains(&change.relative_path()))
                .count(),
        ),
        outside_scope: Some(total - preview.candidates.len()),
    };
    response.selected = preview
        .selected
        .iter()
        .map(|c| relative_change(c, prefix))
        .collect();
    response.required = preview
        .required
        .iter()
        .map(|c| relative_change(c, prefix))
        .collect();
    if approval.is_some()
        || request.dry_run && (!response.selected.is_empty() || !response.required.is_empty())
    {
        let binding = serde_json::to_vec(&(
            &response.plan,
            &response.scope,
            request.all,
            &request.selection,
            &response.selected,
            &response.required,
        ))?;
        let id = format!("selection-v1:{}", blake3::hash(&binding).to_hex());
        ensure!(
            approval.is_none_or(|expected| expected == id),
            "apply plan changed (approved selection or inventory changed); preview again before applying"
        );
        if request.dry_run {
            response.approval_id = Some(id);
        }
    }
    if request.dry_run {
        response.status = "ready".into();
        if !response.selected.is_empty() || !response.required.is_empty() {
            let mut view = record.clone();
            view.overlay = Some(overlay.clone());
            observe(&view, response)?;
        }
        return Ok(());
    }
    if preview.selected.is_empty() && preview.required.is_empty() {
        response.status = "no_changes".into();
        return Ok(());
    }
    if approval.is_none() && !request.rootfs && !selection.paths.is_empty() {
        check_path_ambiguity(response, &selection.paths, &std::env::current_dir()?)?;
    }
    context.check(&record)?;
    if let Some(scope) = &record.project_apply_scope {
        scope.validate()?;
    }
    let current = ExecutionRecord::read(&record.stage_dir())?;
    check_selected_record(&record, &current)?;
    ensure!(
        current.project_apply_scope == record.project_apply_scope
            && current.workspace == record.workspace
            && current.stage_dir() == record.stage_dir()
            && current.overlay.as_ref().map(|o| &o.target)
                == record.overlay.as_ref().map(|o| &o.target),
        "stage or target contract changed before execution"
    );
    let generation = overlay
        .generation
        .checked_add(1)
        .context("workspace generation exhausted")?;
    let before = core::load_apply_records(&overlay.stage_dir)?;
    if let Some(dir) = projection.take() {
        // Recovery must retain the independent ledger even on a partial write.
        File::open(dir.path().parent().context("missing ledger root")?)?.sync_all()?;
        let _ = dir.keep();
    }
    response.remaining = ApplyCommandRemaining::default();
    let result = if let Some(boundary) = &boundary {
        core::apply_overlay_selected_scoped(&mut overlay, &lowers, &mapped, boundary)
    } else if let Some(scope) = target_scope {
        scope.apply_selected(&mut overlay, &lowers, &mapped)
    } else {
        core::apply_overlay_selected(&mut overlay, &lowers, &mapped)
    };
    // Observe durable evidence even when publication/pruning failed partway through.
    let ledger = core::load_apply_records(&overlay.stage_dir);
    response.execution = Some(apply_execution_evidence(
        &before,
        ledger.as_ref().ok().map(Vec::as_slice),
        result.as_ref().err(),
    ));
    let outcome = result?;
    ledger.context("cannot confirm apply ledger after execution")?;
    set_remaining(response, &outcome.remaining, prefix);
    if revision.is_some() {
        if overlay.state == OverlayState::Staged {
            core::discard_overlay(&mut overlay)
                .context("writeback committed but private projection cleanup failed")?;
        }
        response.status = "applied".into();
        return Ok(());
    }
    overlay.generation = generation;
    record.overlay = Some(overlay);
    record.overlay_lowers = lowers;
    record
        .write()
        .context("apply committed but Run projection publication failed; reconcile before retry")?;
    response.status = "applied".into();
    Ok(())
}
// An inventory ID alone does not confirm which of two same-named paths was intended.
fn check_path_ambiguity(
    response: &ApplyCommandResponse,
    paths: &[PathBuf],
    cwd: &Path,
) -> anyhow::Result<()> {
    let target = response
        .scope
        .target
        .as_deref()
        .context("missing project target")?;
    let Ok(subdir) = cwd.strip_prefix(target.canonicalize()?) else {
        return Ok(());
    };
    if subdir.as_os_str().is_empty() {
        return Ok(());
    }
    for path in paths {
        let relative: PathBuf = path
            .components()
            .filter(|c| *c != Component::CurDir)
            .collect();
        let local = subdir.join(&relative);
        if response
            .selected
            .iter()
            .any(|c| c.relative_path().starts_with(&relative))
            && response
                .candidates
                .iter()
                .any(|c| c.relative_path().starts_with(&local))
        {
            anyhow::bail!(
                "ambiguous --path {path:?}: paths are relative to project root {target:?}, not the current directory. Both {relative:?} and {local:?} match staged changes. Preview the intended project-relative path with --dry-run --diff and confirm with --approved, or use --interactive"
            );
        }
    }
    Ok(())
}

fn apply_execution_evidence(
    before: &[core::ApplyRecord],
    ledger: Option<&[core::ApplyRecord]>,
    error: Option<&core::OverlayError>,
) -> ApplyCommandExecution {
    let failure = match error {
        Some(core::OverlayError::ApplyFailure(failure)) => Some(failure),
        _ => None,
    };
    let intent = ledger.and_then(|records| {
        records.iter().rev().find(|intent| match failure {
            Some(failure) => intent.apply_id == failure.apply_id,
            None => !before.iter().any(|old| old.apply_id == intent.apply_id),
        })
    });
    let committed =
        intent.filter(|intent| intent.state == pvisor_core::overlay::ApplyRecordState::Committed);
    ApplyCommandExecution {
        apply_id: failure
            .map(|failure| failure.apply_id.clone())
            .or_else(|| intent.map(|intent| intent.apply_id.clone())),
        applied: committed.map(|intent| intent.changes.len()),
        recovery_required: failure.is_some()
            || ledger.is_none()
            || (intent.is_some() && committed.is_none()),
        ledger_confirmed: intent.is_some(),
        error: None,
    }
}

fn validate_apply_source(
    record: &ExecutionRecord,
    selection: &SessionSelection,
) -> anyhow::Result<()> {
    let selector = selection.selector.as_deref();
    let implicit = selector.is_none() || selector == Some(Path::new("last"));
    if selector == Some(Path::new(&record.session_id)) && !selector.unwrap().exists() {
        return Ok(());
    }
    let candidate = if implicit {
        std::env::current_dir()?
    } else {
        selector.unwrap().to_path_buf()
    };
    let candidate = super::paths::fork_stage_candidate(&candidate)?;
    if let Some(overlay) = &record.overlay {
        let upper = super::paths::fork_stage_candidate(overlay.upper.path())?;
        ensure!(
            !candidate.starts_with(&upper),
            "apply source cannot be an upper directory or a path inside it; select the Session id, stage directory or workspace"
        );
    }
    if !implicit {
        let mut allowed = vec![record.stage_dir()];
        if let Some(workspace) = &record.workspace {
            allowed.push(workspace.clone());
        }
        if let Some(overlay) = &record.overlay
            && overlay.target != Path::new("/")
        {
            allowed.push(overlay.target.clone());
        }
        if let Some(session) = crate::Session::read(record)? {
            allowed.push(session.root().to_path_buf());
        }
        ensure!(
            allowed
                .iter()
                .any(|path| super::paths::fork_stage_candidate(path)
                    .is_ok_and(|path| path == candidate)),
            "apply source must be a Session id, stage directory or workspace, not an internal record or workspace child path"
        );
    }
    Ok(())
}

fn in_scope(path: &Path, prefix: Option<&Path>) -> bool {
    prefix.is_none_or(|p| path != p && path.starts_with(p))
}
fn set_remaining(
    response: &mut ApplyCommandResponse,
    changes: &[ChangeEntry],
    prefix: Option<&Path>,
) {
    let inside = changes
        .iter()
        .filter(|c| in_scope(&c.relative_path(), prefix))
        .count();
    response.remaining = ApplyCommandRemaining {
        in_scope: Some(inside),
        outside_scope: Some(changes.len() - inside),
    };
}
fn relative_change(change: &ChangeEntry, prefix: Option<&Path>) -> ChangeEntry {
    use std::os::unix::ffi::OsStrExt;
    let mut change = change.clone();
    if let Some(prefix) = prefix {
        let path = change.relative_path();
        if let Ok(relative) = path.strip_prefix(prefix) {
            change.path = relative.to_string_lossy().into_owned();
            change.path_bytes = relative
                .to_str()
                .is_none()
                .then(|| relative.as_os_str().as_bytes().to_vec());
        }
    }
    change
}
fn strict_relative(path: &Path) -> anyhow::Result<()> {
    ensure!(
        !path.is_absolute()
            && !path.as_os_str().is_empty()
            && !path.components().any(|c| matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )),
        "apply selection must be relative without '..': {}",
        path.display()
    );
    Ok(())
}
fn validate_selection(request: &ApplyCommandRequest) -> anyhow::Result<()> {
    ensure!(
        !request.all
            || (request.selection.paths.is_empty() && request.selection.includes.is_empty()),
        "all allows exclusions, not paths or includes"
    );
    ensure!(
        request.dry_run
            || request.all
            || !request.selection.paths.is_empty()
            || !request.selection.includes.is_empty(),
        "execution requires all or explicit positive selection; interactive selection belongs to CLI"
    );
    for path in &request.selection.paths {
        strict_relative(path)?;
    }
    for pattern in request
        .selection
        .includes
        .iter()
        .chain(&request.selection.excludes)
    {
        strict_relative(Path::new(pattern))?;
    }
    Ok(())
}
fn map_selection(
    selection: &ApplySelection,
    compiled: &CompiledApplySelection,
    prefix: Option<&Path>,
) -> anyhow::Result<ApplySelection> {
    let Some(prefix) = prefix else {
        return Ok(selection.clone());
    };
    // A path selects its descendants; a glob matching a directory does not.
    let paths = if !selection.paths.is_empty() || !selection.includes.is_empty() {
        selection
            .paths
            .iter()
            .map(|path| prefix.join(path))
            .collect()
    } else {
        vec![prefix.to_path_buf()]
    };
    if selection.includes.is_empty() && selection.excludes.is_empty() {
        return Ok(ApplySelection {
            paths,
            ..Default::default()
        });
    }
    let text = prefix.to_str().context("project prefix is not UTF-8")?;
    let literal = globset::escape(text).replace('\\', "\\\\");
    let scoped = |pattern: &String| format!("{literal}/{pattern}");
    let mut excludes: Vec<_> = selection.excludes.iter().map(scoped).collect();
    if compiled.excluded(Path::new("")) {
        excludes.push(literal.clone());
    }
    Ok(ApplySelection {
        paths,
        includes: selection.includes.iter().map(scoped).collect(),
        excludes,
    })
}

pub(super) fn check_comparison_roots(
    record: &ExecutionRecord,
    overlay: &pvisor_core::overlay::OverlayRecord,
) -> anyhow::Result<()> {
    if let Some(scope) = &record.project_apply_scope {
        if overlay.target == Path::new("/") {
            scope.validate()?;
        } else {
            scope.validate_target(&overlay.target)?;
        }
    }
    for root in std::iter::once(&overlay.target).chain(&record.overlay_lowers) {
        std::fs::read_dir(root)
            .with_context(|| format!("comparison target unavailable: {root:?}; preserve the stage and check the original workspace"))?;
    }
    Ok(())
}

pub(super) fn inventory_lowers<'a>(
    record: &'a ExecutionRecord,
    overlay: &'a pvisor_core::overlay::OverlayRecord,
) -> &'a [PathBuf] {
    if record.overlay_lowers.is_empty() {
        std::slice::from_ref(&overlay.target)
    } else {
        &record.overlay_lowers
    }
}

pub(super) fn review_plan(
    record: &ExecutionRecord,
    overlay: &pvisor_core::overlay::OverlayRecord,
    changes: &[ChangeEntry],
) -> anyhow::Result<String> {
    review_plan_with_ledger(
        record,
        overlay,
        changes,
        &core::load_apply_records(&overlay.stage_dir)?,
    )
}

pub(super) fn review_plan_with_ledger(
    record: &ExecutionRecord,
    overlay: &pvisor_core::overlay::OverlayRecord,
    changes: &[ChangeEntry],
    ledger: &[core::ApplyRecord],
) -> anyhow::Result<String> {
    let boundary = if overlay.target == Path::new("/") {
        record
            .project_apply_scope
            .as_ref()
            .map(ProjectApplyScope::boundary)
            .transpose()?
    } else {
        None
    };
    plan_token(record, overlay, changes, boundary.as_ref(), ledger, None)
}

fn plan_token(
    record: &ExecutionRecord,
    overlay: &pvisor_core::overlay::OverlayRecord,
    changes: &[ChangeEntry],
    boundary: Option<&core::ProjectApplyBoundary>,
    ledger: &[core::ApplyRecord],
    revision: Option<&str>,
) -> anyhow::Result<String> {
    // A partial apply can commit before run.json publishes its new generation.
    ensure!(
        ledger
            .iter()
            .all(|entry| entry.state == core::ApplyRecordState::Committed),
        "pending apply requires explicit reconciliation; preview never recovers or consumes intent"
    );
    let target = boundary.map_or(&overlay.target, |b| &b.target);
    let mut hash = blake3::Hasher::new();
    // Historical previews rebuild private uppers. Bind their authenticated
    // receipt and original stage, not the temporary path or inode numbers.
    let identity = if let Some(revision) = revision {
        hash.update(revision.as_bytes());
        hash.update(&serde_json::to_vec(&super::versions::writebacks(record)?)?);
        record
            .overlay
            .as_ref()
            .context("missing original workspace")?
    } else {
        overlay
    };
    hash.update(&serde_json::to_vec(&(
        &record.owner_session_id,
        &record.session_id,
        &record.execution_id,
        record.stage_dir(),
        identity,
        &record.overlay_lowers,
        &record.project_apply_scope,
        ledger.last().map(|entry| &entry.apply_id),
        target,
        boundary,
        changes,
    ))?);
    let metadata = std::fs::symlink_metadata(target)?;
    hash.update(&serde_json::to_vec(&(
        metadata.dev(),
        metadata.ino(),
        metadata.mode(),
    ))?);
    let observed;
    let backing = if overlay.state == OverlayState::Staged {
        // A seal describes intent. Bind approval to the backing tree visible now as well.
        observed = core::observed_upper_changes(overlay, inventory_lowers(record, overlay))?;
        hash.update(&serde_json::to_vec(&observed)?);
        if overlay.target != Path::new("/") {
            for change in changes {
                let current = pvisor_overlay_core::fingerprint_at(target, &change.relative_path())?;
                hash.update(&serde_json::to_vec(&current)?);
            }
        }
        observed.as_slice()
    } else {
        changes
    };
    for change in backing {
        let path = overlay.upper.path().join(change.relative_path());
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if revision.is_none() {
                    hash.update(&serde_json::to_vec(&(
                        metadata.dev(),
                        metadata.ino(),
                        metadata.mode(),
                        metadata.len(),
                        metadata.mtime(),
                        metadata.mtime_nsec(),
                        metadata.ctime(),
                        metadata.ctime_nsec(),
                    ))?);
                } else {
                    hash.update(&serde_json::to_vec(&(
                        metadata.mode(),
                        metadata.len(),
                        metadata.uid(),
                        metadata.gid(),
                    ))?);
                }
                if metadata.is_file() {
                    use std::os::unix::fs::OpenOptionsExt;
                    let mut file = std::fs::OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(&path)?;
                    let opened = file.metadata()?;
                    ensure!(
                        opened.is_file()
                            && opened.dev() == metadata.dev()
                            && opened.ino() == metadata.ino(),
                        "staged file replaced while reading the apply plan"
                    );
                    use std::io::Read;
                    let copied = std::io::copy(&mut (&mut file).take(metadata.len()), &mut hash)?;
                    let after = file.metadata()?;
                    ensure!(
                        copied == metadata.len()
                            && after.len() == copied
                            && (after.ctime(), after.ctime_nsec())
                                == (metadata.ctime(), metadata.ctime_nsec()),
                        "staged file changed while reading the apply plan"
                    );
                } else if metadata.is_symlink() {
                    use std::os::unix::ffi::OsStrExt;
                    let link = std::fs::read_link(path)?;
                    hash.update(&serde_json::to_vec(link.as_os_str().as_bytes())?);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && change.new_type.is_none() => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(hash.finalize().to_hex().to_string())
}

#[cfg(test)]
mod selection_contract_tests {
    #[test]
    fn typed_apply_failure_keeps_identity_and_requires_reconciliation() {
        for (name, state, ledger_confirmed, applied_confirmed) in [
            (
                "committed cleanup",
                core::ApplyRecordState::Committed,
                true,
                true,
            ),
            (
                "unreadable ledger",
                core::ApplyRecordState::Committed,
                false,
                false,
            ),
            (
                "uncommitted ledger",
                core::ApplyRecordState::Prepared,
                true,
                false,
            ),
        ] {
            let records = [core::ApplyRecord {
                schema_version: pvisor_core::overlay::APPLY_LEDGER_SCHEMA_VERSION,
                apply_id: "cleanup-attempt".into(),
                created_at_unix_ms: 1,
                overlay_id: "overlay".into(),
                overlay_generation: 0,
                target: "/target".into(),
                selection: Default::default(),
                changes: vec![],
                planned_paths: vec![],
                preimages: vec![],
                state,
                remaining_changes: 0,
            }];
            let failure = core::OverlayError::ApplyFailure(core::ApplyFailure {
                apply_id: "cleanup-attempt".into(),
                last_confirmed: Some(core::ApplyRecordState::Committed),
                source: Box::new(core::OverlayError::Io(std::io::Error::other(
                    "cleanup failed",
                ))),
            });
            // Recovery can fail on an old committed attempt before allocating a new one.
            let execution = apply_execution_evidence(
                &records,
                ledger_confirmed.then_some(records.as_slice()),
                Some(&failure),
            );
            assert_eq!(execution.apply_id.as_deref(), Some("cleanup-attempt"));
            assert!(execution.recovery_required, "{name}");
            assert_eq!(execution.ledger_confirmed, ledger_confirmed, "{name}");
            assert_eq!(execution.applied, applied_confirmed.then_some(0), "{name}");
            assert_eq!(
                serde_json::to_value(execution).unwrap()["recovery_required"],
                true
            );
        }
    }

    #[test]
    fn pre_admission_failure_with_readable_empty_ledger_needs_no_recovery() {
        let failure = core::OverlayError::Apply("validation failed".into());
        let execution = apply_execution_evidence(&[], Some(&[]), Some(&failure));
        assert!(execution.apply_id.is_none() && execution.applied.is_none());
        assert!(!execution.recovery_required && !execution.ledger_confirmed);
    }

    use super::*;

    #[rstest::rstest]
    #[case::directory_glob(vec![], vec!["out"], vec!["out"])]
    #[case::wildcard(vec![], vec!["*"], vec!["out", "other"])]
    #[case::recursive_path(vec!["out"], vec![], vec!["out", "out/note"])]
    #[case::mixed(vec!["other"], vec!["out"], vec!["out", "other", "other/note"])]
    fn project_mapping_preserves_scope_relative_selection(
        #[case] paths: Vec<&str>,
        #[case] includes: Vec<&str>,
        #[case] expected: Vec<&str>,
    ) {
        let prefix = Path::new(r"work/[app]*\test");
        let selection = ApplySelection {
            paths: paths.into_iter().map(PathBuf::from).collect(),
            includes: includes.into_iter().map(String::from).collect(),
            excludes: vec!["**/private".into()],
        };
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        let stage = root.path().join("stage");
        let upper = stage.join("upper");
        std::fs::create_dir_all(target.join(prefix)).unwrap();
        for name in ["out/note", "out/private", "other/note"] {
            let path = upper.join(prefix).join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"candidate").unwrap();
        }
        let record = core::OverlayRecord {
            id: "selection".into(),
            generation: 0,
            target: target.clone(),
            baseline_lower: None,
            upper: core::OverlayUpper {
                upper_dir: upper,
                work_dir: stage.join("work"),
            },
            merged_dir: stage.join("merged"),
            stage_dir: stage,
            excluded_paths: vec![],
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        let compiled = CompiledApplySelection::compile(&selection).unwrap();
        let mapped = map_selection(&selection, &compiled, Some(prefix)).unwrap();
        let plan = core::plan_overlay_apply(&record, &[target], &mapped).unwrap();
        let selected = plan
            .selected
            .iter()
            .map(ChangeEntry::relative_path)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            selected,
            expected.iter().map(|name| prefix.join(name)).collect()
        );
    }

    #[test]
    fn picker_and_rootstage_mapping_share_scope_relative_ancestor_exclusions() {
        let selection = ApplySelection {
            excludes: vec!["build".into(), "*.log".into()],
            ..Default::default()
        };
        let compiled = CompiledApplySelection::compile(&selection).unwrap();
        let changes: Vec<ChangeEntry> = [
            "project/build/nested/file",
            "project/src/main.rs",
            "project/build-more/file",
            "project/output.log",
            "outside/file",
        ]
        .into_iter()
        .map(|path| {
            serde_json::from_value(serde_json::json!({"path": path, "kind": "added"})).unwrap()
        })
        .collect();
        let prefix = Some(Path::new("project"));
        let mapped = map_selection(&selection, &compiled, prefix).unwrap();
        let mapped = CompiledApplySelection::compile(&mapped).unwrap();
        let mut excluded = vec![];
        for change in &changes {
            let path = change.relative_path();
            if in_scope(&path, prefix) {
                let relative = relative_change(change, prefix).relative_path();
                assert_eq!(compiled.excluded(&relative), mapped.excluded(&path));
                if compiled.excluded(&relative) {
                    excluded.push(relative);
                } else {
                    assert!(mapped.requested(&path));
                }
            } else {
                assert!(!mapped.requested(&path));
            }
        }
        assert_eq!(
            excluded,
            [
                PathBuf::from("build/nested/file"),
                PathBuf::from("output.log")
            ]
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;

    fn fixture(root: &Path) -> ExecutionRecord {
        fixture_layout(root, false)
    }

    fn fixture_layout(root: &Path, nested_stage: bool) -> ExecutionRecord {
        let root = root.canonicalize().unwrap();
        let project = root.join("project");
        let stage = if nested_stage {
            project.join("experiment")
        } else {
            root.join("stage")
        };
        for directory in [
            &project,
            &stage,
            &stage.join("upper"),
            &stage.join("work"),
            &stage.join("merged"),
        ] {
            fs::create_dir_all(directory).unwrap();
        }
        for name in ["a", "b"] {
            fs::write(project.join(name), b"old").unwrap();
        }
        fs::write(root.join("environment"), b"old env").unwrap();
        let mut record = crate::execution_fixture::record(
            &stage,
            "apply-command",
            "execution-1",
            Some(Path::new("/")),
        );
        record.workspace = Some(project.clone());
        record.overlay_lowers = vec!["/".into()];
        let result = crate::execution_fixture::result(&record);
        record.state = crate::ExecutionRecordState::Running;
        record.finished_at_unix_ms = None;
        record.project_apply_scope = Some(ProjectApplyScope::capture(&project).unwrap());
        // Match launch ordering: prepare_overlay holds the new Execution lease;
        // finish_preparation initializes observation locks before record publication.
        let launch_lease = crate::runtime::registry::StageLease::acquire_new(&stage).unwrap();
        record.initialize_apply_observation_locks().unwrap();
        let overlay = record.overlay.as_ref().unwrap();
        let journal = stage.join("preimages");
        pvisor_overlay_core::stage::begin(&journal, pvisor_core::overlay::StageDurability::Strict)
            .unwrap();
        let core = pvisor_overlay_core::OverlayCore::new_with_exclusions_and_preimages(
            vec!["/".into()],
            overlay.upper.path().to_path_buf(),
            Some(overlay.upper.work_dir.clone()),
            vec![stage.strip_prefix("/").unwrap().to_path_buf()],
            Some(journal.clone()),
        )
        .unwrap();
        // Some hosts mount / with mode 0555; only our fixture upper needs write access.
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(overlay.upper.path(), fs::Permissions::from_mode(0o700)).unwrap();
        for path in [
            project.join("a"),
            project.join("b"),
            root.join("environment"),
        ] {
            for relative in path.strip_prefix("/").unwrap().ancestors() {
                if !relative.as_os_str().is_empty() {
                    core.observe_read(relative).expect("record preimage");
                }
            }
            // Fixture root coordinates include root-owned /tmp ancestors. Build
            // only temporary upper scaffolding; do not import host ancestor metadata.
            fs::create_dir_all(
                overlay
                    .upper
                    .path()
                    .join(path.strip_prefix("/").unwrap())
                    .parent()
                    .unwrap(),
            )
            .unwrap();
            fs::write(
                core.copy_up(path.strip_prefix("/").unwrap())
                    .unwrap_or_else(|e| panic!("copy up {}: {e}", path.display())),
                b"new",
            )
            .unwrap();
        }
        drop(core);
        pvisor_overlay_core::stage::seal(overlay.upper.path(), &journal).unwrap();
        record.write().unwrap();
        crate::ExecutionBundle::capture(&record, &result, false)
            .unwrap()
            .write(&stage)
            .unwrap();
        crate::runtime::completion::Completion::commit(&record, &result).unwrap();
        drop(launch_lease);
        ExecutionRecord::read(&stage).unwrap()
    }
    fn request(record: &ExecutionRecord, dry_run: bool) -> ApplyCommandRequest {
        ApplyCommandRequest {
            session: SessionSelection {
                selector: Some(record.stage_dir()),
                storage: record.storage.clone(),
            },
            rootfs: false,
            selection: Default::default(),
            all: true,
            dry_run,
            expected_plan: None,
        }
    }
    fn run(request: ApplyCommandRequest) -> ApplyCommandResponse {
        SessionService::apply_command(&ServiceContext::default(), request).unwrap()
    }
    fn seal_proposal(record: &ExecutionRecord) {
        let overlay = record.overlay.as_ref().unwrap();
        pvisor_overlay_core::stage::seal(
            overlay.upper.path(),
            &overlay.stage_dir.join("preimages"),
        )
        .unwrap();
    }

    fn project(record: &ExecutionRecord) -> &Path {
        &record.project_apply_scope.as_ref().unwrap().root
    }

    // Include every file, directory and symlink, including lock bytes and all
    // stage metadata. Reads may update atime; no other timestamp is ignored.
    fn tree_snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>, Vec<i128>)> {
        fn visit(root: &Path, path: &Path, result: &mut Vec<(PathBuf, Vec<u8>, Vec<i128>)>) {
            use std::os::unix::ffi::OsStrExt;
            let m = fs::symlink_metadata(path).unwrap();
            let bytes = if m.is_file() {
                fs::read(path).unwrap()
            } else if m.is_symlink() {
                fs::read_link(path).unwrap().as_os_str().as_bytes().to_vec()
            } else {
                vec![]
            };
            result.push((
                path.strip_prefix(root).unwrap().to_path_buf(),
                bytes,
                vec![
                    m.dev() as i128,
                    m.ino() as i128,
                    m.mode() as i128,
                    m.uid() as i128,
                    m.gid() as i128,
                    m.nlink() as i128,
                    m.len() as i128,
                    m.mtime() as i128,
                    m.mtime_nsec() as i128,
                    m.ctime() as i128,
                    m.ctime_nsec() as i128,
                ],
            ));
            if m.is_dir() {
                let mut paths: Vec<_> = fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .collect();
                paths.sort();
                for path in paths {
                    visit(root, &path, result);
                }
            }
        }
        let mut result = vec![];
        visit(root, root, &mut result);
        result
    }

    fn seed_execution_session(record: &ExecutionRecord) {
        let session: crate::Session = serde_json::from_value(serde_json::json!({
            "version":crate::runtime::session_execution::SESSION_SCHEMA_VERSION,
            "run_id":record.session_id,"root":record.stage_dir(),"active_execution":record.execution_id,
            "owner_epoch":record.execution_id,"kind":"task","state":"terminal",
            "profile":{"active_stage":record.stage_dir(),"previous_stage":record.stage_dir(),
            "config":crate::config::SessionConfig::default(),
            "spec":pvisor_core::SessionSpec::process(record.session_id.clone(), "test", "true"),
            "head":null,"checkpoints":{},"requests":{},"resumes":{},"forks":{},"stores":[]}
        }))
        .unwrap();
        session.write().unwrap();
    }

    #[test]
    fn apply_sources_reject_upper_subpaths_and_aliases_without_lock_or_target_writes() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture_layout(root.path(), true);
        let upper = record.overlay.as_ref().unwrap().upper.path();
        let child = upper.join("selector-child");
        fs::create_dir(&child).unwrap();
        fs::write(child.join("file"), b"internal stage bytes").unwrap();
        let alias = root.path().join("upper-alias");
        std::os::unix::fs::symlink(upper, &alias).unwrap();
        let child_alias = root.path().join("upper-file-alias");
        std::os::unix::fs::symlink(child.join("file"), &child_alias).unwrap();
        let before = tree_snapshot(root.path());
        for selector in [
            upper.to_path_buf(),
            child.clone(),
            child.join("file"),
            child.join("not-yet-created/deep"),
            alias.clone(),
            alias.join("selector-child"),
            child_alias,
        ] {
            // Shared resolution stays compatible for review/status; only apply rejects.
            assert_eq!(
                SessionService::resolve(
                    &ServiceContext::default(),
                    &SessionSelection {
                        selector: Some(selector.clone()),
                        storage: record.storage.clone(),
                    }
                )
                .unwrap()
                .session_id,
                record.session_id
            );
            for dry_run in [true, false] {
                let mut req = request(&record, dry_run);
                req.session.selector = Some(selector.clone());
                let response = run(req);
                assert_eq!(
                    response.status,
                    "blocked",
                    "{}: {:?}",
                    selector.display(),
                    response.blockers
                );
                assert!(
                    response
                        .blockers
                        .join(" ")
                        .contains("upper directory or a path inside it")
                );
                assert!(response.execution.is_none());
                assert_eq!(before, tree_snapshot(root.path()));
            }
        }
    }

    #[test]
    fn apply_source_contract_accepts_session_stage_workspace_but_not_internal_record_paths() {
        let root = tempfile::tempdir().unwrap();
        // Creating .pvisor after staging would invalidate the project directory preimage.
        let indexes = root.path().join("project/.pvisor/runs");
        fs::create_dir_all(&indexes).unwrap();
        let record = fixture_layout(root.path(), true);
        let index = fs::read_dir(record.storage.join(".pvisor/runs"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::copy(&index, indexes.join(index.file_name().unwrap())).unwrap();
        let before = tree_snapshot(root.path());
        for selector in [
            PathBuf::from(&record.session_id),
            record.stage_dir(),
            project(&record).to_path_buf(),
        ] {
            let mut req = request(&record, true);
            req.session.selector = Some(selector);
            let response = run(req);
            assert_eq!(response.status, "ready", "{:?}", response.blockers);
            assert_eq!(before, tree_snapshot(root.path()));
        }
        for selector in [
            record.stage_dir().join("run.json"),
            record.stage_dir().join("merged"),
        ] {
            let mut req = request(&record, false);
            req.session.selector = Some(selector);
            let response = run(req);
            assert_eq!(response.status, "blocked");
            assert!(
                response
                    .blockers
                    .join(" ")
                    .contains("source must be a Session id, stage directory or workspace")
            );
            assert_eq!(before, tree_snapshot(root.path()));
        }
    }

    #[test]
    fn native_stage_preparation_initializes_locks_before_first_preview() {
        use crate::runtime::drivers::{LocalNetwork, prepare_local_execution};
        for rootstage in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().join("project");
            fs::create_dir(&project).unwrap();
            let project = project.canonicalize().unwrap();
            let stage = project.join("experiment");
            let mut spec =
                pvisor_core::SessionSpec::process("native-stage-preview", "test", "true");
            spec.metadata.insert(
                "pvisor.workspace".into(),
                serde_json::to_value(&project).unwrap(),
            );
            if rootstage {
                spec.metadata.insert(
                    PROJECT_APPLY_SCOPE_KEY.into(),
                    serde_json::to_value(ProjectApplyScope::capture(&project).unwrap()).unwrap(),
                );
            }
            let mut preparation = crate::PVisor::new()
                .resolve_session(spec.clone())
                .unwrap()
                .preparation;
            // Exercise the actual native mountless preparation and completion path,
            // without entering a VM or granting writes to the real host root.
            preparation.guest_workspace_overlay = true;
            let execution = pvisor_core::ExecutionId::new("native-preview-execution");
            let session = prepare_local_execution(
                &mut spec,
                &preparation,
                &stage,
                &execution,
                Some(&crate::runtime::OverlayHint {
                    lower_dirs: vec![if rootstage {
                        "/".into()
                    } else {
                        project.clone()
                    }],
                    stage_dir: Some(stage.clone()),
                    ..Default::default()
                }),
                LocalNetwork::None,
            )
            .unwrap();
            for path in [
                stage.join("session.lock"),
                stage.join(crate::runtime::registry::LEASE_FILENAME),
                stage
                    .join("execution-operation")
                    .join(crate::runtime::registry::LEASE_FILENAME),
            ] {
                assert!(
                    path.is_file(),
                    "launch did not initialize {}",
                    path.display()
                );
            }
            let mut teardown = session.teardown(true, false);
            assert!(
                teardown.error_message().is_none(),
                "{:?}",
                teardown.error_message()
            );
            let mut result: pvisor_core::ExecutionResult =
                serde_json::from_value(serde_json::json!({
                    "run_id":spec.session_id,"execution_id":execution,"state":"completed",
                    "started_at_unix_ms":teardown.execution_record().started_at_unix_ms,
                    "finished_at_unix_ms":pvisor_core::unix_now_ms(),"exit_code":0
                }))
                .unwrap();
            teardown.persist(&mut result, false).unwrap();
            teardown.complete(&result).unwrap();
            drop(teardown);
            let record = ExecutionRecord::read(&stage).unwrap();
            assert_eq!(
                record.project_apply_scope,
                Some(ProjectApplyScope::capture(&project).unwrap())
            );
            if rootstage {
                seed_execution_session(&record);
            }
            let before = tree_snapshot(root.path());
            let preview = run(request(&record, true));
            assert_eq!(preview.status, "ready", "{:?}", preview.blockers);
            assert_eq!(before, tree_snapshot(root.path()));
        }
    }

    #[test]
    fn nested_stage_first_preview_picker_conflict_pending_and_invalid_root_never_write() {
        for scenario in ["ready", "picker", "conflict", "pending", "invalid-root"] {
            for execution_session in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let record = fixture_layout(root.path(), true);
                if execution_session {
                    seed_execution_session(&record);
                }
                match scenario {
                    "conflict" => fs::write(project(&record).join("a"), b"concurrent").unwrap(),
                    "pending" => {
                        let overlay = record.overlay.as_ref().unwrap();
                        crate::apply_fixture::write_pending(overlay, "nested-pending");
                    }
                    "invalid-root" => {
                        let moved = root.path().join("rebound-project");
                        fs::rename(project(&record), &moved).unwrap();
                        std::os::unix::fs::symlink(moved, project(&record)).unwrap();
                    }
                    _ => {}
                }
                let before = tree_snapshot(root.path());
                let mut req = request(&record, true);
                if scenario == "picker" {
                    req.all = false;
                }
                let response = run(req);
                let expected = if matches!(scenario, "ready" | "picker") {
                    "ready"
                } else {
                    "blocked"
                };
                assert_eq!(
                    response.status, expected,
                    "{scenario}, execution_session={execution_session}: {:?}",
                    response.blockers
                );
                if expected == "ready" {
                    assert!(!response.candidates.is_empty());
                    assert!(response.plan.is_some());
                }
                assert_eq!(
                    response.picker.is_some(),
                    matches!(scenario, "ready" | "picker" | "conflict"),
                    "{scenario}: {:?}",
                    response.blockers
                );
                assert_eq!(
                    before,
                    tree_snapshot(root.path()),
                    "preview wrote: {scenario}, execution_session={execution_session}"
                );
            }
        }
    }

    #[test]
    fn missing_observation_locks_fail_closed_without_initializing_any_path() {
        for missing in ["session", "execution", "operation"] {
            let root = tempfile::tempdir().unwrap();
            let record = fixture_layout(root.path(), true);
            seed_execution_session(&record);
            let path = match missing {
                "session" => record.stage_dir().join("session.lock"),
                "execution" => record
                    .stage_dir()
                    .join(crate::runtime::registry::LEASE_FILENAME),
                _ => record
                    .stage_dir()
                    .join("execution-operation")
                    .join(crate::runtime::registry::LEASE_FILENAME),
            };
            fs::remove_file(&path).unwrap();
            if missing == "operation" {
                fs::remove_dir(path.parent().unwrap()).unwrap();
            }
            let before = tree_snapshot(root.path());
            let response = run(request(&record, true));
            assert_eq!(
                response.status, "blocked",
                "{missing}: {:?}",
                response.blockers
            );
            assert!(
                response
                    .blockers
                    .join(" ")
                    .contains("preview never initializes locks")
            );
            assert_eq!(before, tree_snapshot(root.path()));
            assert!(!path.exists());
        }
    }

    #[test]
    fn missing_scope_target_never_gets_created_by_preview() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        fs::rename(project(&record), root.path().join("old-project")).unwrap();
        let before = tree_snapshot(root.path());
        let response = run(request(&record, true));
        assert_eq!(response.status, "blocked");
        assert!(!project(&record).exists());
        assert_eq!(before, tree_snapshot(root.path()));
    }

    #[test]
    fn observation_leases_exclude_mutators_without_touching_nested_stage() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture_layout(root.path(), true);
        seed_execution_session(&record);
        let before = tree_snapshot(root.path());
        {
            let _directory =
                crate::runtime::SessionDirectoryLock::observe_existing(&record).unwrap();
            assert!(crate::runtime::SessionDirectoryLock::acquire(&record, "contender").is_err());
        }
        {
            let _execution =
                crate::runtime::registry::StageLease::observe_existing(&record.stage_dir())
                    .unwrap();
            assert!(crate::runtime::registry::StageLease::acquire(&record.stage_dir()).is_err());
            assert_eq!(run(request(&record, true)).status, "blocked");
        }
        {
            let session = crate::Session::read(&record).unwrap().unwrap();
            let _execution = crate::runtime::registry::StageLease::observe_existing(
                &session.root().join("execution-operation"),
            )
            .unwrap();
            assert!(session.lock().is_err());
            assert_eq!(run(request(&record, true)).status, "blocked");
        }
        assert_eq!(before, tree_snapshot(root.path()));
        assert_eq!(run(request(&record, true)).status, "ready");
        assert_eq!(before, tree_snapshot(root.path()));
    }

    #[test]
    fn rootstage_project_preview_is_readonly_and_partial_apply_preserves_environment() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        let before = fs::read(record.stage_dir().join("run.json")).unwrap();
        let mut preview_request = request(&record, true);
        preview_request.selection.excludes = vec!["b".into()];
        let preview = run(preview_request);
        assert_eq!(preview.status, "ready", "{:?}", preview.blockers);
        let excluded: Vec<_> = preview
            .picker
            .as_ref()
            .unwrap()
            .excluded
            .iter()
            .map(|&index| preview.candidates[index].path.as_str())
            .collect();
        assert_eq!(excluded, ["b"]);
        assert_eq!(preview.mode, "preview");
        assert_eq!(preview.scope.kind, "project");
        assert_eq!(
            preview
                .selected
                .iter()
                .map(|c| c.path.as_str())
                .collect::<Vec<_>>(),
            vec!["a"]
        );
        assert!(preview.required.is_empty());
        assert_eq!(preview.remaining.in_scope, Some(1));
        assert!(preview.remaining.outside_scope.unwrap() >= 1);
        assert_eq!(
            before,
            fs::read(record.stage_dir().join("run.json")).unwrap()
        );
        assert!(!record.stage_dir().join("apply-ledger.json").exists());
        assert!(
            core::load_apply_records(&record.stage_dir())
                .unwrap()
                .is_empty()
        );
        assert_eq!(fs::read(project(&record).join("a")).unwrap(), b"old");
        let mut execute = request(&record, false);
        execute.selection.excludes = vec!["b".into()];
        execute.expected_plan = preview.plan;
        let applied = run(execute);
        assert_eq!(applied.status, "applied", "{:?}", applied.blockers);
        assert_eq!(applied.mode, "execute");
        assert_eq!(applied.execution.unwrap().applied, Some(1));
        assert_eq!(fs::read(project(&record).join("a")).unwrap(), b"new");
        assert_eq!(fs::read(project(&record).join("b")).unwrap(), b"old");
        assert_eq!(
            fs::read(root.path().join("environment")).unwrap(),
            b"old env"
        );
        let ledger = core::load_apply_records(&record.stage_dir()).unwrap();
        assert_eq!(ledger[0].schema_version, 3);
        assert!(ledger[0].changes.iter().all(|c| {
            c.relative_path()
                .starts_with(project(&record).strip_prefix("/").unwrap())
        }));
        let current = ExecutionRecord::read(&record.stage_dir()).unwrap();
        let mut next = request(&current, false);
        next.selection.paths = vec!["b".into()];
        next.all = false;
        assert_eq!(run(next).status, "applied");
        assert_eq!(
            fs::read(root.path().join("environment")).unwrap(),
            b"old env"
        );
    }

    #[test]
    fn rootstage_missing_contract_rebinding_and_completion_tampering_fail_closed() {
        let root = tempfile::tempdir().unwrap();
        let mut record = fixture(root.path());
        let original = record.clone();
        // A missing contract must not be inferred from cwd/workspace.
        record.project_apply_scope = None;
        let receipt = record.stage_dir().join("completion.json");
        let bundle = crate::ExecutionBundle::path(&record.stage_dir());
        let original_receipt = fs::read(&receipt).unwrap();
        let original_bundle = fs::read(&bundle).unwrap();
        fs::remove_file(&receipt).unwrap();
        crate::execution_fixture::publish(&record, None);
        let blocked = run(request(&record, false));
        assert_eq!(blocked.status, "blocked");
        assert!(blocked.execution.is_none());
        fs::write(receipt, original_receipt).unwrap();
        fs::write(bundle, original_bundle).unwrap();
        original.write().unwrap();
        // Changed Run authority is refused even when completion validation is memoized.
        let _ = ExecutionRecord::read(&original.stage_dir()).unwrap();
        record = original.clone();
        record.project_apply_scope = None;
        record.write().unwrap();
        assert!(ExecutionRecord::read(&record.stage_dir()).is_err());
        original.write().unwrap();
        fs::rename(project(&original), root.path().join("old-project")).unwrap();
        fs::create_dir(project(&original)).unwrap();
        let blocked = run(request(&original, true));
        assert_eq!(blocked.status, "blocked");
        assert!(blocked.blockers.join(" ").contains("identity changed"));
        assert!(ProjectApplyScope::capture(Path::new("/")).is_err());
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(project(&original), &alias).unwrap();
        assert!(ProjectApplyScope::capture(&alias).is_err());
    }

    #[test]
    fn rootstage_globs_are_scope_relative_and_conflicts_never_write() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        let mut req = request(&record, true);
        req.all = false;
        req.selection.includes = vec!["a".into()];
        let preview = run(req);
        assert_eq!(preview.status, "ready", "{:?}", preview.blockers);
        assert_eq!(preview.selected.len(), 1);
        fs::write(project(&record).join("a"), b"concurrent").unwrap();
        let conflict = run(request(&record, true));
        assert_eq!(conflict.status, "blocked");
        assert_eq!(conflict.remaining.in_scope, None);
        assert_eq!(conflict.remaining.outside_scope, None);
        assert!(!conflict.candidates.is_empty());
        assert!(
            core::load_apply_records(&record.stage_dir())
                .unwrap()
                .is_empty()
        );
        assert_eq!(fs::read(project(&record).join("b")).unwrap(), b"old");
    }

    #[test]
    fn preview_observation_holds_the_stage_and_refuses_stale_or_effectful_requests() {
        let root = tempfile::tempdir().unwrap();
        let record = ordinary_workspace(root.path(), "proposal");
        let context = ServiceContext::default();
        let mut observed = None;
        let preview = SessionService::observe_apply_preview(
            &context,
            request(&record, true),
            |current, response| {
                assert_eq!(current.execution_id, record.execution_id);
                assert_eq!(response.selected[0].relative_path(), Path::new("proposal"));
                assert!(
                    crate::runtime::SessionDirectoryLock::acquire(current, "contender").is_err()
                );
                observed = response.plan.clone();
                Ok(())
            },
        )
        .unwrap();
        assert!(observed.is_some());
        assert_eq!(observed, preview.plan);
        assert!(crate::runtime::SessionDirectoryLock::observe_existing(&record).is_ok());
        let mut stale = request(&record, true);
        stale.expected_plan = Some("stale".into());
        let blocked = SessionService::observe_apply_preview(&context, stale, |_, _| {
            panic!("stale plan observed")
        })
        .unwrap();
        assert_eq!(blocked.status, "blocked");
        assert!(
            SessionService::observe_apply_preview(
                &context,
                request(&record, false),
                |_, _| panic!("mutation observed")
            )
            .is_err()
        );
        assert!(!root.path().join("target/proposal").exists());
        let failed =
            SessionService::observe_apply_preview(&context, request(&record, true), |_, _| {
                anyhow::bail!("could not collect preview")
            })
            .unwrap();
        assert_eq!(failed.status, "blocked");
        assert!(failed.execution.is_none());
        assert!(!record.stage_dir().join("apply-ledger.json").exists());
    }

    #[test]
    fn changed_plan_requires_confirmation_and_invalid_selections_do_not_execute() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        let preview = run(request(&record, true));
        let upper = record.overlay.as_ref().unwrap().upper.path();
        fs::write(
            upper.join(project(&record).join("a").strip_prefix("/").unwrap()),
            b"changed since preview",
        )
        .unwrap();
        seal_proposal(&record);
        let mut req = request(&record, false);
        req.expected_plan = preview.plan;
        let blocked = run(req);
        assert_eq!(blocked.status, "blocked");
        assert!(blocked.plan.is_some());
        assert!(blocked.execution.is_none());
        for path in ["/absolute", "../escape", "a/../../escape"] {
            let mut req = request(&record, false);
            req.all = false;
            req.selection.paths = vec![path.into()];
            assert_eq!(run(req).status, "blocked");
        }
        let mut req = request(&record, false);
        req.all = false;
        req.selection.excludes = vec!["b".into()];
        assert_eq!(run(req).status, "blocked");
        assert_eq!(fs::read(project(&record).join("a")).unwrap(), b"old");
    }

    #[test]
    fn pending_preview_and_execution_never_implicitly_recover() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        let overlay = record.overlay.as_ref().unwrap();
        crate::apply_fixture::write_pending(overlay, "pending");
        let path = record.stage_dir().join("apply-ledger.json");
        let bytes = fs::read(&path).unwrap();
        for dry in [true, false] {
            let blocked = run(request(&record, dry));
            assert_eq!(blocked.status, "blocked", "{:?}", blocked.blockers);
            assert!(blocked.blockers.join(" ").contains("pending"));
            assert_eq!(bytes, fs::read(&path).unwrap());
        }
        assert_eq!(fs::read(project(&record).join("a")).unwrap(), b"old");
    }

    #[test]
    fn mapped_exclusions_and_cross_scope_hardlinks_cannot_expand_authority() {
        for outside in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let record = fixture(root.path());
            let upper = record.overlay.as_ref().unwrap().upper.path();
            let a = upper.join(project(&record).join("a").strip_prefix("/").unwrap());
            let other = if outside {
                root.path().join("environment")
            } else {
                project(&record).join("b")
            };
            let other = upper.join(other.strip_prefix("/").unwrap());
            fs::remove_file(&other).unwrap();
            fs::hard_link(&a, &other).unwrap();
            seal_proposal(&record);
            let mut req = request(&record, true);
            req.all = false;
            req.selection.paths = vec!["a".into()];
            if !outside {
                req.selection.excludes = vec!["b".into()];
            }
            let response = run(req);
            assert_eq!(response.status, "blocked", "{:?}", response.blockers);
            assert!(response.execution.is_none());
            assert!(
                core::load_apply_records(&record.stage_dir())
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(fs::read(project(&record).join("a")).unwrap(), b"old");
        }
    }

    fn ordinary_workspace(root: &Path, name: &str) -> ExecutionRecord {
        let target = root.join("target");
        let stage = root.join("stage");
        for path in [
            &target,
            &stage,
            &stage.join("upper"),
            &stage.join("work"),
            &stage.join("merged"),
        ] {
            fs::create_dir_all(path).unwrap();
        }
        fs::write(target.join("a"), b"old").unwrap();
        let mut record = crate::execution_fixture::record(
            &stage,
            "ordinary",
            "execution-ordinary",
            Some(&target),
        );
        record.workspace = None;
        record.overlay.as_mut().unwrap().generation = 0;
        let journal = stage.join("preimages");
        pvisor_overlay_core::stage::begin(&journal, pvisor_core::overlay::StageDurability::Strict)
            .unwrap();
        let core = pvisor_overlay_core::OverlayCore::new_with_exclusions_and_preimages(
            vec![target.clone()],
            stage.join("upper"),
            Some(stage.join("work")),
            vec![],
            Some(journal),
        )
        .unwrap();
        if target.join(name).exists() {
            fs::write(core.copy_up(Path::new(name)).unwrap(), b"new").unwrap();
        } else {
            let mut file = core
                .create_file(Path::new(name), 0o644, libc::O_WRONLY)
                .unwrap();
            std::io::Write::write_all(&mut file, b"new").unwrap();
        }
        drop(core);
        seal_proposal(&record);
        let _lease = crate::runtime::StageLease::acquire(&stage).unwrap();
        record.initialize_apply_observation_locks().unwrap();
        crate::execution_fixture::publish(&record, None);
        record
    }

    #[test]
    fn ordinary_workspace_preview_and_execute_use_recorded_target_contract() {
        let root = tempfile::tempdir().unwrap();
        let record = ordinary_workspace(root.path(), "a");
        let target = root.path().join("target");
        // The request contract has no target override; both phases use this owning target.
        let declaration = include_str!("apply_command.rs")
            .split("pub struct ApplyCommandRequest {")
            .nth(1)
            .unwrap()
            .split("\n}")
            .next()
            .unwrap();
        assert!(!declaration.contains("pub target:"));
        let preview = run(request(&record, true));
        assert_eq!(preview.status, "ready", "{:?}", preview.blockers);
        assert_eq!(preview.remaining.in_scope, Some(0));
        assert_eq!(fs::read(target.join("a")).unwrap(), b"old");
        let mut execute = request(&record, false);
        execute.expected_plan = preview.plan;
        let applied = run(execute);
        assert_eq!(applied.status, "applied", "{:?}", applied.blockers);
        assert_eq!(fs::read(target.join("a")).unwrap(), b"new");
    }

    #[test]
    fn picker_empty_selection_only_observes_candidates_and_all_preview_selects_them() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        let mut picker = request(&record, true);
        picker.all = false;
        let response = run(picker);
        assert_eq!(response.mode, "preview");
        assert_eq!(response.status, "ready", "{:?}", response.blockers);
        assert_eq!(response.candidates.len(), 2);
        assert!(response.selected.is_empty() && response.required.is_empty());
        assert_eq!(response.remaining.in_scope, Some(2));
        assert!(response.execution.is_none());
        let all = run(request(&record, true));
        assert_eq!(all.status, "ready", "{:?}", all.blockers);
        assert_eq!(all.selected.len(), 2);
        assert_eq!(all.candidates.len(), 2);
        assert_eq!(all.remaining.in_scope, Some(0));
        assert_eq!(
            all.remaining.outside_scope,
            response.remaining.outside_scope
        );
        let mut confirm = request(&record, false);
        confirm.all = false;
        confirm.selection.paths = vec!["a".into()];
        confirm.expected_plan = response.plan;
        assert_eq!(run(confirm).status, "applied");
    }

    #[test]
    fn preview_remaining_deducts_actual_required_paths_and_not_unmatched_patterns() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        let upper = record.overlay.as_ref().unwrap().upper.path();
        let a = upper.join(project(&record).join("a").strip_prefix("/").unwrap());
        let b = upper.join(project(&record).join("b").strip_prefix("/").unwrap());
        fs::remove_file(&b).unwrap();
        fs::hard_link(a, b).unwrap();
        seal_proposal(&record);
        let mut req = request(&record, true);
        req.all = false;
        req.selection.paths = vec!["a".into()];
        let response = run(req);
        assert_eq!(response.status, "ready", "{:?}", response.blockers);
        assert_eq!(response.selected.len(), 1);
        assert_eq!(response.required.len(), 1);
        assert_eq!(response.remaining.in_scope, Some(0));
        let mut unmatched = request(&record, true);
        unmatched.all = false;
        unmatched.selection.paths = vec!["not-staged".into()];
        let response = run(unmatched);
        assert_eq!(response.status, "no_changes", "{:?}", response.blockers);
        assert!(response.selected.is_empty() && response.required.is_empty());
        assert_eq!(response.remaining.in_scope, Some(2));
        assert!(
            core::load_apply_records(&record.stage_dir())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn mismatched_record_workspace_cannot_authorize_rootstage_project_apply() {
        let root = tempfile::tempdir().unwrap();
        let mut record = fixture(root.path());
        record.workspace = Some(root.path().join("other-project"));
        record.write().unwrap();
        let response = run(request(&record, true));
        assert_eq!(response.status, "blocked");
        assert!(
            response
                .blockers
                .join(" ")
                .contains("must match recorded workspace")
        );
        assert_eq!(response.remaining.in_scope, None);
        assert!(response.execution.is_none());
    }

    #[test]
    fn execution_error_reports_uncertain_counts_and_ledger_evidence() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        let calls = AtomicUsize::new(0);
        let check = |_: &ExecutionRecord| {
            if calls.fetch_add(1, Ordering::SeqCst) == 2 {
                fs::write(project(&record).join("a"), b"late conflict")?;
            }
            Ok(())
        };
        let context = ServiceContext {
            check_record: Some(&check),
            ..Default::default()
        };
        let response = SessionService::apply_command(&context, request(&record, false)).unwrap();
        assert_eq!(response.status, "error", "{:?}", response.blockers);
        let execution = response.execution.unwrap();
        assert_eq!(execution.applied, None);
        assert!(execution.error.is_some());
        assert_eq!(response.remaining.in_scope, None);
        assert_eq!(fs::read(project(&record).join("b")).unwrap(), b"old");
    }
}
