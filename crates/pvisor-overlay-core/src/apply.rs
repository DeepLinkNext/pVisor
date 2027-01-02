//! Filesystem-neutral review, apply, conflict detection, recovery and drop.
pub(crate) mod baseline;
mod changeset;
pub(crate) mod workspace;
use baseline::Workspace;
pub(crate) use changeset::ChangeSet;
pub use workspace::ImmutableWorkspace;
mod lock;
mod pending;
mod publication;

use crate::{OverlayCore, fingerprint_at};
#[cfg(test)]
use crate::{load_preimages, sys::move_leaf};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use lock::TargetApplyLock;
use pending::PendingApply;
use publication::{Batch, Publication};
use pvisor_core::overlay::{
    APPLY_LEDGER_SCHEMA_VERSION, PROJECT_APPLY_SCHEMA_VERSION, PathFingerprint, PathPreimage,
};
pub use pvisor_core::overlay::{
    ApplyOutcome, ApplyRecord, ApplyRecordState, ApplySelection, ChangeEntry, ChangeEntryType,
    ChangeKind, OverlayRecord, OverlayState, OverlayStatus, OverlayUpper,
};
use pvisor_core::persistence::Persistence;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::{CString, OsStr},
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
};

const META_FILENAME: &str = "overlay.json";
const APPLY_LEDGER_FILENAME: &str = "apply-ledger.json";
#[cfg(test)]
#[path = "../../../tests/crash_process.rs"]
pub(crate) mod crash_process;
use crate::core::OPAQUE_XATTRS;
use crate::{OPAQUE_NAME as OPAQUE_WHITEOUT, WHITEOUT_PREFIX};

#[derive(Debug, thiserror::Error)]
pub enum OverlayError {
    #[error("overlay enabled but no target / lower_dirs configured")]
    MissingTarget,
    #[error("invalid overlay upper configuration: {0}")]
    InvalidConfig(String),
    #[error("overlay meta missing or invalid at {0}")]
    Meta(String),
    #[error("failed to prepare overlay directories: {0}")]
    Prepare(#[source] std::io::Error),
    #[error("embedded FUSE mount failed: {0}")]
    Mount(String),
    #[error("merged mount point not ready: {0}")]
    NotReady(String),
    #[error("overlay apply failed: {0}")]
    Apply(String),
    #[error("{0}")]
    InvalidState(String),
    #[error("overlay metadata update failed: {0}")]
    Persist(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// A failed apply attempt with its last confirmed ledger stage.
    #[error(transparent)]
    ApplyFailure(#[from] ApplyFailure),
}

/// Failure after an apply identity has been allocated or recovered.
///
/// `last_confirmed` is the last successful ledger write, or the state read at
/// recovery admission. It is not a claim about the current disk state. A failed write may already be visible;
/// Prepared may already have partial target effects. Retain the stage and use
/// `recover_pending_applies` under exclusive ownership before further mutation.
/// Even Committed can require retrying backup cleanup; it does not authorize
/// replaying changes over later host edits. Admission errors before allocating
/// an identity retain their ordinary `OverlayError` variants.
#[derive(Debug, thiserror::Error)]
#[error(
    "apply {apply_id} failed after confirmed {last_confirmed:?}; reconcile retained stage: {source}"
)]
pub struct ApplyFailure {
    /// Stable ledger identity for this attempt, including uncertain intent writes.
    pub apply_id: String,
    /// Last confirmed ledger state, or None if intent persistence failed.
    pub last_confirmed: Option<ApplyRecordState>,
    /// Original error, preserving its kind and source chain.
    #[source]
    pub source: Box<OverlayError>,
}

fn apply_attempt<T>(
    apply_id: &str,
    mut confirmed: Option<ApplyRecordState>,
    action: impl FnOnce(&mut Option<ApplyRecordState>) -> Result<T, OverlayError>,
) -> Result<T, OverlayError> {
    action(&mut confirmed).map_err(|source| {
        ApplyFailure {
            apply_id: apply_id.to_owned(),
            last_confirmed: confirmed,
            source: Box::new(source),
        }
        .into()
    })
}

#[derive(Debug, Clone)]
pub struct ApplyPlan {
    pub selected: Vec<ChangeEntry>,
    selected_paths: BTreeSet<PathBuf>,
}

/// Explicit authority for applying a project subtree of a root-coordinate stage.
/// Runtime must supply a durably recorded, validated boundary, never a user target
/// override. The path must equal overlay target joined with `overlay_prefix`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectApplyBoundary {
    /// Absolute project directory, with no symlink or parent components.
    pub target: PathBuf,
    /// Nonempty normalized overlay-relative project prefix; plans keep this prefix.
    pub overlay_prefix: PathBuf,
    /// Recorded device of the project directory, checked on every reopen.
    pub device: u64,
    /// Recorded inode of the project directory; rebinding fails closed.
    pub inode: u64,
}

/// Read-only, conflict-checked preview. Paths remain in overlay coordinates.
#[derive(Debug, Clone)]
pub struct ApplyPreview {
    /// Explicitly requested changes after exclusions (not implicit dependencies).
    pub selected: Vec<ChangeEntry>,
    /// Additional changes needed by the dependency closure.
    pub required: Vec<ChangeEntry>,
    /// All eligible changes in the requested scope, before selection filtering.
    pub candidates: Vec<ChangeEntry>,
}

fn require_mutable_target(record: &OverlayRecord) -> Result<(), OverlayError> {
    if record.protect_target {
        return Err(OverlayError::Apply(format!(
            "target is an immutable image rootfs: {}",
            record.target.display()
        )));
    }
    Ok(())
}

fn require_upper(upper: &Path) -> Result<(), OverlayError> {
    if !fs::symlink_metadata(upper)?.is_dir() {
        return Err(OverlayError::InvalidState(
            "invalid stage upper directory".into(),
        ));
    }
    Ok(())
}

struct Baseline {
    set: ChangeSet,
    workspace: Workspace,
}

fn validate_apply_admission(record: &OverlayRecord) -> Result<Baseline, OverlayError> {
    let (set, mut workspace) =
        crate::stage::check_sealed(&record.stage_dir.join("preimages"), None)?;
    workspace.check_record(record)?;
    require_mutable_target(record)?;
    if matches!(
        record.state,
        OverlayState::Applied | OverlayState::Discarded
    ) {
        return Err(OverlayError::InvalidState("overlay is terminal".into()));
    }
    let ledger = load_apply_ledger(&record.stage_dir)?;
    if ledger.has_pending() {
        return Err(OverlayError::InvalidState(
            "pending apply requires explicit recovery before preview or preparation".into(),
        ));
    }
    require_upper(record.upper.path())?;
    ledger.check_source(&set, record)?;
    workspace.project(&ledger, &set);
    Ok(Baseline { set, workspace })
}

/// Check selection-independent admission before offering an apply inventory.
///
/// Rejects unsealed/ephemeral stages, protected or terminal targets and pending
/// intents. A project boundary additionally requires the original root overlay,
/// a valid bound project directory and complete recorded preimages; project apply
/// is unsupported outside Linux. Does not inspect selection/dependency conflicts,
/// take target locks, write state or grant permission to execute. Callers must
/// still use preview and execution, which repeat their own admission checks.
pub fn check_apply_inventory(
    record: &OverlayRecord,
    boundary: Option<&ProjectApplyBoundary>,
) -> Result<(), OverlayError> {
    validate_apply_admission(record)?;
    if let Some(boundary) = boundary {
        require_root_project_record(record)?;
        ProjectTarget::open(record, boundary)?;
    } else {
        ApplyTargetKind::resolve(record)?;
    }
    Ok(())
}

/// A single read of a stopped stage for inventory, selection and preview.
/// Keep writers excluded throughout the request. Never reuse after a mutation:
/// execution always builds its own inventory under the target lock.
pub struct ApplyInventory<'a> {
    record: &'a OverlayRecord,
    changes: Vec<ChangeEntry>,
    profile: crate::profile::Profile,
}

impl<'a> ApplyInventory<'a> {
    /// Read sealed changes or classify a live upper. Preview validates the backing separately.
    pub fn read(record: &'a OverlayRecord, lowers: &[PathBuf]) -> Result<Self, OverlayError> {
        crate::OverlayLayout::with_baseline(
            lowers.to_vec(),
            record.target.clone(),
            record.baseline_lower.as_deref(),
        )?;
        let profile = crate::profile::Profile::from_env("apply-plan");
        let changes = {
            let _span = profile.span("collect_changes");
            overlay_changes(record, lowers)?
        };
        Ok(Self {
            record,
            changes,
            profile,
        })
    }

    /// All classified changes, including those outside a project boundary.
    pub fn changes(&self) -> &[ChangeEntry] {
        &self.changes
    }

    /// Consume this inventory for one preview without writing or recovering. The selection
    /// uses overlay coordinates; a project boundary must come from the launch record.
    pub fn preview(
        self,
        compiled: &CompiledApplySelection,
        boundary: Option<&ProjectApplyBoundary>,
    ) -> Result<ApplyPreview, OverlayError> {
        let mut observed = self.record.clone();
        reconcile_terminal_overlay(&mut observed)?;
        let baseline = validate_apply_admission(&observed)?;
        if boundary.is_some() {
            require_root_project_record(&observed)?;
        }
        self.preview_admitted(baseline, compiled, boundary)
    }

    fn preview_admitted(
        self,
        baseline: Baseline,
        compiled: &CompiledApplySelection,
        boundary: Option<&ProjectApplyBoundary>,
    ) -> Result<ApplyPreview, OverlayError> {
        let plan = if let Some(boundary) = boundary {
            self.prepare_project(baseline, compiled, boundary)?.1
        } else {
            self.prepare_overlay(baseline, compiled, ApplyTargetKind::resolve(self.record)?)?
                .0
        };
        // Required paths belong to the write set even when the user did
        // not name them. This closure covers filesystem dependencies only.
        let (selected, required) = plan
            .selected
            .into_iter()
            .partition(|change| compiled.requested(&change.relative_path()));
        let candidates = self
            .changes
            .into_iter()
            .filter(|change| {
                boundary.is_none_or(|b| {
                    let path = change.relative_path();
                    path != b.overlay_prefix && path.starts_with(&b.overlay_prefix)
                })
            })
            .collect();
        Ok(ApplyPreview {
            selected,
            required,
            candidates,
        })
    }

    fn verify_sources(
        &self,
        baseline: Baseline,
        plan: &ApplyPlan,
        entries: &[UpperEntry],
    ) -> Result<Vec<PathPreimage>, OverlayError> {
        validate_upper_logical_identities(self.record, entries)?;
        baseline.set.validate_layout(entries)?;
        baseline
            .set
            .verify(self.record.upper.path(), &plan.selected, entries)?;
        baseline
            .workspace
            .select(&plan.selected_paths, &plan.selected)
    }

    fn prepare_overlay(
        &self,
        baseline: Baseline,
        selection: &CompiledApplySelection,
        kind: ApplyTargetKind,
    ) -> Result<(ApplyPlan, Vec<PathPreimage>), OverlayError> {
        let entries = upper_inventory(self.record.upper.path())?;
        let plan = plan_inventory(self, &entries, selection, kind, None)?;
        let preimages = self.verify_sources(baseline, &plan, &entries)?;
        validate_target_preimages(self.record, &preimages, &plan.selected, false)?;
        for path in replacement_paths(&plan.selected)? {
            verify_tree_names(&self.record.target.join(&path), &path, &preimages)?;
        }
        Ok((plan, preimages))
    }
}

/// Check execution admission, dependency closure, upper identities and target
/// preimages without recovery, target locks, Prepared intent, journal writes or
/// consumption. Pending intent is an error, including TargetApplied intent.
/// Writers must be stopped; this observation is not an execution reservation.
pub fn preview_overlay_apply(
    record: &OverlayRecord,
    lowers: &[PathBuf],
    selection: &ApplySelection,
) -> Result<ApplyPreview, OverlayError> {
    let mut observed = record.clone();
    reconcile_terminal_overlay(&mut observed)?;
    let baseline = validate_apply_admission(&observed)?;
    ApplyInventory::read(&observed, lowers)?.preview_admitted(
        baseline,
        &CompiledApplySelection::compile(selection)?,
        None,
    )
}

#[derive(Debug, Serialize, Deserialize)]
struct WorkspaceSource {
    id: String,
    directories: BTreeMap<String, PathFingerprint>,
    journal: (u64, u64),
    start: usize,
    upper: (u64, u64),
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ApplyLedger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    references: Option<baseline::References>,
    #[serde(default)]
    source: Option<WorkspaceSource>,
    projection_digest: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resume: Option<workspace::Resume>,
    schema_version: u32,
    records: Vec<ApplyRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<PendingApply>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    project_boundaries: BTreeMap<String, ProjectApplyBoundary>,
}

fn path_digest(path: &Path) -> String {
    use std::fmt::Write as _;

    let digest = Sha256::digest(path.as_os_str().as_bytes());
    let mut encoded = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut encoded, "{byte:02x}");
    }
    encoded
}

pub fn overlay_meta_path(stage_dir: &Path) -> PathBuf {
    stage_dir.join(META_FILENAME)
}

pub fn write_overlay_record(record: &OverlayRecord) -> Result<(), OverlayError> {
    write_overlay_record_observed(record, |_, _, _| {})
}

/// Observe metadata persistence without imposing a logging backend on OverlayCore.
pub fn write_overlay_record_observed(
    record: &OverlayRecord,
    mut observe: impl FnMut(&'static str, std::time::Duration, bool),
) -> Result<(), OverlayError> {
    let start = std::time::Instant::now();
    let path = overlay_meta_path(&record.stage_dir);
    let body = serde_json::to_string_pretty(record);
    observe("serialize", start.elapsed(), body.is_ok());
    let body = body.map_err(|e| OverlayError::Persist(format!("serialize meta: {e}")))?;
    Persistence::atomic_write_observed(&path, body.as_bytes(), 0o600, observe)
        .map_err(|error| OverlayError::Persist(format!("{}: {error:#}", path.display())))?;
    Ok(())
}

pub fn load_overlay_record(stage_dir: &Path) -> Result<OverlayRecord, OverlayError> {
    let path = overlay_meta_path(stage_dir);
    let raw =
        fs::read_to_string(&path).map_err(|_| OverlayError::Meta(path.display().to_string()))?;
    serde_json::from_str(&raw).map_err(|e| OverlayError::Meta(format!("{}: {e}", path.display())))
}

pub fn overlay_status(record: &OverlayRecord) -> Result<OverlayStatus, OverlayError> {
    if record.state == OverlayState::Staged
        && let Some(set) = ChangeSet::read(record)?
    {
        let changes = set.remaining(&load_apply_ledger(&record.stage_dir)?)?;
        let whiteouts = changes
            .iter()
            .filter(|c| matches!(c.kind, ChangeKind::Deleted | ChangeKind::Opaque))
            .count();
        return Ok(OverlayStatus {
            changed_files: changes.len() - whiteouts,
            whiteouts,
            sample_paths: changes.into_iter().take(32).map(|c| c.path).collect(),
        });
    }
    let upper_dir = record.upper.path();
    let mut changed = 0usize;
    let mut whiteouts = 0usize;
    let mut sample = Vec::new();
    if record.state != OverlayState::Discarded && upper_dir.is_dir() {
        walk_upper(upper_dir, upper_dir, &mut |rel, is_wh| {
            if is_wh {
                whiteouts += 1;
            } else {
                changed += 1;
            }
            if sample.len() < 32 {
                sample.push(rel.display().to_string());
            }
            Ok(())
        })?;
    }
    Ok(OverlayStatus {
        changed_files: changed,
        whiteouts,
        sample_paths: sample,
    })
}

/// Build the complete classified upper-layer changeset without reading file
/// contents. `lower_dirs` use overlay priority order (highest first).
pub fn overlay_changes(
    record: &OverlayRecord,
    lower_dirs: &[PathBuf],
) -> Result<Vec<ChangeEntry>, OverlayError> {
    if matches!(
        record.state,
        OverlayState::Applied | OverlayState::Discarded
    ) {
        return Ok(Vec::new());
    }
    if let Some(set) = ChangeSet::read(record)? {
        let changes = set.remaining(&load_apply_ledger(&record.stage_dir)?)?;
        // Sealing has no lowers. Resolve only unobserved copy-up parents here.
        if !changes.iter().any(is_added_directory) {
            return Ok(changes);
        }
        let workspace = Workspace::read(record)?;
        let mut result = Vec::with_capacity(changes.len());
        for change in changes {
            let path = change.relative_path();
            if is_added_directory(&change)
                && workspace.fingerprint(&path)?.is_none()
                && !path_exists(
                    &record
                        .upper
                        .path()
                        .join(&path)
                        .join(crate::ROOT_METADATA_NAME),
                )
                && directory_metadata_unchanged(record.upper.path(), lower_dirs, &path, &workspace)?
            {
                continue;
            }
            result.push(change);
        }
        return Ok(result);
    }
    observed_upper_changes(record, lower_dirs)
}

/// Inspect the physical upper under the caller's stage lease. This diagnostic
/// view cannot establish ledger decisions or authorize apply or discard.
pub fn observed_upper_changes(
    record: &OverlayRecord,
    lower_dirs: &[PathBuf],
) -> Result<Vec<ChangeEntry>, OverlayError> {
    let inventory = upper_inventory(record.upper.path())?;
    let workspace = Workspace::read(record)?;
    let lowers = workspace.inspection_layers(lower_dirs);
    classify(record.upper.path(), &workspace, lowers, &inventory)
}

#[derive(Serialize, Deserialize)]
struct ReviewHint {
    generation: String,
    accepted: std::collections::BTreeSet<String>,
}

/// Display only, under the stage lease, when the ledger cannot be read.
/// A missing or stale hint leaves the full physical inventory visible.
pub fn unconfirmed_changes(
    record: &OverlayRecord,
    lower_dirs: &[PathBuf],
) -> Result<Vec<ChangeEntry>, OverlayError> {
    let mut changes = observed_upper_changes(record, lower_dirs)?;
    let hint = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(record.stage_dir.join("review-hint.json"))
        .ok()
        .and_then(|file| {
            serde_json::from_reader::<_, ReviewHint>(std::io::BufReader::new(file)).ok()
        });
    if let Some(hint) = hint
        && let Ok(Some(set)) = ChangeSet::read(record)
        && hint.generation == set.id
    {
        changes.retain(|entry| !hint.accepted.contains(&path_digest(&entry.relative_path())));
    }
    Ok(changes)
}

struct UpperEntry {
    relative: PathBuf,
    whiteout: bool,
    metadata: fs::Metadata,
}

fn upper_inventory(upper: &Path) -> Result<Vec<UpperEntry>, OverlayError> {
    let mut inventory = Vec::new();
    require_upper(upper)?;
    walk_upper_metadata(upper, upper, &mut |relative, whiteout, metadata| {
        inventory.push(UpperEntry {
            relative,
            whiteout,
            metadata,
        });
        Ok(())
    })?;
    Ok(inventory)
}

fn classify(
    upper_dir: &Path,
    workspace: &Workspace,
    lower_dirs: &[PathBuf],
    inventory: &[UpperEntry],
) -> Result<Vec<ChangeEntry>, OverlayError> {
    let mut changes = Vec::new();
    // Validate the root even when it has no explicit metadata change marker.
    let root_identity = crate::logical_identity(upper_dir, &fs::symlink_metadata(upper_dir)?)?;
    let opaque_change = |path: &Path| ChangeEntry {
        path: path.display().to_string(),
        path_bytes: raw_change_path(path),
        kind: ChangeKind::Opaque,
        old_type: Some(ChangeEntryType::Directory),
        new_type: Some(ChangeEntryType::Directory),
        size_bytes: None,
        mode: None,
    };
    if crate::is_opaque_directory(upper_dir) {
        changes.push(opaque_change(Path::new("")));
    }
    if path_exists(&upper_dir.join(crate::ROOT_METADATA_NAME)) {
        changes.push(ChangeEntry {
            path: String::new(),
            path_bytes: None,
            kind: ChangeKind::Modified,
            old_type: Some(ChangeEntryType::Directory),
            new_type: Some(ChangeEntryType::Directory),
            size_bytes: None,
            mode: Some(root_identity.mode & 0o7777),
        });
    }
    let previous = |path: &Path| -> io::Result<_> {
        Ok(match workspace.fingerprint(path)? {
            Some(PathFingerprint::Absent) => None,
            Some(PathFingerprint::Directory { .. }) => Some(ChangeEntryType::Directory),
            Some(PathFingerprint::File { .. }) => Some(ChangeEntryType::File),
            Some(PathFingerprint::Symlink { .. }) => Some(ChangeEntryType::Symlink),
            Some(PathFingerprint::Other { .. }) => Some(ChangeEntryType::Other),
            None => lower_metadata(lower_dirs, path).as_ref().map(metadata_type),
        })
    };
    for entry in inventory {
        let rel = &entry.relative;
        let upper_path = upper_dir.join(rel);
        if entry.whiteout {
            let name = rel.file_name().unwrap_or_default();
            let parent = rel.parent().unwrap_or_else(|| Path::new(""));
            if name == OPAQUE_WHITEOUT || name == crate::ROOT_METADATA_NAME {
                continue;
            }
            if let Some(victim) = whiteout_target(name) {
                let path = parent.join(victim);

                changes.push(ChangeEntry {
                    path: path.display().to_string(),
                    path_bytes: raw_change_path(&path),
                    kind: ChangeKind::Deleted,
                    old_type: previous(&path)?,
                    new_type: None,
                    size_bytes: None,
                    mode: None,
                });
            }
            continue;
        }
        let new = &entry.metadata;
        let old_type = previous(rel)?;
        let new_type = metadata_type(new);
        let kind = match old_type {
            None => ChangeKind::Added,
            Some(old_type) if old_type != new_type => ChangeKind::TypeChanged,
            Some(_) => ChangeKind::Modified,
        };
        // Copy-up parents are structural, not independent metadata intent.
        // Compare against first touch, not a possibly concurrently changed lower.
        // Timestamp-only intent is retained by prepare_metadata_change's marker.
        let incidental_directory = new.is_dir()
            && old_type == Some(ChangeEntryType::Directory)
            && !path_exists(&upper_path.join(crate::ROOT_METADATA_NAME))
            && directory_metadata_unchanged(upper_dir, lower_dirs, rel, workspace)?;
        if !incidental_directory {
            changes.push(ChangeEntry {
                path: rel.display().to_string(),
                path_bytes: raw_change_path(rel),
                kind,
                old_type,
                new_type: Some(new_type),
                size_bytes: new.is_file().then_some(new.len()),
                mode: Some(crate::logical_identity(&upper_path, new)?.mode & 0o7777),
            });
        }
        if new.is_dir() && crate::is_opaque_directory(&upper_path) {
            changes.push(opaque_change(rel));
        }
    }
    changes.sort_by(|left, right| {
        left.relative_path()
            .cmp(&right.relative_path())
            .then(left.kind.cmp(&right.kind))
    });
    Ok(changes)
}

fn is_added_directory(change: &ChangeEntry) -> bool {
    change.kind == ChangeKind::Added && change.new_type == Some(ChangeEntryType::Directory)
}

fn directory_metadata_unchanged(
    upper: &Path,
    lowers: &[PathBuf],
    relative: &Path,
    workspace: &Workspace,
) -> Result<bool, OverlayError> {
    let current = fingerprint_at(upper, relative)?;
    let baseline = if let Some(saved) = workspace.fingerprint(relative)? {
        saved.clone()
    } else {
        // A structural parent may have no observation of its own.
        let mut baseline = PathFingerprint::Absent;
        for lower in lowers {
            if crate::core::layer_path(lower, relative)?.is_some() {
                baseline = fingerprint_at(lower, relative)?;
                break;
            }
        }
        baseline
    };
    Ok(matches!(
        (&current, &baseline),
        (
            PathFingerprint::Directory { mode, uid, gid, xattrs: Some(xattrs), .. },
            PathFingerprint::Directory {
                mode: old_mode, uid: old_uid, gid: old_gid,
                xattrs: Some(old_xattrs), ..
            }
        ) if (mode, uid, gid, xattrs) == (old_mode, old_uid, old_gid, old_xattrs)
    ))
}

fn raw_change_path(path: &Path) -> Option<Vec<u8>> {
    path.to_str()
        .is_none()
        .then(|| path.as_os_str().as_bytes().to_vec())
}

fn lower_metadata(lower_dirs: &[PathBuf], relative: &Path) -> Option<fs::Metadata> {
    lower_dirs.iter().find_map(|lower| {
        crate::core::layer_path(lower, relative)
            .ok()
            .flatten()
            .and_then(|path| fs::symlink_metadata(path).ok())
    })
}

fn metadata_type(metadata: &fs::Metadata) -> ChangeEntryType {
    let file_type = metadata.file_type();
    if file_type.is_file() {
        ChangeEntryType::File
    } else if file_type.is_dir() {
        ChangeEntryType::Directory
    } else if file_type.is_symlink() {
        ChangeEntryType::Symlink
    } else {
        ChangeEntryType::Other
    }
}

/// Whether a raw upper could expose accepted paths. Hold the owner's stage
/// lease until its read-only view is mounted. Pending batches block inspection.
pub fn needs_projection(record: &OverlayRecord) -> Result<bool, OverlayError> {
    let ledger = load_apply_ledger(&record.stage_dir)?;
    if ledger.has_pending() {
        return Err(OverlayError::InvalidState(
            "pending apply blocks inspection".into(),
        ));
    }
    if record.state != OverlayState::Staged {
        return Ok(false);
    }
    let Some(source) = ledger.source else {
        return Ok(false);
    };
    Ok(source.start < ledger.records.len() && ChangeSet::require(record)?.id == source.id)
}

/// Export a private copy of the remaining upper under the stage lease.
/// Live and ephemeral stages retain their raw upper representation.
pub fn snapshot_overlay_upper(
    record: &OverlayRecord,
    destination: &Path,
) -> Result<(), OverlayError> {
    if record.state == OverlayState::Staged
        && (crate::stage::has_seal(&record.stage_dir.join("preimages"))?
            || needs_projection(record)?)
    {
        return ImmutableWorkspace::capture(record)?.export(destination);
    }
    restore_overlay_upper(record.upper.path(), destination)
}

fn snapshot_destination(path: &Path) -> Result<PathBuf, OverlayError> {
    let absolute = std::path::absolute(path)?;
    if absolute.file_name().is_none() || absolute.is_symlink() {
        return Err(OverlayError::InvalidConfig(
            "snapshot destination must be a directory path, not a root or symlink".into(),
        ));
    }
    let mut parent = absolute.as_path();
    loop {
        match parent.canonicalize() {
            Ok(resolved) => {
                let suffix = absolute.strip_prefix(parent).map_err(io::Error::other)?;
                return Ok(resolved.join(suffix));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && parent.file_name().is_some() => {
                parent = parent.parent().ok_or(e)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Restore a raw upper snapshot into a disjoint directory upper.
/// The caller must keep the source and destination paths stable during the copy.
pub fn restore_overlay_upper(source: &Path, destination: &Path) -> Result<(), OverlayError> {
    if !source.is_dir() {
        return Err(OverlayError::InvalidConfig(format!(
            "snapshot source is not a directory: {}",
            source.display()
        )));
    }
    let src = checked_snapshot_source(source, destination)?;
    remove_path(destination)?;
    fs::create_dir_all(destination)?;
    let mut hard_links = HashMap::new();
    snapshot_directory_raw(&src, destination, &mut hard_links)?;
    if let Some(parent) = destination.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn checked_snapshot_source(source: &Path, destination: &Path) -> Result<PathBuf, OverlayError> {
    let src = source.canonicalize()?;
    let dst = snapshot_destination(destination)?;
    if src.starts_with(&dst) || dst.starts_with(&src) {
        return Err(OverlayError::InvalidConfig(
            "snapshot source and destination must not overlap".into(),
        ));
    }
    Ok(src)
}

/// A validated matcher shared by the picker, planner, and recovery paths.
pub struct CompiledApplySelection {
    paths: Vec<PathBuf>,
    includes: GlobSet,
    excludes: GlobSet,
    has_positive: bool,
}

impl CompiledApplySelection {
    /// Normalize relative paths and compile separator-sensitive include/exclude globs.
    pub fn compile(selection: &ApplySelection) -> Result<Self, OverlayError> {
        let paths = selection
            .paths
            .iter()
            .map(|path| normalize_selection_path(path))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            has_positive: !paths.is_empty() || !selection.includes.is_empty(),
            paths,
            includes: compile_globs(&selection.includes, "include")?,
            excludes: compile_globs(&selection.excludes, "exclude")?,
        })
    }

    /// Whether the path matches the positive selection, before exclusions.
    /// No positive filters means all; directory paths include their descendants.
    pub fn requested(&self, path: &Path) -> bool {
        !self.has_positive
            || self
                .paths
                .iter()
                .any(|selected| path == selected || path.starts_with(selected))
            || self.includes.is_match(path)
    }
    /// Whether the path is explicitly selected after ancestor exclusions.
    pub fn matches(&self, path: &Path) -> bool {
        self.requested(path) && !self.excluded(path)
    }

    /// Exclusions apply to the path and every ancestor, including the scope root.
    pub fn excluded(&self, path: &Path) -> bool {
        let mut current = Some(path);
        while let Some(candidate) = current {
            if self.excludes.is_match(candidate) {
                return true;
            }
            current = candidate.parent();
        }
        false
    }
}

fn normalize_selection_path(path: &Path) -> Result<PathBuf, OverlayError> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(value) => normalized.push(value),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(OverlayError::InvalidConfig(format!(
                    "apply path must be relative and cannot contain `..`: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(normalized)
}

fn compile_globs(patterns: &[String], label: &str) -> Result<GlobSet, OverlayError> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            .map_err(|error| {
                OverlayError::InvalidConfig(format!(
                    "invalid apply {label} glob `{pattern}`: {error}"
                ))
            })?;
        builder.add(glob);
    }
    builder.build().map_err(|error| {
        OverlayError::InvalidConfig(format!("compile apply {label} globs: {error}"))
    })
}

fn at_or_below(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

/// Resolve a filtered selection into a dependency-closed apply plan.
///
/// Directory ancestors that must be created and hard-link siblings are included
/// automatically. Existing-directory metadata requires its own selection.
/// Opaque directories remain atomic: callers must select the opaque directory,
/// rather than only a child whose application would implicitly delete siblings.
pub fn plan_overlay_apply(
    record: &OverlayRecord,
    lower_dirs: &[PathBuf],
    selection: &ApplySelection,
) -> Result<ApplyPlan, OverlayError> {
    plan_overlay_apply_for_target(
        record,
        lower_dirs,
        selection,
        ApplyTargetKind::resolve(record)?,
    )
}

fn plan_overlay_apply_for_target(
    record: &OverlayRecord,
    lower_dirs: &[PathBuf],
    selection: &ApplySelection,
    target_kind: ApplyTargetKind,
) -> Result<ApplyPlan, OverlayError> {
    plan_overlay_apply_in_scope(record, lower_dirs, selection, target_kind, None)
}

fn plan_overlay_apply_in_scope(
    record: &OverlayRecord,
    lower_dirs: &[PathBuf],
    selection: &ApplySelection,
    target_kind: ApplyTargetKind,
    prefix: Option<&Path>,
) -> Result<ApplyPlan, OverlayError> {
    plan_inventory(
        &ApplyInventory::read(record, lower_dirs)?,
        &upper_inventory(record.upper.path())?,
        &CompiledApplySelection::compile(selection)?,
        target_kind,
        prefix,
    )
}

fn plan_inventory(
    inventory: &ApplyInventory<'_>,
    entries: &[UpperEntry],
    compiled: &CompiledApplySelection,
    target_kind: ApplyTargetKind,
    prefix: Option<&Path>,
) -> Result<ApplyPlan, OverlayError> {
    let profile = &inventory.profile;
    let _total_span = profile.span("plan");
    let changes = inventory.changes();
    profile.add("changes", changes.len() as u64);
    replacement_paths(changes)?;
    let mut selected_paths = changes
        .iter()
        .map(|change| change.relative_path())
        .filter(|path| {
            compiled.matches(path)
                && prefix.is_none_or(|prefix| path.starts_with(prefix) && path != prefix)
        })
        .collect::<BTreeSet<_>>();

    if (compiled.has_positive || !compiled.excludes.is_empty()) && selected_paths.is_empty() {
        return Err(OverlayError::Apply(
            "no staged changes matched the apply selection".into(),
        ));
    }

    let opaque_dirs = changes
        .iter()
        .filter(|change| change.kind == ChangeKind::Opaque)
        .map(|change| change.relative_path())
        .collect::<Vec<_>>();
    let hard_link_groups = {
        let _span = profile.span("hard_link_groups");
        upper_hard_link_groups(entries)
    };
    // Only creating/replacing an ancestor is a dependency of a selected child.
    // Existing-directory metadata is independent (including the root marker):
    // pulling it in would silently chmod/chown unselected parents, or prevent
    // rootfs file apply entirely. Index membership once instead of per child.
    let directory_paths = {
        let _span = profile.span("directory_index");
        changes
            .iter()
            .filter(|change| {
                change.new_type == Some(ChangeEntryType::Directory)
                    && change.old_type != Some(ChangeEntryType::Directory)
            })
            .map(ChangeEntry::relative_path)
            .collect::<BTreeSet<_>>()
    };
    profile.add("changed_directories", directory_paths.len() as u64);

    let closure_span = profile.span("dependency_closure");
    loop {
        profile.add("closure_iterations", 1);
        let before = selected_paths.len();

        for opaque in &opaque_dirs {
            let has_selected_child = selected_paths
                .iter()
                .any(|path| path != opaque && at_or_below(path, opaque));
            if has_selected_child && !selected_paths.contains(opaque) {
                let guidance = match (target_kind, prefix) {
                    (ApplyTargetKind::Directory, _) => "select the directory as one atomic unit",
                    (ApplyTargetKind::FilesystemRoot, Some(_)) => {
                        "project-scoped apply does not support opaque directory replacement; leave this directory staged or drop the remaining changes"
                    }
                    (ApplyTargetKind::FilesystemRoot, None) => {
                        "rootfs apply does not support opaque directory replacement; leave this directory staged or drop the remaining changes"
                    }
                };
                return Err(OverlayError::Apply(format!(
                    "{} is inside opaque directory {}; {guidance}",
                    selected_paths
                        .iter()
                        .find(|path| *path != opaque && at_or_below(path, opaque))
                        .map_or_else(|| "selected path".into(), |path| path.display().to_string()),
                    if opaque.as_os_str().is_empty() {
                        ".".into()
                    } else {
                        opaque.display().to_string()
                    }
                )));
            }
            if selected_paths.contains(opaque) {
                for change in changes {
                    let path = change.relative_path();
                    if at_or_below(&path, opaque) {
                        if compiled.excluded(&path) {
                            return Err(OverlayError::Apply(format!(
                                "cannot exclude {} from atomic opaque directory {}",
                                path.display(),
                                opaque.display()
                            )));
                        }
                        selected_paths.insert(path);
                    }
                }
            }
        }

        for group in &hard_link_groups {
            if group.iter().any(|path| selected_paths.contains(path)) {
                for path in group {
                    if compiled.excluded(path) {
                        return Err(OverlayError::Apply(format!(
                            "cannot exclude hard-link sibling {} from the selected apply batch",
                            path.display()
                        )));
                    }
                    selected_paths.insert(path.clone());
                }
            }
        }

        let selected_snapshot = selected_paths.iter().cloned().collect::<Vec<_>>();
        let mut ancestor_queries = 0;
        for path in selected_snapshot {
            let mut parent = path.parent();
            while let Some(ancestor) = parent {
                ancestor_queries += 1;
                if directory_paths.contains(ancestor) {
                    if compiled.excluded(ancestor) {
                        return Err(OverlayError::Apply(format!(
                            "cannot exclude ancestor {} required by selected path {}",
                            ancestor.display(),
                            path.display()
                        )));
                    }
                    selected_paths.insert(ancestor.to_path_buf());
                }
                parent = ancestor.parent();
            }
        }
        profile.add("ancestor_queries", ancestor_queries);

        if selected_paths.len() == before {
            break;
        }
    }
    drop(closure_span);
    profile.add("selected_paths", selected_paths.len() as u64);

    let selected = changes
        .iter()
        .filter(|change| selected_paths.contains(&change.relative_path()))
        .cloned()
        .collect::<Vec<_>>();
    if let Some(prefix) = prefix
        && selected_paths
            .iter()
            .any(|path| !path.starts_with(prefix) || path == prefix)
    {
        return Err(OverlayError::Apply(
            "apply dependency closure crosses project boundary".into(),
        ));
    }
    validate_protected_effects(inventory.record, &selected, compiled)?;
    target_kind.validate_changes(&selected)?;
    Ok(ApplyPlan {
        selected,
        selected_paths,
    })
}

fn validate_excluded_changes(
    record: &OverlayRecord,
    changes: &[ChangeEntry],
) -> Result<(), OverlayError> {
    for excluded in &record.excluded_paths {
        crate::OverlayCore::validate_rel(excluded)?;
        for change in changes {
            let path = change.relative_path();
            if crate::core::path_has_prefix(&path, excluded)
                || (replaces_directory(change) && crate::core::path_has_prefix(excluded, &path))
            {
                return Err(OverlayError::Apply(format!(
                    "change at {} would affect excluded path {}",
                    path.display(),
                    excluded.display()
                )));
            }
        }
    }
    Ok(())
}

fn upper_hard_link_groups(inventory: &[UpperEntry]) -> Vec<Vec<PathBuf>> {
    let mut groups = HashMap::<(u64, u64), Vec<PathBuf>>::new();
    for entry in inventory {
        let metadata = &entry.metadata;
        if !entry.whiteout && metadata.is_file() && metadata.nlink() > 1 {
            groups
                .entry((metadata.dev(), metadata.ino()))
                .or_default()
                .push(entry.relative.clone());
        }
    }
    groups
        .into_values()
        .filter(|paths| paths.len() > 1)
        .collect()
}

/// Apply one dependency-closed subset and retain all unselected changes for a
/// later apply or drop decision.
pub fn apply_overlay_selected(
    record: &mut OverlayRecord,
    lower_dirs: &[PathBuf],
    selection: &ApplySelection,
) -> Result<ApplyOutcome, OverlayError> {
    apply_overlay_selected_for_target(record, lower_dirs, selection, None)
}

/// Apply with a caller-owned target binding check. The check may observe the
/// target but must not mutate it or acquire another apply lock. It runs after
/// acquiring the target lock, before recovery, and again before publishing
/// new intent. It does not serialize unrelated filesystem writers.
pub fn apply_overlay_selected_checked(
    record: &mut OverlayRecord,
    lower_dirs: &[PathBuf],
    selection: &ApplySelection,
    check_target: impl Fn(&Path) -> Result<(), OverlayError>,
) -> Result<ApplyOutcome, OverlayError> {
    apply_overlay_selected_locked(record, lower_dirs, selection, None, &check_target)
}

fn apply_overlay_selected_for_target(
    record: &mut OverlayRecord,
    lower_dirs: &[PathBuf],
    selection: &ApplySelection,
    target_kind: Option<ApplyTargetKind>,
) -> Result<ApplyOutcome, OverlayError> {
    apply_overlay_selected_locked(record, lower_dirs, selection, target_kind, &|_| Ok(()))
}

fn apply_overlay_selected_locked(
    record: &mut OverlayRecord,
    lower_dirs: &[PathBuf],
    selection: &ApplySelection,
    target_kind: Option<ApplyTargetKind>,
    check_target: &dyn Fn(&Path) -> Result<(), OverlayError>,
) -> Result<ApplyOutcome, OverlayError> {
    reconcile_terminal_overlay(record)?;
    require_mutable_target(record)?;
    if record.state == OverlayState::Discarded {
        return Err(OverlayError::InvalidState(format!(
            "overlay {} was already dropped; apply cannot recover discarded changes",
            record.id
        )));
    }
    let _target_lock = TargetApplyLock::acquire(&record.target)?;
    let target_kind = target_kind.map_or_else(|| ApplyTargetKind::resolve(record), Ok)?;
    reconcile_locked(record)?;
    // Recovery itself can write. Recheck the target binding before replaying
    // earlier intent, not just before preparing the new selection.
    check_target(&record.target)?;
    recover_pending_applies_for_target(record, lower_dirs, target_kind)?;
    match record.state {
        OverlayState::Applied if selection.is_all() => {
            return Ok(ApplyOutcome {
                apply_id: String::new(),
                applied: Vec::new(),
                remaining: Vec::new(),
            });
        }
        OverlayState::Applied => {
            return Err(OverlayError::InvalidState(format!(
                "overlay {} was already fully applied",
                record.id
            )));
        }
        OverlayState::Discarded => {
            return Err(OverlayError::InvalidState(format!(
                "overlay {} was already dropped; apply cannot recover discarded changes",
                record.id
            )));
        }
        OverlayState::Active | OverlayState::Staged => {}
    }
    let baseline = validate_apply_admission(record)?;
    let (plan, preimages) = ApplyInventory::read(record, lower_dirs)?.prepare_overlay(
        baseline,
        &CompiledApplySelection::compile(selection)?,
        target_kind,
    )?;
    check_target(&record.target)?;
    Scope::Overlay(target_kind).start(record, lower_dirs, selection, plan, preimages)
}

enum Scope {
    Overlay(ApplyTargetKind),
    Project(ProjectTarget),
}

impl Scope {
    fn start(
        self,
        record: &mut OverlayRecord,
        lowers: &[PathBuf],
        selection: &ApplySelection,
        plan: ApplyPlan,
        preimages: Vec<PathPreimage>,
    ) -> Result<ApplyOutcome, OverlayError> {
        let (schema_version, boundary) = match &self {
            Self::Overlay(_) => (APPLY_LEDGER_SCHEMA_VERSION, None),
            Self::Project(target) => (PROJECT_APPLY_SCHEMA_VERSION, Some(&target.boundary)),
        };
        let apply = ApplyRecord {
            schema_version,
            apply_id: uuid::Uuid::new_v4().to_string(),
            created_at_unix_ms: pvisor_core::unix_now_ms(),
            overlay_id: record.id.clone(),
            overlay_generation: record.generation,
            target: record.target.clone(),
            selection: selection.clone(),
            changes: plan.selected,
            planned_paths: plan.selected_paths.iter().cloned().collect(),
            preimages,
            state: ApplyRecordState::Prepared,
            remaining_changes: 0,
        };
        let remaining = apply_attempt(&apply.apply_id, None, |confirmed| {
            append_apply_record_scoped(record, apply.clone(), boundary)?;
            *confirmed = Some(ApplyRecordState::Prepared);
            #[cfg(test)]
            crash_process::interrupt("prepared");
            self.advance(
                record,
                lowers,
                &apply,
                &plan.selected_paths,
                false,
                confirmed,
            )
        })?;
        Ok(ApplyOutcome {
            apply_id: apply.apply_id,
            applied: apply.changes,
            remaining,
        })
    }

    // Both fresh execution and replay enter with a durable intent.
    fn advance(
        &self,
        record: &mut OverlayRecord,
        lowers: &[PathBuf],
        apply: &ApplyRecord,
        paths: &BTreeSet<PathBuf>,
        recovering: bool,
        confirmed: &mut Option<ApplyRecordState>,
    ) -> Result<Vec<ChangeEntry>, OverlayError> {
        let id = &apply.apply_id;
        if apply.state == ApplyRecordState::Prepared {
            let directories = match self {
                Self::Overlay(kind) => apply_prepared_target(
                    record,
                    paths,
                    &apply.preimages,
                    &apply.changes,
                    &apply.selection,
                    recovering,
                    ApplyTarget {
                        apply_id: id,
                        kind: *kind,
                    },
                )?,
                Self::Project(target) => publish_project_apply(record, apply, target, recovering)?,
            };
            mark_apply_target_applied(record, id, directories)?;
            *confirmed = Some(ApplyRecordState::TargetApplied);
            #[cfg(test)]
            crash_process::interrupt("target-applied");
        }
        if let Self::Project(target) = self {
            target.check_binding()?;
        }
        let remaining = complete_target_applied(record, lowers)?;
        mark_apply_committed(record, id, &remaining)?;
        *confirmed = Some(ApplyRecordState::Committed);
        #[cfg(test)]
        crash_process::interrupt("committed");
        if let Self::Overlay(kind) = self {
            cleanup_apply_backups(record, id, *kind)?;
        }
        Ok(remaining)
    }
}

/// Complete any transaction whose durable intent was written before a crash.
/// After `TargetApplied`, recovery only finalizes the remaining view and ledger.
pub fn recover_pending_applies(
    record: &mut OverlayRecord,
    lower_dirs: &[PathBuf],
) -> Result<Vec<String>, OverlayError> {
    reconcile_terminal_overlay(record)?;
    let _target_lock = TargetApplyLock::acquire(&record.target)?;
    reconcile_locked(record)?;
    recover_pending_applies_locked(record, lower_dirs)
}

/// Pending ledger entries retain their original generation until recovery commits.
pub fn has_pending_applies(record: &OverlayRecord) -> Result<bool, OverlayError> {
    Ok(load_apply_ledger(&record.stage_dir)?.has_pending())
}

fn recover_pending_applies_locked(
    record: &mut OverlayRecord,
    lower_dirs: &[PathBuf],
) -> Result<Vec<String>, OverlayError> {
    recover_pending_applies_for_target(record, lower_dirs, ApplyTargetKind::resolve(record)?)
}

fn recover_pending_applies_for_target(
    record: &mut OverlayRecord,
    lower_dirs: &[PathBuf],
    target_kind: ApplyTargetKind,
) -> Result<Vec<String>, OverlayError> {
    require_mutable_target(record)?;
    let ledger = load_apply_ledger(&record.stage_dir)?;
    let mut records = ledger.records;
    if let Some(refs) = ledger.references
        && let Some(last) = records.last_mut()
        && last.state != ApplyRecordState::Committed
    {
        refs.restore(&record.stage_dir, std::slice::from_mut(last))?;
    }
    let active = records
        .last()
        .filter(|apply| apply.state != ApplyRecordState::Committed);
    if active.is_none() {
        crate::stage::require_sealed(&record.stage_dir.join("preimages"))?;
    }
    if !records.is_empty() {
        // A previous atomic rename may be visible despite a failed directory sync.
        File::open(&record.stage_dir)?.sync_all()?;
    }
    for apply in &records {
        if apply.state == ApplyRecordState::Committed
            && apply.overlay_id == record.id
            && apply.overlay_generation == record.generation
            && apply.target == record.target
            && !ledger.project_boundaries.contains_key(&apply.apply_id)
        {
            apply_attempt(&apply.apply_id, Some(ApplyRecordState::Committed), |_| {
                cleanup_apply_backups(record, &apply.apply_id, target_kind)
            })?;
        }
    }
    let Some(apply) = active else {
        return Ok(Vec::new());
    };
    if apply.overlay_id != record.id
        || apply.overlay_generation != record.generation
        || apply.target != record.target
    {
        return Err(OverlayError::InvalidState(format!(
            "prepared apply {} belongs to overlay {} generation {} target {}, not overlay {} generation {} target {}",
            apply.apply_id,
            apply.overlay_id,
            apply.overlay_generation,
            apply.target.display(),
            record.id,
            record.generation,
            record.target.display()
        )));
    }
    apply_attempt(&apply.apply_id, Some(apply.state), |confirmed| {
        let boundary = ledger.project_boundaries.get(&apply.apply_id);
        let selected_paths = apply
            .planned_paths
            .iter()
            .map(|path| normalize_selection_path(path))
            .collect::<Result<BTreeSet<_>, _>>()?;
        validate_planned_paths(&apply.changes, &selected_paths)?;
        if boundary.is_none() {
            target_kind.validate_changes(&apply.changes)?;
        }
        if boundary.is_some() || apply.state == ApplyRecordState::Prepared {
            validate_protected_effects(
                record,
                &apply.changes,
                &CompiledApplySelection::compile(&apply.selection)?,
            )?;
        }
        if matches!(
            record.state,
            OverlayState::Applied | OverlayState::Discarded
        ) {
            let published = load_overlay_record(&record.stage_dir)?;
            if apply.state != ApplyRecordState::TargetApplied
                || record.state != OverlayState::Applied
                || published.state != OverlayState::Applied
                || published.generation != record.generation
                || !same_backing(&published, record)
            {
                return Err(OverlayError::InvalidState(
                    "pending apply conflicts with terminal overlay".into(),
                ));
            }
        }
        let pending = ledger
            .pending
            .ok_or_else(|| OverlayError::InvalidState("missing apply recovery evidence".into()))?;
        pending.verify(record, apply, boundary)?;
        let scope = if let Some(boundary) = boundary {
            let target = ProjectTarget::open(record, boundary)?;
            validate_project_changes(&target, &apply.changes, &selected_paths)?;
            for preimage in &apply.preimages {
                target.relative(&preimage.relative_path())?;
            }
            Scope::Project(target)
        } else {
            Scope::Overlay(target_kind)
        };
        scope.advance(record, lower_dirs, apply, &selected_paths, true, confirmed)
    })?;
    Ok(vec![apply.apply_id.clone()])
}

// Linux proc-fd paths are used only with held descriptors and single-component
// leaves. Never reintroduce an unchecked multi-component target path here.
struct ProjectTarget {
    root: File,
    boundary: ProjectApplyBoundary,
}

fn fd_directory(file: &File) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}/.", file.as_raw_fd()))
}

fn open_nofollow_directory(path: &Path) -> io::Result<File> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

impl ProjectTarget {
    fn open(record: &OverlayRecord, boundary: &ProjectApplyBoundary) -> Result<Self, OverlayError> {
        if !cfg!(target_os = "linux") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "project apply requires Linux proc-fd anchoring",
            )
            .into());
        }
        let prefix = normalize_selection_path(&boundary.overlay_prefix)?;
        if prefix.as_os_str().is_empty()
            || prefix != boundary.overlay_prefix
            || !record.target.is_absolute()
            || boundary.target != record.target.join(&prefix)
            || boundary.target == Path::new("/")
        {
            return Err(OverlayError::InvalidConfig(
                "invalid project apply boundary".into(),
            ));
        }
        let root = Self::open_absolute(&boundary.target)?;
        let metadata = root.metadata()?;
        if (metadata.dev(), metadata.ino()) != (boundary.device, boundary.inode) {
            return Err(OverlayError::Apply("project root identity changed".into()));
        }
        Ok(Self {
            root,
            boundary: boundary.clone(),
        })
    }

    fn open_absolute(path: &Path) -> io::Result<File> {
        let mut directory = open_nofollow_directory(Path::new("/"))?;
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    directory = open_nofollow_directory(&fd_directory(&directory).join(name))?;
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "project path must be normalized and absolute",
                    ));
                }
            }
        }
        Ok(directory)
    }

    fn check_binding(&self) -> Result<(), OverlayError> {
        let current = Self::open_absolute(&self.boundary.target)?.metadata()?;
        if (current.dev(), current.ino()) != (self.boundary.device, self.boundary.inode) {
            return Err(OverlayError::Apply("project root identity changed".into()));
        }
        Ok(())
    }

    fn relative<'a>(&self, path: &'a Path) -> Result<&'a Path, OverlayError> {
        OverlayCore::validate_rel(path)?;
        path.strip_prefix(&self.boundary.overlay_prefix)
            .map_err(|_| OverlayError::Apply("recovery path crosses project boundary".into()))
    }

    fn directory(&self, path: &Path) -> Result<File, OverlayError> {
        let mut directory = self.root.try_clone()?;
        for component in path.components() {
            let Component::Normal(name) = component else {
                return Err(OverlayError::Apply(
                    "invalid project-relative directory".into(),
                ));
            };
            directory = open_nofollow_directory(&fd_directory(&directory).join(name))?;
        }
        Ok(directory)
    }

    fn parent(&self, path: &Path) -> Result<(File, PathBuf), OverlayError> {
        let relative = self.relative(path)?;
        let name = relative
            .file_name()
            .ok_or_else(|| OverlayError::Apply("cannot publish project root metadata".into()))?;
        let parent = self.directory(relative.parent().unwrap_or(Path::new("")))?;
        let leaf = fd_directory(&parent).join(name);
        Ok((parent, leaf))
    }

    fn fingerprint(&self, path: &Path) -> Result<PathFingerprint, OverlayError> {
        let relative = self.relative(path)?;
        if relative.as_os_str().is_empty() {
            return Ok(fingerprint_at(&fd_directory(&self.root), Path::new(""))?);
        }
        let name = relative
            .file_name()
            .ok_or_else(|| OverlayError::Apply("project-relative path has no file name".into()))?;
        match self.parent(path) {
            Ok((parent, _)) => Ok(fingerprint_at(&fd_directory(&parent), Path::new(name))?),
            Err(OverlayError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                Ok(PathFingerprint::Absent)
            }
            Err(error) => Err(error),
        }
    }

    fn validate_preimages(
        &self,
        record: &OverlayRecord,
        preimages: &[PathPreimage],
        changes: &[ChangeEntry],
        recovering: bool,
    ) -> Result<(), OverlayError> {
        self.check_binding()?;
        for preimage in preimages {
            let path = preimage.relative_path();
            let current = self.fingerprint(&path)?;
            if preimage.state.matches(&current) {
                continue;
            }
            if recovering
                && ((matches!(preimage.state, PathFingerprint::Directory { .. })
                    && changes.iter().any(|change| {
                        change.relative_path() != path && change.relative_path().starts_with(&path)
                    })
                    && recovery_fingerprint_matches(&current, &preimage.state))
                    || desired_fingerprint(record, &path, changes)?.is_some_and(|desired| {
                        project_desired_matches(&current, &desired, &path, changes)
                    }))
            {
                continue;
            }
            return Err(OverlayError::Apply(format!(
                "target changed after staging at {}; refusing project apply",
                path.display()
            )));
        }
        Ok(())
    }
}

fn validate_planned_paths(
    changes: &[ChangeEntry],
    paths: &BTreeSet<PathBuf>,
) -> Result<(), OverlayError> {
    let change_paths = changes
        .iter()
        .map(ChangeEntry::relative_path)
        .collect::<BTreeSet<_>>();
    if &change_paths != paths {
        return Err(OverlayError::InvalidState(
            "recovery changes and paths disagree".into(),
        ));
    }
    Ok(())
}

fn validate_project_changes(
    target: &ProjectTarget,
    changes: &[ChangeEntry],
    paths: &BTreeSet<PathBuf>,
) -> Result<(), OverlayError> {
    validate_planned_paths(changes, paths)?;
    for change in changes {
        let path = change.relative_path();
        let relative = target.relative(&path)?;
        let regular =
            |kind: Option<ChangeEntryType>| kind.is_none() || kind == Some(ChangeEntryType::File);
        let new_directory = change.kind == ChangeKind::Added
            && change.old_type.is_none()
            && change.new_type == Some(ChangeEntryType::Directory);
        if relative.as_os_str().is_empty()
            || replaces_directory(change)
            || !(new_directory || (regular(change.old_type) && regular(change.new_type)))
        {
            return Err(OverlayError::Apply(format!(
                "project apply supports regular files and new directories only: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

// A newly added directory can be durable with working owner permissions while
// children are being published. Never accept that state for an existing parent.
fn project_desired_matches(
    current: &PathFingerprint,
    desired: &PathFingerprint,
    path: &Path,
    changes: &[ChangeEntry],
) -> bool {
    if recovery_fingerprint_matches(current, desired) {
        return true;
    }
    if changes.iter().any(|change| {
        change.relative_path() == path
            && change.kind == ChangeKind::Added
            && change.new_type == Some(ChangeEntryType::Directory)
    }) {
        let mut working = desired.clone();
        if let PathFingerprint::Directory { mode, .. } = &mut working {
            *mode |= 0o700;
            return recovery_fingerprint_matches(current, &working);
        }
    }
    false
}

fn validate_project_permissions(
    record: &OverlayRecord,
    changes: &[ChangeEntry],
) -> Result<(), OverlayError> {
    // SAFETY: geteuid has no preconditions or side effects.
    let uid = unsafe { libc::geteuid() };
    if uid == 0 {
        return Ok(());
    }
    for change in changes {
        if change.kind == ChangeKind::Deleted {
            continue;
        }
        let path = change.relative_path();
        let source = record.upper.path().join(&path);
        let identity = crate::logical_identity(&source, &fs::symlink_metadata(&source)?)?;
        let unsupported = match change.new_type {
            // Crash recovery must be able to hash an already-published file
            // without chmodding it before validating the recorded preimage.
            Some(ChangeEntryType::File) => identity.mode & 0o400 == 0,
            // Recovery reopens directories, including after final metadata was
            // installed. Temporary permissions must remain under our ownership.
            Some(ChangeEntryType::Directory) => {
                identity.uid != uid || identity.mode & 0o500 != 0o500
            }
            _ => false,
        };
        if unsupported {
            return Err(io::Error::new(io::ErrorKind::Unsupported, format!(
                "project apply cannot safely recover permissions at {}: non-root apply requires owner-readable files and owner-readable/searchable, caller-owned new directories", path.display()
            )).into());
        }
    }
    Ok(())
}

fn validate_project_upper_links(
    inventory: &[UpperEntry],
    paths: &BTreeSet<PathBuf>,
    prefix: &Path,
) -> Result<(), OverlayError> {
    let mut groups = HashMap::<(u64, u64), Vec<&UpperEntry>>::new();
    for entry in inventory {
        if !entry.whiteout && entry.metadata.is_file() && entry.metadata.nlink() > 1 {
            groups
                .entry((entry.metadata.dev(), entry.metadata.ino()))
                .or_default()
                .push(entry);
        }
    }
    for group in groups.values() {
        if group.iter().any(|entry| paths.contains(&entry.relative))
            && (group.len() as u64 != group[0].metadata.nlink()
                || group.iter().any(|entry| {
                    !entry.relative.starts_with(prefix) || !paths.contains(&entry.relative)
                }))
        {
            return Err(OverlayError::Apply(
                "project hardlink group has out-of-scope or unrecorded aliases".into(),
            ));
        }
    }
    Ok(())
}

fn prepare_project_apply(
    record: &OverlayRecord,
    lowers: &[PathBuf],
    selection: &ApplySelection,
    boundary: &ProjectApplyBoundary,
) -> Result<(ProjectTarget, ApplyPlan, Vec<PathPreimage>), OverlayError> {
    let baseline = validate_apply_admission(record)?;
    ApplyInventory::read(record, lowers)?.prepare_project(
        baseline,
        &CompiledApplySelection::compile(selection)?,
        boundary,
    )
}

impl ApplyInventory<'_> {
    fn prepare_project(
        &self,
        baseline: Baseline,
        selection: &CompiledApplySelection,
        boundary: &ProjectApplyBoundary,
    ) -> Result<(ProjectTarget, ApplyPlan, Vec<PathPreimage>), OverlayError> {
        let record = self.record;
        let target = ProjectTarget::open(record, boundary)?;
        let entries = upper_inventory(record.upper.path())?;
        let plan = plan_inventory(
            self,
            &entries,
            selection,
            ApplyTargetKind::FilesystemRoot,
            Some(&boundary.overlay_prefix),
        )?;
        validate_project_changes(&target, &plan.selected, &plan.selected_paths)?;
        validate_project_permissions(record, &plan.selected)?;
        validate_project_upper_links(&entries, &plan.selected_paths, &boundary.overlay_prefix)?;
        let preimages = self
            .verify_sources(baseline, &plan, &entries)?
            .into_iter()
            .filter(|preimage| {
                preimage
                    .relative_path()
                    .starts_with(&boundary.overlay_prefix)
            })
            .collect::<Vec<_>>();
        target.validate_preimages(record, &preimages, &plan.selected, false)?;
        Ok((target, plan, preimages))
    }
}

fn require_root_project_record(record: &OverlayRecord) -> Result<(), OverlayError> {
    if record.target != Path::new("/") {
        return Err(OverlayError::InvalidConfig(
            "project scoped apply requires the original root overlay target /".into(),
        ));
    }
    Ok(())
}

/// Read-only project preview using a runtime-validated durable boundary. Selection
/// and returned paths use root overlay coordinates. Exclusions take precedence;
/// dependency closure crossing the prefix fails, never expands authority. No
/// target, journal or ledger writes and no implicit recovery are performed.
/// Linux only; directory replacement/metadata, symlinks and special files fail.
/// Non-root callers also get Unsupported for non-owner-readable files or new
/// directories without caller ownership and owner read/search permission: crash
/// recovery must validate postimages without first modifying target permissions.
pub fn preview_overlay_apply_scoped(
    record: &OverlayRecord,
    lowers: &[PathBuf],
    selection: &ApplySelection,
    boundary: &ProjectApplyBoundary,
) -> Result<ApplyPreview, OverlayError> {
    require_root_project_record(record)?;
    preview_project_apply(record, lowers, selection, boundary)
}

fn preview_project_apply(
    record: &OverlayRecord,
    lowers: &[PathBuf],
    selection: &ApplySelection,
    boundary: &ProjectApplyBoundary,
) -> Result<ApplyPreview, OverlayError> {
    let mut observed = record.clone();
    reconcile_terminal_overlay(&mut observed)?;
    let baseline = validate_apply_admission(&observed)?;
    ApplyInventory::read(&observed, lowers)?.preview_admitted(
        baseline,
        &CompiledApplySelection::compile(selection)?,
        Some(boundary),
    )
}

/// Apply regular-file changes within the recorded project root without granting
/// system-root apply or arbitrary target override. Runtime must validate the
/// boundary against its durable stage record. Root-coordinate intent and boundary
/// are committed together; global recovery reopens and checks that same boundary.
/// Stop writers and exclusively own the stage. Failure after Prepared leaves
/// recoverable pending intent, never consumes uncommitted changes. Linux only.
/// Permission combinations that cannot be validated read-only during non-root
/// recovery fail before Prepared, as in `preview_overlay_apply_scoped`. New
/// directories retain working owner access until children are durable, then
/// receive final metadata bottom-up; recovery uses the same ordering.
pub fn apply_overlay_selected_scoped(
    record: &mut OverlayRecord,
    lowers: &[PathBuf],
    selection: &ApplySelection,
    boundary: &ProjectApplyBoundary,
) -> Result<ApplyOutcome, OverlayError> {
    require_root_project_record(record)?;
    apply_project_selected(record, lowers, selection, boundary)
}

fn apply_project_selected(
    record: &mut OverlayRecord,
    lowers: &[PathBuf],
    selection: &ApplySelection,
    boundary: &ProjectApplyBoundary,
) -> Result<ApplyOutcome, OverlayError> {
    // Unlike traditional apply, scoped apply never implicitly runs unrelated
    // pending system-root work. Use explicit global recovery first.
    reconcile_terminal_overlay(record)?;
    let _lock = TargetApplyLock::acquire(&record.target)?;
    reconcile_locked(record)?;
    let (target, plan, preimages) = prepare_project_apply(record, lowers, selection, boundary)?;
    Scope::Project(target).start(record, lowers, selection, plan, preimages)
}

fn publish_project_apply(
    record: &OverlayRecord,
    apply: &ApplyRecord,
    target: &ProjectTarget,
    recovering: bool,
) -> Result<Vec<PathPreimage>, OverlayError> {
    let paths = apply.planned_paths.iter().cloned().collect::<BTreeSet<_>>();
    validate_project_changes(target, &apply.changes, &paths)?;
    validate_project_permissions(record, &apply.changes)?;
    let entries = upper_inventory(record.upper.path())?;
    validate_project_upper_links(&entries, &paths, &target.boundary.overlay_prefix)?;
    if paths.iter().any(|path| {
        !apply
            .preimages
            .iter()
            .any(|preimage| preimage.relative_path() == *path)
    }) {
        return Err(OverlayError::InvalidState(
            "project intent missing selected preimage".into(),
        ));
    }
    validate_upper_logical_identities(record, &entries)?;
    drop(entries);
    validate_protected_effects(
        record,
        &apply.changes,
        &CompiledApplySelection::compile(&apply.selection)?,
    )?;
    let batch = Batch {
        record,
        id: &apply.apply_id,
    };
    let installed = if recovering {
        publication::reconcile(
            record,
            &apply.apply_id,
            &apply.preimages,
            &apply.changes,
            Some(target),
            publication::Phase::Recover,
        )?
    } else {
        BTreeSet::new()
    };
    target.validate_preimages(record, &apply.preimages, &apply.changes, recovering)?;
    // Pin hardlink source inodes, not their published names: another writer
    // rebinding a leaf must not turn metadata copying into symlink traversal.
    let mut hard_links = HashMap::<(u64, u64), File>::new();
    for path in &installed {
        let meta = fs::symlink_metadata(record.upper.path().join(path));
        if let Ok(meta) = meta
            && meta.is_file()
            && meta.nlink() > 1
        {
            let (_parent, leaf) = target.parent(path)?;
            hard_links.insert((meta.dev(), meta.ino()), fs::File::open(leaf)?);
        }
    }
    let mut new_directories = BTreeMap::<PathBuf, File>::new();
    let mut changes = apply.changes.iter().collect::<Vec<_>>();
    changes.sort_by_key(|change| change.relative_path());
    for change in changes {
        let path = change.relative_path();
        if installed.contains(&path) {
            continue;
        }
        target.check_binding()?;
        let (parent, destination) = target.parent(&path)?;
        let verify = || -> Result<(), OverlayError> {
            target.check_binding()?;
            let (current_parent, _) = target.parent(&path)?;
            let before = parent.metadata()?;
            let current = current_parent.metadata()?;
            if (before.dev(), before.ino()) != (current.dev(), current.ino()) {
                return Err(OverlayError::Apply(
                    "project parent rebound during publication".into(),
                ));
            }
            let preimage = apply
                .preimages
                .iter()
                .find(|preimage| preimage.relative_path() == path)
                .ok_or_else(|| {
                    OverlayError::InvalidState("project intent missing selected preimage".into())
                })?;
            target.validate_preimages(
                record,
                std::slice::from_ref(preimage),
                &apply.changes,
                recovering && change.new_type == Some(ChangeEntryType::Directory),
            )
        };
        verify()?;
        // Retire child claims before the parent can become read-only.
        let finalize_parent = path
            .parent()
            .is_some_and(|p| new_directories.contains_key(p));
        let publication = Publication::Batch(batch).child(&path, finalize_parent);
        if change.kind == ChangeKind::Deleted {
            publication.leaf(&parent, &destination, None, verify)?;
        } else {
            let source = record.upper.path().join(&path);
            let metadata = fs::symlink_metadata(&source)?;
            if change.new_type == Some(ChangeEntryType::Directory) && path_exists(&destination) {
                // Recovery may encounter an already-published new directory.
                if !recovering
                    || !project_desired_matches(
                        &target.fingerprint(&path)?,
                        &published_fingerprint(record.upper.path(), &path)?,
                        &path,
                        &apply.changes,
                    )
                {
                    return Err(OverlayError::Apply(
                        "project directory publication conflict".into(),
                    ));
                }
                let directory = open_nofollow_directory(&destination)?;
                batch.check_directory(&path, &directory)?;
                verify()?;
                let held = fingerprint_at(&fd_directory(&directory), Path::new(""))?;
                if !project_desired_matches(
                    &held,
                    &published_fingerprint(record.upper.path(), &path)?,
                    &path,
                    &apply.changes,
                ) {
                    return Err(OverlayError::Apply(
                        "project directory rebound before resuming children".into(),
                    ));
                }
                let identity = crate::logical_identity(&source, &metadata)?;
                directory.set_permissions(fs::Permissions::from_mode(
                    (identity.mode & 0o7777) | 0o700,
                ))?;
                directory.sync_all()?;
                new_directories.insert(path.clone(), directory);
            } else {
                let temporary_dir =
                    fd_directory(&parent).join(format!(".pvisor-apply-{}", uuid::Uuid::new_v4()));
                fs::DirBuilder::new().mode(0o700).create(&temporary_dir)?;
                let temporary_owner = open_nofollow_directory(&temporary_dir)?;
                let temporary = fd_directory(&temporary_owner).join("entry");
                let identity = (metadata.dev(), metadata.ino());
                let result = (|| -> Result<(), OverlayError> {
                    if change.new_type == Some(ChangeEntryType::Directory) {
                        fs::create_dir(&temporary)?;
                    } else if let Some(existing) = hard_links.get(&identity) {
                        use std::os::fd::AsRawFd;
                        let from = c_path(Path::new(&format!(
                            "/proc/self/fd/{}",
                            existing.as_raw_fd()
                        )))?;
                        let to = c_path(&temporary)?;
                        // SAFETY: proc-fd resolves our held inode, not a mutable
                        // target leaf; both paths are live NUL-terminated strings.
                        if unsafe {
                            libc::linkat(
                                libc::AT_FDCWD,
                                from.as_ptr(),
                                libc::AT_FDCWD,
                                to.as_ptr(),
                                libc::AT_SYMLINK_FOLLOW,
                            )
                        } != 0
                        {
                            return Err(io::Error::last_os_error().into());
                        }
                    } else {
                        fs::copy(&source, &temporary)?;
                    }
                    // Acquire the sync/hardlink FD before logical metadata can
                    // remove read access. Never reopen after installing final mode.
                    let published_inode = fs::OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(&temporary)?;
                    if change.new_type == Some(ChangeEntryType::Directory) {
                        let identity = crate::logical_identity(&source, &metadata)?;
                        copy_metadata_with_mode(
                            &source,
                            &temporary,
                            MetadataCopy::LogicalTarget,
                            Some(identity.mode | 0o700),
                        )?;
                    } else if !hard_links.contains_key(&identity) {
                        let identity = crate::logical_identity(&source, &metadata)?;
                        copy_metadata_with_mode(
                            &source,
                            &temporary,
                            MetadataCopy::LogicalTarget,
                            Some(identity.mode | 0o600),
                        )?;
                        published_inode
                            .set_permissions(fs::Permissions::from_mode(identity.mode & 0o7777))?;
                    }
                    published_inode.sync_all()?;
                    if change.new_type == Some(ChangeEntryType::Directory) {
                        verify()?;
                        batch.remember_directory(&path, &published_inode)?;
                        crate::sys::move_leaf(&temporary_owner, &temporary, &parent, &destination)?;
                        new_directories.insert(path.clone(), published_inode);
                    } else {
                        publication.leaf(
                            &parent,
                            &destination,
                            Some((&temporary_owner, &temporary)),
                            verify,
                        )?;
                        if metadata.nlink() > 1 {
                            hard_links.insert(identity, published_inode);
                        }
                    }
                    Ok(())
                })();
                // Only our initialized temporary namespace, never target tree cleanup.
                let _ = fs::remove_file(&temporary);
                let _ = fs::remove_dir(&temporary);
                let _ = fs::remove_dir(&temporary_dir);
                result?;
            }
        }
        parent.sync_all()?;
    }
    // Finalize bottom-up only after every child is durable. Recovery first
    // reopens final/working directories above, restores working access, replays
    // children, then follows this same order (even after partial finalization).
    for (path, directory) in new_directories.iter().rev() {
        target.check_binding()?;
        let reopened = target.directory(target.relative(path)?)?;
        let held = directory.metadata()?;
        let current = reopened.metadata()?;
        if (held.dev(), held.ino()) != (current.dev(), current.ino()) {
            return Err(OverlayError::Apply(
                "project directory rebound before final metadata".into(),
            ));
        }
        let desired = published_fingerprint(record.upper.path(), path)?;
        if !project_desired_matches(
            &fingerprint_at(&fd_directory(directory), Path::new(""))?,
            &desired,
            path,
            &apply.changes,
        ) {
            return Err(OverlayError::Apply(
                "project directory metadata changed before finalization".into(),
            ));
        }
        let source = record.upper.path().join(path);
        let identity = crate::logical_identity(&source, &fs::symlink_metadata(&source)?)?;
        copy_metadata_with_mode(
            &source,
            &fd_directory(directory),
            MetadataCopy::LogicalTarget,
            Some(identity.mode | 0o700),
        )?;
        directory.set_permissions(fs::Permissions::from_mode(identity.mode & 0o7777))?;
        directory.sync_all()?;
    }
    publication::verify_batch(
        record,
        &apply.apply_id,
        &apply.preimages,
        &apply.changes,
        Some(target),
        &[],
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyTargetKind {
    Directory,
    FilesystemRoot,
}

impl ApplyTargetKind {
    // The caller supplies a canonical path; keeping classification pure also
    // lets tests exercise root policy without applying to the real host root.
    fn from_canonical_path(target: &Path) -> Self {
        if target == Path::new("/") {
            Self::FilesystemRoot
        } else {
            Self::Directory
        }
    }

    fn resolve(record: &OverlayRecord) -> Result<Self, OverlayError> {
        Ok(Self::from_canonical_path(&fs::canonicalize(
            &record.target,
        )?))
    }

    fn validate_changes(self, changes: &[ChangeEntry]) -> Result<(), OverlayError> {
        if self == Self::FilesystemRoot
            && let Some(change) = changes.iter().find(|change| {
                replaces_directory(change)
                    || change.relative_path().as_os_str().is_empty()
                    || (change.kind == ChangeKind::TypeChanged
                        && change.new_type == Some(ChangeEntryType::Directory))
            })
        {
            return Err(OverlayError::Apply(format!(
                "rootfs apply does not support directory deletion, whole-directory replacement, opaque replacement or root metadata changes at {}; select ordinary file changes instead",
                change.relative_path().display()
            )));
        }
        Ok(())
    }

    fn backup_dir(
        self,
        record: &OverlayRecord,
        apply_id: &str,
    ) -> Result<Option<PathBuf>, OverlayError> {
        match self {
            Self::Directory => apply_backup_dir(record, apply_id).map(Some),
            Self::FilesystemRoot => Ok(None),
        }
    }
}

struct ApplyTarget<'a> {
    apply_id: &'a str,
    kind: ApplyTargetKind,
}

fn apply_parent(path: &Path) -> Result<&Path, OverlayError> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            OverlayError::Apply(format!(
                "apply path has no parent directory: {}",
                path.display()
            ))
        })
}

fn backup_parts(path: &Path) -> Result<(&Path, &OsStr), OverlayError> {
    let name = path.file_name().ok_or_else(|| {
        OverlayError::Apply(format!(
            "apply backup path has no file name: {}",
            path.display()
        ))
    })?;
    Ok((apply_parent(path)?, name))
}

// Private, same-filesystem backups belong to the durable apply_id. They survive
// errors and are removed only after the ledger commits, never by temporary Drop.
fn apply_backup_dir(record: &OverlayRecord, apply_id: &str) -> Result<PathBuf, OverlayError> {
    let target = fs::canonicalize(&record.target)?;
    let parent = target
        .parent()
        .ok_or_else(|| OverlayError::Apply("cannot replace the filesystem root".into()))?;
    Ok(parent.join(format!(
        ".pvisor-apply-backup-{}-{}",
        path_digest(&target),
        path_digest(Path::new(apply_id))
    )))
}

fn replacement_paths(changes: &[ChangeEntry]) -> Result<Vec<PathBuf>, OverlayError> {
    let mut paths = changes
        .iter()
        .filter(|change| {
            replaces_directory(change)
                || (change.kind == ChangeKind::TypeChanged
                    && change.new_type == Some(ChangeEntryType::Directory))
        })
        .map(ChangeEntry::relative_path)
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    let mut roots = Vec::new();
    for path in paths {
        crate::OverlayCore::validate_rel(&path)?;
        if path.as_os_str().is_empty() {
            return Err(OverlayError::Apply(
                "opaque root apply is unsupported; select explicit subdirectories".into(),
            ));
        }
        if !roots.iter().any(|root: &PathBuf| path.starts_with(root)) {
            roots.push(path);
        }
    }
    Ok(roots)
}

// Publish only a fully initialized directory. Incomplete private siblings never
// become the durable apply_id's backup and are never adopted by recovery.
fn publish_backup_dir(
    path: &Path,
    initialize: impl FnOnce(&Path) -> Result<(), OverlayError>,
) -> Result<(), OverlayError> {
    let (parent, _) = backup_parts(path)?;
    let temporary = parent.join(format!(".pvisor-apply-init-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&temporary)?;
    let result = (|| {
        initialize(&temporary)?;
        crate::sys::publish_no_replace(&temporary, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&temporary);
    result
}

fn open_backup_dir(path: &Path) -> Result<File, OverlayError> {
    let (_, name) = backup_parts(path)?;
    let expected = name.as_bytes();
    if !path.try_exists()? {
        create_owned_directory(path, expected)?;
    }
    let (directory, contents) = read_owned_directory(path, expected.len())?;
    if contents != expected {
        return Err(OverlayError::Apply(
            "apply backup ownership receipt mismatch; retained for inspection".into(),
        ));
    }
    Ok(directory)
}

fn create_owned_directory(path: &Path, receipt: &[u8]) -> Result<(), OverlayError> {
    publish_backup_dir(path, |temporary| write_owner(temporary, receipt))
}

fn write_owner(temporary: &Path, receipt: &[u8]) -> Result<(), OverlayError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(temporary.join(".pvisor-owner"))?;
    io::Write::write_all(&mut file, receipt)?;
    file.sync_all()?;
    File::open(temporary)?.sync_all()?;
    Ok(())
}

fn read_owned_directory(path: &Path, limit: usize) -> Result<(File, Vec<u8>), OverlayError> {
    let directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = directory.metadata()?;
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
        return Err(OverlayError::Apply(
            "apply backup directory must be private and owned by the current user".into(),
        ));
    }
    // Permissions alone do not make an existing host directory ours. Only a
    // privately initialized backup may mint this durable ownership receipt.
    let receipt = path.join(".pvisor-owner");
    Ok((directory, read_receipt(&receipt, limit)?))
}

fn read_receipt(path: &Path, limit: usize) -> Result<Vec<u8>, OverlayError> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err(OverlayError::Apply(
            "unowned apply backup directory; retained for inspection".into(),
        ));
    }
    let mut contents = Vec::new();
    io::Read::read_to_end(
        &mut io::Read::take(&mut file, limit as u64 + 1),
        &mut contents,
    )?;
    if contents.len() as u64 != metadata.len() {
        return Err(OverlayError::Apply(
            "apply receipt changed while reading".into(),
        ));
    }
    Ok(contents)
}

// Only renames performed by this attempt can advance a parent's expected mtime.
#[derive(Default)]
struct ReplacementParents(BTreeMap<PathBuf, fs::Metadata>);

impl ReplacementParents {
    fn check(&self, parent: &Path) -> Result<bool, OverlayError> {
        let Some(expected) = self.0.get(parent) else {
            return Ok(false);
        };
        let current = fs::symlink_metadata(parent)?;
        if (
            current.dev(),
            current.ino(),
            current.mtime(),
            current.mtime_nsec(),
        ) != (
            expected.dev(),
            expected.ino(),
            expected.mtime(),
            expected.mtime_nsec(),
        ) {
            return Err(OverlayError::Apply(format!(
                "target changed after staging at {}; refusing to overwrite concurrent changes",
                parent.display()
            )));
        }
        Ok(true)
    }

    fn rename(
        &mut self,
        parent: &Path,
        rename: impl FnOnce(&File) -> Result<(), OverlayError>,
    ) -> Result<File, OverlayError> {
        let directory = open_nofollow_directory(parent)?;
        self.check(parent)?;
        rename(&directory)?;
        self.0.insert(parent.to_owned(), directory.metadata()?);
        self.check(parent)?;
        Ok(directory)
    }
}

fn deleted_tree(changes: &[ChangeEntry], path: &Path) -> bool {
    changes
        .iter()
        .any(|change| change.kind == ChangeKind::Deleted && change.relative_path() == path)
}

// A host addition has no preimage to compare. Directory timestamps alone
// cannot prove that the journal covers the entire tree being displaced.
fn verify_tree_names(
    root: &Path,
    path: &Path,
    preimages: &[PathPreimage],
) -> Result<(), OverlayError> {
    let known = preimages
        .iter()
        .filter(|p| p.state != PathFingerprint::Absent)
        .map(PathPreimage::relative_path)
        .collect::<BTreeSet<_>>();
    fn visit(root: &Path, path: &Path, known: &BTreeSet<PathBuf>) -> Result<(), OverlayError> {
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let child = path.join(entry.file_name());
            if !known.contains(&child) {
                return Err(OverlayError::Apply(format!(
                    "target changed after staging at {}: unrecorded entry in replacement tree",
                    child.display()
                )));
            }
            if entry.file_type()?.is_dir() {
                visit(&entry.path(), &child, known)?;
            }
        }
        Ok(())
    }
    match fs::symlink_metadata(root) {
        Ok(m) if m.is_dir() => visit(root, path, &known),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn verify_displaced_tree(
    slot: &Path,
    path: &Path,
    preimages: &[PathPreimage],
) -> Result<(), OverlayError> {
    let (parent, name) = backup_parts(slot)?;
    for preimage in preimages
        .iter()
        .filter(|preimage| preimage.relative_path().starts_with(path))
    {
        let relative = preimage.relative_path();
        let suffix = relative
            .strip_prefix(path)
            .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        let mut displaced = PathBuf::from(name);
        if !suffix.as_os_str().is_empty() {
            displaced.push(suffix);
        }
        if !preimage.state.matches(&fingerprint_at(parent, &displaced)?) {
            return Err(OverlayError::Apply(format!(
                "apply backup changed at {} for {}; original data retained for inspection",
                slot.display(),
                relative.display()
            )));
        }
    }
    verify_tree_names(slot, path, preimages)
}

fn install_replacements(
    Batch {
        record,
        id: apply_id,
    }: Batch<'_>,
    recovering: bool,
    changes: &[ChangeEntry],
    selected: &BTreeSet<PathBuf>,
    preimages: &[PathPreimage],
    hard_links: &mut HashMap<(u64, u64), PathBuf>,
    parents: &mut ReplacementParents,
) -> Result<Vec<publication::Tree>, OverlayError> {
    let roots = replacement_paths(changes)?;
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    let backup = apply_backup_dir(record, apply_id)?;
    let _directory = open_backup_dir(&backup)?;
    let mut trees = Vec::with_capacity(roots.len());
    for path in roots {
        let destination = record.target.join(&path);
        let source = record.upper.path().join(&path);
        let delete = deleted_tree(changes, &path);
        if !parents.check(apply_parent(&destination)?)?
            && let Some(parent) = path.parent()
            && let Some(expected) = preimages.iter().find(|p| p.relative_path() == parent)
        {
            validate_target_preimages(record, std::slice::from_ref(expected), changes, recovering)?;
        }
        let metadata = (!delete)
            .then(|| fs::symlink_metadata(&source))
            .transpose()?;
        let tree = publication::Tree::install(
            &path,
            &record.target,
            &backup,
            parents,
            delete,
            |candidate| {
                if metadata.as_ref().is_some_and(fs::Metadata::is_dir) {
                    fs::create_dir(candidate)?;
                    apply_selected_directory(&source, candidate, &path, selected, hard_links)?;
                } else {
                    let dir = open_nofollow_directory(apply_parent(candidate)?)?;
                    copy_upper_entry_checked(
                        Publication::Immediate("private"),
                        &dir,
                        &source,
                        candidate,
                        hard_links,
                        &mut || Ok(()),
                    )?;
                }
                Ok(())
            },
            || verify_displaced_tree(&destination, &path, preimages),
        )?;
        trees.push(tree);
        let Some(metadata) = metadata else { continue };
        // Later siblings can hardlink into a tree installed by an earlier attempt.
        if metadata.is_dir() {
            walk_upper_metadata(&source, &source, &mut |relative, whiteout, meta| {
                if !whiteout
                    && meta.is_file()
                    && meta.nlink() > 1
                    && selected.contains(&path.join(&relative))
                {
                    hard_links.insert((meta.dev(), meta.ino()), destination.join(relative));
                }
                Ok(())
            })?;
        } else if metadata.is_file() && metadata.nlink() > 1 {
            hard_links.insert((metadata.dev(), metadata.ino()), destination);
        }
    }
    Ok(trees)
}

fn cleanup_apply_backups(
    record: &OverlayRecord,
    apply_id: &str,
    target_kind: ApplyTargetKind,
) -> Result<(), OverlayError> {
    let Some(backup) = target_kind.backup_dir(record, apply_id)? else {
        return Ok(());
    };
    let (parent, name) = backup_parts(&backup)?;
    if path_exists(&backup) {
        let directory = open_backup_dir(&backup)?;
        publication::retire_trees(&directory, &backup)?;
        if let Err(error) = fs::remove_dir_all(&backup) {
            // Recursive removal can unlink the verified receipt before failing
            // to remove the directory itself. Preserve live-error retry
            // authority only in that same held directory, never a rebound path.
            if let Err(restore) = restore_backup_receipt(&directory, name) {
                return Err(io::Error::new(
                    error.kind(),
                    format!("{error}; restoring apply backup ownership receipt failed: {restore}"),
                )
                .into());
            }
            return Err(error.into());
        }
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

// Only a directory returned by open_backup_dir may be supplied. Never adopt
// a receipt-less pathname here. Exclusive creation preserves existing entries,
// including collisions. Incomplete receipts fail subsequent validation, but a
// sync error can leave a complete readable receipt that later recovery accepts:
// there is no persistent sync-failed marker. The held fd secures restoration's
// destination, not the preceding pathname-based recursive cleanup.
fn restore_backup_receipt(directory: &File, expected: &std::ffi::OsStr) -> io::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd};

    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            c".pvisor-owner".as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut receipt = unsafe { File::from_raw_fd(fd) };
    io::Write::write_all(&mut receipt, expected.as_bytes())?;
    receipt.sync_all()?;
    directory.sync_all()
}

#[cfg(test)]
thread_local! {
    static AFTER_BATCH_SCAN: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    static BEFORE_BATCH_CHECK: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

fn apply_prepared_target(
    record: &OverlayRecord,
    selected_paths: &BTreeSet<PathBuf>,
    preimages: &[PathPreimage],
    changes: &[ChangeEntry],
    selection: &ApplySelection,
    recovering: bool,
    target: ApplyTarget<'_>,
) -> Result<Vec<PathPreimage>, OverlayError> {
    let ApplyTarget {
        apply_id,
        kind: target_kind,
    } = target;
    target_kind.validate_changes(changes)?;
    // Validate before restoring backups or publishing any target mutation.
    validate_upper_logical_identities(record, &upper_inventory(record.upper.path())?)?;
    let backup = target_kind.backup_dir(record, apply_id)?;
    let selection = CompiledApplySelection::compile(selection)?;
    validate_protected_effects(record, changes, &selection)?;
    let indexed_preimages = preimages
        .iter()
        .map(|preimage| (preimage.relative_path(), preimage))
        .collect::<BTreeMap<_, _>>();
    if indexed_preimages.len() != preimages.len()
        || selected_paths
            .iter()
            .any(|p| !indexed_preimages.contains_key(p))
    {
        return Err(OverlayError::InvalidState(
            "inconsistent prepared apply paths or preimages".into(),
        ));
    }
    if recovering && backup.is_some() {
        // After exchange the original descendants are visible only in the receipt's slot.
        if record.access_policy.has_denials() || !selection.excludes.is_empty() {
            for root in replacement_paths(changes)? {
                for (path, preimage) in indexed_preimages
                    .range(root.clone()..)
                    .take_while(|(path, _)| path.starts_with(&root))
                {
                    if preimage.state != PathFingerprint::Absent
                        && let Err(error) = check_protected_path(record, &selection, path)
                    {
                        if deleted_tree(changes, &root) {
                            let backup = apply_backup_dir(record, apply_id)?;
                            if backup.try_exists()? {
                                open_backup_dir(&backup)?;
                                publication::Tree::restore_deleted(&record.target, &backup, &root)?;
                            }
                        }
                        return Err(error);
                    }
                }
            }
        }
    }
    let batch = Batch {
        record,
        id: apply_id,
    };
    let installed = if recovering {
        publication::reconcile(
            record,
            apply_id,
            preimages,
            changes,
            None,
            publication::Phase::Recover,
        )?
    } else {
        BTreeSet::new()
    };
    validate_target_preimages(record, preimages, changes, recovering).map_err(
        |error| match &backup {
            Some(backup) if path_exists(backup) => OverlayError::Apply(format!(
                "{error}; original replacement data retained at {}",
                backup.display()
            )),
            _ => error,
        },
    )?;
    let mut parents = ReplacementParents::default();
    let upper_dir = record.upper.path();
    let mut hard_links = HashMap::new();
    for path in &installed {
        if let Ok(meta) = fs::symlink_metadata(upper_dir.join(path))
            && meta.is_file()
            && meta.nlink() > 1
        {
            hard_links.insert((meta.dev(), meta.ino()), record.target.join(path));
        }
    }
    let replaced = install_replacements(
        batch,
        recovering,
        changes,
        selected_paths,
        preimages,
        &mut hard_links,
        &mut parents,
    )?;
    if !selected_paths.is_empty() {
        let remaining_paths = selected_paths
            .iter()
            .filter(|path| {
                !installed.contains(*path)
                    && !replaced.iter().any(|tree| path.starts_with(&tree.path))
            })
            .cloned()
            .collect();
        let target = fs::canonicalize(&record.target)?;
        apply_selected_directory_checked(
            Publication::Batch(batch),
            upper_dir,
            &target,
            Path::new(""),
            &remaining_paths,
            &mut hard_links,
            &mut |path, recursive| {
                if !parents.0.is_empty()
                    && !recursive
                    && parents.check(&record.target.join(path))?
                    && let Some(expected) = indexed_preimages.get(path)
                    && matches!(expected.state, PathFingerprint::Directory { .. })
                    && recovery_fingerprint_matches(
                        &fingerprint_at(&record.target, path)?,
                        &expected.state,
                    )
                {
                    return Ok(());
                }
                validate_target_path(
                    record,
                    &indexed_preimages,
                    changes,
                    recovering
                        && (indexed_preimages
                            .get(path)
                            .is_some_and(|p| matches!(p.state, PathFingerprint::Directory { .. }))
                            || changes.iter().any(|c| {
                                c.new_type == Some(ChangeEntryType::Directory)
                                    && c.relative_path() == path
                            })),
                    path,
                    recursive,
                )
            },
        )?;
    }
    publication::verify_batch(record, apply_id, preimages, changes, None, &replaced)
}

fn validate_upper_logical_identities(
    record: &OverlayRecord,
    entries: &[UpperEntry],
) -> Result<(), OverlayError> {
    let upper = record.upper.path();
    if !upper.is_dir() {
        return Ok(());
    }
    crate::logical_identity(upper, &fs::symlink_metadata(upper)?)?;
    for entry in entries {
        if !entry.whiteout {
            crate::logical_identity(&upper.join(&entry.relative), &entry.metadata)?;
        }
    }
    Ok(())
}

#[cfg(test)]
fn prepare_apply_preimages(
    record: &OverlayRecord,
    selected_paths: &BTreeSet<PathBuf>,
    changes: &[ChangeEntry],
) -> Result<Vec<PathPreimage>, OverlayError> {
    Workspace::recorded(load_preimages(&record.stage_dir.join("preimages"))?)
        .select(selected_paths, changes)
}

fn check_protected_path(
    record: &OverlayRecord,
    selection: &CompiledApplySelection,
    path: &Path,
) -> Result<(), OverlayError> {
    if record.access_policy.denied(path)
        || selection.excluded(path)
        || record
            .excluded_paths
            .iter()
            .any(|prefix| crate::core::path_has_prefix(path, prefix))
    {
        return Err(OverlayError::Apply(format!(
            "apply would affect protected path {}",
            path.display()
        )));
    }
    Ok(())
}

fn validate_protected_effects(
    record: &OverlayRecord,
    changes: &[ChangeEntry],
    selection: &CompiledApplySelection,
) -> Result<(), OverlayError> {
    validate_excluded_changes(record, changes)?;
    fn check_tree(
        record: &OverlayRecord,
        selection: &CompiledApplySelection,
        path: &Path,
    ) -> Result<(), OverlayError> {
        check_protected_path(record, selection, path)?;
        let physical = record.target.join(path);
        match fs::symlink_metadata(&physical) {
            Ok(metadata) if metadata.is_dir() => {
                for entry in fs::read_dir(physical)? {
                    check_tree(record, selection, &path.join(entry?.file_name()))?;
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
    for change in changes {
        let path = change.relative_path();
        OverlayCore::validate_rel(&path)?;
        check_protected_path(record, selection, &path)?;
        if replaces_directory(change) {
            // Exclusions reserve their paths even if currently absent, or if
            // recovery has already moved the original tree into its backup.
            if record
                .excluded_paths
                .iter()
                .any(|excluded| crate::core::path_has_prefix(excluded, &path))
            {
                return Err(OverlayError::Apply(format!(
                    "cannot replace directory {} containing excluded paths",
                    path.display()
                )));
            }
            if record.access_policy.has_denials() || !selection.excludes.is_empty() {
                check_tree(record, selection, &path)?;
            }
        }
    }
    Ok(())
}

fn replaces_directory(change: &ChangeEntry) -> bool {
    change.kind == ChangeKind::Opaque
        || (change.old_type == Some(ChangeEntryType::Directory)
            && matches!(change.kind, ChangeKind::Deleted | ChangeKind::TypeChanged))
}

fn recovery_fingerprint_matches(current: &PathFingerprint, expected: &PathFingerprint) -> bool {
    if expected.matches(current) {
        return true;
    }
    matches!(
        (current, expected),
        (
            PathFingerprint::Directory {
                mode: current_mode,
                uid: current_uid,
                gid: current_gid,
                ..
            },
            PathFingerprint::Directory {
                mode: expected_mode,
                uid: expected_uid,
                gid: expected_gid,
                ..
            }
        ) if current_mode == expected_mode
            && current_uid == expected_uid
            && current_gid == expected_gid
            && (expected.xattrs().is_none() || current.xattrs() == expected.xattrs())
    )
}

fn desired_fingerprint(
    record: &OverlayRecord,
    path: &Path,
    changes: &[ChangeEntry],
) -> Result<Option<PathFingerprint>, OverlayError> {
    let Some(change) = changes.iter().find(|change| {
        change.relative_path() == path
            || (replaces_directory(change) && path.starts_with(change.relative_path()))
    }) else {
        return Ok(None);
    };
    if change.kind == ChangeKind::Deleted
        || (change.kind == ChangeKind::TypeChanged && change.relative_path() != path)
    {
        return Ok(Some(PathFingerprint::Absent));
    }
    Ok(Some(published_fingerprint(record.upper.path(), path)?))
}

fn validate_target_preimages(
    record: &OverlayRecord,
    preimages: &[PathPreimage],
    changes: &[ChangeEntry],
    recovering: bool,
) -> Result<(), OverlayError> {
    for preimage in preimages {
        let path = preimage.relative_path();
        let current = fingerprint_at(&record.target, &path)?;
        if preimage.state.matches(&current) {
            continue;
        }
        // A child publication can change its parent's timestamp before confirmation.
        if recovering
            && changes.iter().any(|change| {
                let child = change.relative_path();
                child != path && child.starts_with(&path)
            })
            && matches!(preimage.state, PathFingerprint::Directory { .. })
            && recovery_fingerprint_matches(&current, &preimage.state)
        {
            continue;
        }
        if recovering
            && desired_fingerprint(record, &path, changes)?
                .is_some_and(|desired| recovery_fingerprint_matches(&current, &desired))
        {
            continue;
        }
        return Err(OverlayError::Apply(format!(
            "target changed after staging at {}; refusing to overwrite concurrent changes",
            record.target.join(&path).display()
        )));
    }
    Ok(())
}

fn validate_target_path(
    record: &OverlayRecord,
    preimages: &BTreeMap<PathBuf, &PathPreimage>,
    changes: &[ChangeEntry],
    recovering: bool,
    path: &Path,
    recursive: bool,
) -> Result<(), OverlayError> {
    if recursive {
        for (_, preimage) in preimages
            .range(path.to_path_buf()..)
            .take_while(|(candidate, _)| candidate.starts_with(path))
        {
            validate_target_preimages(
                record,
                std::slice::from_ref(*preimage),
                changes,
                recovering,
            )?;
        }
    } else if let Some(preimage) = preimages.get(path) {
        validate_target_preimages(record, std::slice::from_ref(*preimage), changes, recovering)?;
    }
    Ok(())
}

fn complete_target_applied(
    record: &mut OverlayRecord,
    lower_dirs: &[PathBuf],
) -> Result<Vec<ChangeEntry>, OverlayError> {
    if record.state == OverlayState::Applied {
        cleanup_terminal_overlay_data(record)?;
        return Ok(Vec::new());
    }
    require_upper(record.upper.path())?;
    let remaining = overlay_changes(record, lower_dirs)?;
    let mut published = record.clone();
    published.state = if remaining.is_empty() {
        OverlayState::Applied
    } else {
        OverlayState::Staged
    };
    write_overlay_record(&published)?;
    *record = published;
    if remaining.is_empty() {
        cleanup_terminal_overlay_data(record)?;
    }
    Ok(remaining)
}

/// Project a terminal core publication over an older runtime record. A matching
/// generation and backing identity are required; unrelated/stale metadata cannot
/// terminate a new workspace.
pub fn reconcile_terminal_overlay(record: &mut OverlayRecord) -> Result<bool, OverlayError> {
    if !matches!(record.state, OverlayState::Active | OverlayState::Staged) {
        return Ok(false);
    }
    if !overlay_meta_path(&record.stage_dir).try_exists()? {
        return Ok(false);
    }
    let published = load_overlay_record(&record.stage_dir)?;
    if same_backing(&published, record) && terminal_for_generation(&published, record) {
        *record = published;
        return Ok(true);
    }
    Ok(false)
}

fn same_backing(a: &OverlayRecord, b: &OverlayRecord) -> bool {
    a.id == b.id && a.stage_dir == b.stage_dir && a.upper == b.upper
}

fn terminal_for_generation(published: &OverlayRecord, record: &OverlayRecord) -> bool {
    published.generation == record.generation
        && matches!(
            published.state,
            OverlayState::Applied | OverlayState::Discarded
        )
}

// Observers ignore unrelated publications. A writer holding the target lock
// must instead refuse a replaced backing or a newer workspace generation.
fn reconcile_locked(record: &mut OverlayRecord) -> Result<(), OverlayError> {
    if !overlay_meta_path(&record.stage_dir).try_exists()? {
        if record.state == OverlayState::Discarded {
            return Err(OverlayError::InvalidState(
                "missing discard decision".into(),
            ));
        }
        return Ok(());
    }
    let published = load_overlay_record(&record.stage_dir)?;
    if !same_backing(&published, record)
        || published.target != record.target
        || published.generation > record.generation
    {
        return Err(OverlayError::InvalidState(
            "source no longer owns this workspace".into(),
        ));
    }
    if record.state == OverlayState::Discarded {
        // The runtime advances its generation once after core publication.
        if published.state != OverlayState::Discarded
            || published.merged_dir != record.merged_dir
            || (published.generation != record.generation
                && published.generation.checked_add(1) != Some(record.generation))
        {
            return Err(OverlayError::InvalidState(
                "discarded workspace no longer matches its publication".into(),
            ));
        }
    } else if terminal_for_generation(&published, record)
        && matches!(record.state, OverlayState::Active | OverlayState::Staged)
    {
        *record = published;
    }
    Ok(())
}

/// Merge the complete staging upper onto `target`.
pub fn apply_overlay(record: &mut OverlayRecord) -> Result<(), OverlayError> {
    let lower_dirs = vec![
        record
            .baseline_lower
            .clone()
            .unwrap_or_else(|| record.target.clone()),
    ];
    apply_overlay_selected(record, &lower_dirs, &ApplySelection::default()).map(|_| ())
}

/// Publish the discard decision before removing staging data. After publication
/// a cleanup error is retryable, but the discarded files cannot be applied.
pub fn discard_overlay(record: &mut OverlayRecord) -> Result<(), OverlayError> {
    let _target_lock = TargetApplyLock::acquire(&record.target)?;
    reconcile_locked(record)?;
    if has_pending_applies(record)? {
        return Err(OverlayError::InvalidState(
            "pending apply must be recovered before dropping its staging data".into(),
        ));
    }
    match record.state {
        OverlayState::Discarded => {
            // A prior atomic rename may have succeeded but failed directory sync.
            File::open(&record.stage_dir)?.sync_all()?;
        }
        OverlayState::Applied => {
            return Err(OverlayError::InvalidState(format!(
                "overlay {} was already applied; drop cannot undo applied changes",
                record.id
            )));
        }
        OverlayState::Active | OverlayState::Staged => {
            let mut decision = record.clone();
            decision.state = OverlayState::Discarded;
            #[cfg(test)]
            crash_process::interrupt("drop-before-decision");
            write_overlay_record(&decision)?;
            #[cfg(test)]
            crash_process::interrupt("drop-decided");
            *record = decision;
        }
    }
    cleanup_terminal_overlay_data(record).map_err(|error| {
        OverlayError::Persist(format!(
            "discard committed; retry drop to finish cleanup: {error}"
        ))
    })
}

pub fn cleanup_terminal_overlay_data(record: &OverlayRecord) -> Result<(), OverlayError> {
    remove_path(&record.upper.upper_dir)?;
    #[cfg(test)]
    crash_process::interrupt("drop-upper");
    remove_path(&record.upper.work_dir)?;
    #[cfg(test)]
    crash_process::interrupt("drop-work");

    // Never recursively remove a mountpoint: after a clean teardown this is
    // either absent or an empty placeholder. A non-empty directory is retained
    // for inspection instead of risking traversal into a stale mount.
    if record.merged_dir.starts_with(&record.stage_dir) {
        match fs::remove_dir(&record.merged_dir) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
fn apply_upper_onto_target(upper: &Path, target: &Path) -> Result<(), OverlayError> {
    let target = fs::canonicalize(target)?;
    if !fs::symlink_metadata(&target)?.is_dir() {
        return Err(OverlayError::Apply(
            "apply target must be a real directory".into(),
        ));
    }

    let mut hard_links = HashMap::new();
    apply_directory(upper, &target, &mut hard_links, false)
}

#[cfg(test)]
fn apply_selected_upper(
    upper: &Path,
    target: &Path,
    selected: &BTreeSet<PathBuf>,
) -> Result<(), OverlayError> {
    let target = fs::canonicalize(target)?;
    if !fs::symlink_metadata(&target)?.is_dir() {
        return Err(OverlayError::Apply(
            "apply target must be a real directory".into(),
        ));
    }

    let mut hard_links = HashMap::new();
    apply_selected_directory(upper, &target, Path::new(""), selected, &mut hard_links)
}

fn apply_selected_directory(
    source: &Path,
    destination: &Path,
    relative: &Path,
    selected: &BTreeSet<PathBuf>,
    hard_links: &mut HashMap<(u64, u64), PathBuf>,
) -> Result<(), OverlayError> {
    apply_selected_directory_checked(
        Publication::Immediate("private"),
        source,
        destination,
        relative,
        selected,
        hard_links,
        &mut |_, _| Ok(()),
    )
}

fn apply_selected_directory_checked(
    publication: Publication<'_>,
    source: &Path,
    destination: &Path,
    relative: &Path,
    selected: &BTreeSet<PathBuf>,
    hard_links: &mut HashMap<(u64, u64), PathBuf>,
    verify_target: &mut dyn FnMut(&Path, bool) -> Result<(), OverlayError>,
) -> Result<(), OverlayError> {
    let before = match fs::symlink_metadata(destination) {
        Ok(meta) if meta.is_dir() => Some((meta.dev(), meta.ino())),
        Ok(_) => {
            return Err(OverlayError::Apply(format!(
                "target changed after staging at {}",
                destination.display()
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    verify_target(relative, false)?;
    if before.is_none() {
        if let Publication::Batch(batch) = publication {
            publish_backup_dir(destination, |temp| {
                let dir = open_nofollow_directory(temp)?;
                copy_host_metadata(source, temp)?;
                dir.sync_all()?;
                batch.remember_directory(relative, &dir)
            })?;
        } else {
            fs::create_dir(destination)?;
        }
    }
    let durable_directory = open_nofollow_directory(destination)?;
    let directory_identity = durable_directory.metadata()?;
    if before
        .is_some_and(|expected| expected != (directory_identity.dev(), directory_identity.ino()))
    {
        return Err(OverlayError::Apply(format!(
            "target changed after staging at {}",
            destination.display()
        )));
    }
    let directory_fingerprint = if selected.contains(relative) {
        Some(fingerprint_at(destination, Path::new(""))?)
    } else {
        None
    };
    let opaque = crate::is_opaque_directory(source);
    if opaque && selected.contains(relative) {
        verify_target(relative, true)?;
        if fs::read_dir(destination)?.next().transpose()?.is_some() {
            return Err(OverlayError::Apply(
                "opaque replacement requires an empty private directory".into(),
            ));
        }
    }

    let finalize = selected.contains(relative);
    let entries = fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
    for entry in &entries {
        let name = entry.file_name();
        if name == OPAQUE_WHITEOUT
            || name == crate::ROOT_METADATA_NAME
            || is_copy_up_directory(entry)?
        {
            continue;
        }
        if let Some(victim) = whiteout_target(&name) {
            let logical = relative.join(victim);
            if selected.contains(&logical) {
                publication.child(&logical, finalize).leaf(
                    &durable_directory,
                    &destination.join(victim),
                    None,
                    || verify_target(&logical, true),
                )?;
            }
        }
    }

    for entry in entries {
        let name = entry.file_name();
        if name.as_bytes().starts_with(WHITEOUT_PREFIX.as_bytes()) {
            continue;
        }
        let logical = relative.join(&name);
        let source_path = entry.path();
        let metadata = fs::symlink_metadata(&source_path)?;
        if metadata.is_dir() {
            let has_selected_descendant = selected
                .iter()
                .any(|path| path != &logical && path.starts_with(&logical));
            if selected.contains(&logical) || has_selected_descendant {
                let target_path = destination.join(&name);
                apply_selected_directory_checked(
                    publication,
                    &source_path,
                    &target_path,
                    &logical,
                    selected,
                    hard_links,
                    verify_target,
                )?;
            }
        } else if selected.contains(&logical) {
            copy_upper_entry_checked(
                publication.child(&logical, finalize),
                &durable_directory,
                &source_path,
                &destination.join(name),
                hard_links,
                &mut || verify_target(&logical, false),
            )?;
            #[cfg(test)]
            crash_process::interrupt("first-target");
        }
    }
    if selected.contains(relative)
        && (!relative.as_os_str().is_empty()
            || path_exists(&source.join(crate::ROOT_METADATA_NAME)))
    {
        let current = fs::symlink_metadata(destination)?;
        if (current.dev(), current.ino()) != (directory_identity.dev(), directory_identity.ino())
            || directory_fingerprint.as_ref().is_some_and(|expected| {
                // Child publication changes mtime; permissions, ownership and
                // xattrs remain protected against concurrent metadata edits.
                fingerprint_at(destination, Path::new(""))
                    .map(|current| !recovery_fingerprint_matches(&current, expected))
                    .unwrap_or(true)
            })
        {
            return Err(OverlayError::Apply(format!(
                "target changed after staging at {}; refusing to overwrite concurrent changes",
                destination.display()
            )));
        }
        copy_host_metadata(source, destination)?;
    }
    // Covers pure deletes, empty directories and directory metadata, as well as files.
    durable_directory.sync_all()?;
    if let Some(parent) = destination.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn apply_ledger_path(stage_dir: &Path) -> PathBuf {
    stage_dir.join(APPLY_LEDGER_FILENAME)
}

pub fn load_apply_records(stage_dir: &Path) -> Result<Vec<ApplyRecord>, OverlayError> {
    let mut ledger = load_apply_ledger(stage_dir)?;
    if let Some(refs) = ledger.references {
        refs.restore(stage_dir, &mut ledger.records)?;
    }
    Ok(ledger.records)
}

fn load_apply_ledger(stage_dir: &Path) -> Result<ApplyLedger, OverlayError> {
    let path = apply_ledger_path(stage_dir);
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(ApplyLedger::default()),
        Err(error) => return Err(error.into()),
    };
    let ledger = serde_json::from_slice::<ApplyLedger>(&raw)
        .map_err(|error| OverlayError::Meta(format!("{}: {error}", path.display())))?;
    if !matches!(
        ledger.schema_version,
        APPLY_LEDGER_SCHEMA_VERSION | PROJECT_APPLY_SCHEMA_VERSION
    ) {
        return Err(OverlayError::Meta(format!(
            "{}: unsupported apply ledger schema {}",
            path.display(),
            ledger.schema_version
        )));
    }
    let mut ids = BTreeSet::new();
    for (index, record) in ledger.records.iter().enumerate() {
        if record.apply_id.is_empty()
            || !ids.insert(&record.apply_id)
            || (record.state != ApplyRecordState::Committed && index + 1 != ledger.records.len())
        {
            return Err(OverlayError::Meta(
                "invalid apply id or non-final pending batch".into(),
            ));
        }
        if (record.schema_version == PROJECT_APPLY_SCHEMA_VERSION)
            != ledger.project_boundaries.contains_key(&record.apply_id)
        {
            return Err(OverlayError::Meta(
                "project intent requires its durable boundary".into(),
            ));
        }
        for path in &record.planned_paths {
            OverlayCore::validate_rel(path)?;
        }
        for change in &record.changes {
            OverlayCore::validate_rel(&change.relative_path())?;
        }
        for preimage in &record.preimages {
            OverlayCore::validate_rel(&preimage.relative_path())?;
        }
    }
    if ledger
        .source
        .as_ref()
        .is_some_and(|source| source.start >= ledger.records.len())
        || (ledger.resume.is_some() && ledger.source.is_none())
    {
        return Err(OverlayError::Meta("invalid workspace history".into()));
    }
    if ledger.pending.is_some()
        && ledger
            .records
            .last()
            .is_none_or(|r| r.state == ApplyRecordState::Committed)
    {
        return Err(OverlayError::Meta("orphan apply recovery evidence".into()));
    }
    if !ledger.project_boundaries.is_empty()
        && ledger.schema_version != PROJECT_APPLY_SCHEMA_VERSION
    {
        return Err(OverlayError::Meta(
            "project boundaries require ledger schema 3".into(),
        ));
    }
    for id in ledger.project_boundaries.keys() {
        if !ledger.records.iter().any(|record| &record.apply_id == id) {
            return Err(OverlayError::Meta("orphan project apply boundary".into()));
        }
    }
    if ledger.projection_digest != ledger.projection_digest()? {
        return Err(OverlayError::Meta("workspace projection changed".into()));
    }
    Ok(ledger)
}

impl ApplyLedger {
    fn projection_digest(&self) -> io::Result<Option<[u8; 32]>> {
        let Some(source) = &self.source else {
            return self
                .references
                .as_ref()
                .map(|refs| {
                    serde_json::to_vec(refs)
                        .map(|bytes| Sha256::digest(bytes).into())
                        .map_err(io::Error::other)
                })
                .transpose();
        };
        let mut hash = Sha256::new();
        hash.update(
            serde_json::to_vec(&(source, &self.resume, &self.references))
                .map_err(io::Error::other)?,
        );
        for apply in self.records[source.start..]
            .iter()
            .filter(|a| a.state == ApplyRecordState::Committed)
        {
            hash.update(
                serde_json::to_vec(&(
                    apply.planned_paths_wire(),
                    &apply.changes,
                    apply.remaining_changes,
                ))
                .map_err(io::Error::other)?,
            );
        }
        Ok(Some(hash.finalize().into()))
    }

    fn has_pending(&self) -> bool {
        self.records
            .iter()
            .any(|r| r.state != ApplyRecordState::Committed)
    }

    fn check_source(&self, set: &ChangeSet, record: &OverlayRecord) -> Result<(), OverlayError> {
        if self.resume.is_some() {
            return Err(OverlayError::InvalidState(
                "interrupted workspace resume".into(),
            ));
        }
        if let Some(source) = &self.source {
            if source.id != set.id {
                return Err(OverlayError::InvalidState(
                    "workspace generation changed".into(),
                ));
            }
            if source.journal != changeset::identity(&record.stage_dir.join("preimages"))? {
                return Err(OverlayError::InvalidState(
                    "workspace journal changed".into(),
                ));
            }
            if source.upper != changeset::identity(record.upper.path())? {
                return Err(OverlayError::InvalidState("workspace upper changed".into()));
            }
        }
        Ok(())
    }

    fn active_record<'a>(
        records: &'a mut [ApplyRecord],
        id: &str,
        phase: ApplyRecordState,
    ) -> Result<&'a mut ApplyRecord, OverlayError> {
        records
            .last_mut()
            .filter(|r| r.apply_id == id && r.state == phase)
            .ok_or_else(|| OverlayError::InvalidState("invalid apply phase transition".into()))
    }

    fn persist(&mut self, overlay: &OverlayRecord) -> Result<(), OverlayError> {
        self.persist_in(&overlay.stage_dir)
    }

    fn persist_in(&mut self, directory: &Path) -> Result<(), OverlayError> {
        self.projection_digest = self.projection_digest()?;
        let path = apply_ledger_path(directory);
        let body = serde_json::to_vec_pretty(self)
            .map_err(|error| OverlayError::Persist(format!("serialize apply ledger: {error}")))?;
        Persistence::atomic_write(&path, &body, 0o600)
            .map_err(|error| OverlayError::Persist(format!("{}: {error:#}", path.display())))
    }
}

#[cfg(test)]
fn append_apply_record(
    overlay: &OverlayRecord,
    apply_record: ApplyRecord,
) -> Result<(), OverlayError> {
    append_apply_record_scoped(overlay, apply_record, None)
}

fn append_apply_record_scoped(
    overlay: &OverlayRecord,
    apply_record: ApplyRecord,
    boundary: Option<&ProjectApplyBoundary>,
) -> Result<(), OverlayError> {
    let mut ledger = load_apply_ledger(&overlay.stage_dir)?;
    if ledger
        .records
        .iter()
        .any(|r| r.state != ApplyRecordState::Committed || r.apply_id == apply_record.apply_id)
    {
        return Err(OverlayError::InvalidState(
            "previous apply pending or duplicate apply id".into(),
        ));
    }
    let set = ChangeSet::require(overlay)?;
    ledger.check_source(&set, overlay)?;
    if ledger.source.is_none() {
        ledger.source = Some(WorkspaceSource {
            id: set.id.clone(),
            directories: BTreeMap::new(),
            journal: changeset::identity(&overlay.stage_dir.join("preimages"))?,
            start: ledger.records.len(),
            upper: changeset::identity(overlay.upper.path())?,
        });
        ledger.resume = None;
    }
    ledger.pending = Some(PendingApply::capture(
        overlay,
        &apply_record,
        boundary,
        set.id,
        vec![],
    )?);
    if let Some(boundary) = boundary {
        ledger
            .project_boundaries
            .insert(apply_record.apply_id.clone(), boundary.clone());
    }
    ledger.schema_version = if ledger.project_boundaries.is_empty() {
        APPLY_LEDGER_SCHEMA_VERSION
    } else {
        PROJECT_APPLY_SCHEMA_VERSION
    };
    let mut apply_record = apply_record;
    ledger.reference_baseline(overlay, &mut apply_record)?;
    ledger.records.push(apply_record);
    ledger.persist(overlay)
}

fn mark_apply_committed(
    overlay: &OverlayRecord,
    apply_id: &str,
    remaining: &[ChangeEntry],
) -> Result<(), OverlayError> {
    let mut ledger = load_apply_ledger(&overlay.stage_dir)?;
    let record = ApplyLedger::active_record(
        &mut ledger.records,
        apply_id,
        ApplyRecordState::TargetApplied,
    )?;
    #[cfg(test)]
    crash_process::interrupt("before-commit");
    record.state = ApplyRecordState::Committed;
    record.remaining_changes = remaining.len();
    Batch {
        record: overlay,
        id: apply_id,
    }
    .cleanup(&record.planned_paths)?;
    let pending = ledger
        .pending
        .take()
        .ok_or_else(|| OverlayError::InvalidState("missing apply recovery evidence".into()))?;
    let source = ledger
        .source
        .as_mut()
        .ok_or_else(|| OverlayError::InvalidState("missing workspace identity".into()))?;
    for entry in pending.directories {
        if !matches!(entry.state, PathFingerprint::Directory { .. }) {
            return Err(OverlayError::InvalidState(
                "invalid directory baseline".into(),
            ));
        }
        source
            .directories
            .insert(path_digest(&entry.relative_path()), entry.state);
    }
    ledger.persist(overlay)?;
    // Only a committed partial write has decisions useful for degraded review.
    if !remaining.is_empty()
        && let Some(source) = &ledger.source
    {
        let hint = ReviewHint {
            generation: source.id.clone(),
            accepted: ledger
                .records
                .iter()
                .skip(source.start)
                .filter(|r| r.state == ApplyRecordState::Committed)
                .flat_map(|r| &r.planned_paths)
                .map(|path| path_digest(path))
                .collect(),
        };
        if let Ok(bytes) = serde_json::to_vec(&hint) {
            let _ = Persistence::atomic_write(
                &overlay.stage_dir.join("review-hint.json"),
                &bytes,
                0o600,
            );
        }
    }
    Ok(())
}

fn mark_apply_target_applied(
    overlay: &OverlayRecord,
    apply_id: &str,
    directories: Vec<PathPreimage>,
) -> Result<(), OverlayError> {
    let mut ledger = load_apply_ledger(&overlay.stage_dir)?;
    let record =
        ApplyLedger::active_record(&mut ledger.records, apply_id, ApplyRecordState::Prepared)?;
    record.state = ApplyRecordState::TargetApplied;
    let mut evidence;
    let record = if let Some(refs) = &ledger.references {
        evidence = record.clone();
        refs.restore(&overlay.stage_dir, std::slice::from_mut(&mut evidence))?;
        &evidence
    } else {
        record
    };
    let id = ChangeSet::require(overlay)?.id;
    let pending = PendingApply::capture(
        overlay,
        record,
        ledger.project_boundaries.get(apply_id),
        id,
        directories,
    )?;
    if !ledger
        .pending
        .as_ref()
        .is_some_and(|old| old.same_backing(&pending))
    {
        return Err(OverlayError::InvalidState(
            "apply backing changed during publication".into(),
        ));
    }
    ledger.pending = Some(pending);
    ledger.persist(overlay)
}

pub fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub fn remove_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => {
            remove_path(path)?;
            fs::create_dir(path)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir_all(path),
        Err(error) => Err(error),
    }
}

fn is_copy_up_directory(entry: &fs::DirEntry) -> io::Result<bool> {
    Ok(entry
        .file_name()
        .as_bytes()
        .starts_with(crate::core::TEMP_PREFIX.as_bytes())
        && entry.file_type()?.is_dir())
}

fn whiteout_target(name: &OsStr) -> Option<&OsStr> {
    let bytes = name.as_bytes();
    bytes
        .strip_prefix(WHITEOUT_PREFIX.as_bytes())
        .filter(|stripped| !stripped.is_empty())
        .map(OsStr::from_bytes)
}

#[cfg(test)]
fn apply_directory(
    source: &Path,
    destination: &Path,
    hard_links: &mut HashMap<(u64, u64), PathBuf>,
    preserve_metadata: bool,
) -> Result<(), OverlayError> {
    ensure_directory(destination)?;
    let opaque = crate::is_opaque_directory(source);
    if opaque {
        for entry in fs::read_dir(destination)? {
            remove_path(&entry?.path())?;
        }
    }

    let entries = fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
    // Whiteouts are processed first, independent of host readdir order.
    for entry in &entries {
        let name = entry.file_name();
        if name == OPAQUE_WHITEOUT
            || name == crate::ROOT_METADATA_NAME
            || is_copy_up_directory(entry)?
        {
            continue;
        }
        if let Some(victim) = whiteout_target(&name) {
            remove_path(&destination.join(victim))?;
        }
    }
    for entry in entries {
        let name = entry.file_name();
        if name.as_bytes().starts_with(WHITEOUT_PREFIX.as_bytes()) {
            continue;
        }
        copy_upper_entry(&entry.path(), &destination.join(name), hard_links)?;
    }
    if preserve_metadata {
        copy_host_metadata(source, destination)?;
    }
    Ok(())
}

#[cfg(test)]
fn copy_upper_entry(
    source: &Path,
    destination: &Path,
    hard_links: &mut HashMap<(u64, u64), PathBuf>,
) -> Result<(), OverlayError> {
    if fs::symlink_metadata(source)?.is_dir() {
        ensure_directory(destination)?;
        return apply_directory(source, destination, hard_links, true);
    }
    copy_upper_entry_checked(
        Publication::Immediate("private"),
        &open_nofollow_directory(apply_parent(destination)?)?,
        source,
        destination,
        hard_links,
        &mut || Ok(()),
    )
}

fn copy_upper_entry_checked(
    publication: Publication<'_>,
    directory: &File,
    source: &Path,
    destination: &Path,
    hard_links: &mut HashMap<(u64, u64), PathBuf>,
    verify_target: &mut dyn FnMut() -> Result<(), OverlayError>,
) -> Result<(), OverlayError> {
    let metadata = fs::symlink_metadata(source)?;
    let kind = metadata.file_type();
    if kind.is_dir() {
        return Err(OverlayError::InvalidState(
            "directory in leaf publication".into(),
        ));
    }
    let parent = apply_parent(destination)?;
    // A reserved-looking host name is not proof of ownership. Exclusively
    // create a private namespace; retries never delete a pre-existing object.
    let temporary_dir = parent.join(format!(".pvisor-apply-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&temporary_dir)?;
    let temporary_owner = open_nofollow_directory(&temporary_dir)?;
    let temporary = temporary_dir.join("entry");
    let identity = (metadata.dev(), metadata.ino());
    let result = (|| {
        if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(source)?, &temporary)?;
        } else if kind.is_file() {
            if metadata.nlink() > 1 {
                if let Some(existing) = hard_links.get(&identity) {
                    fs::hard_link(existing, &temporary)?;
                } else {
                    fs::copy(source, &temporary)?;
                }
            } else {
                fs::copy(source, &temporary)?;
            }
        } else {
            let path = c_path(&temporary)?;
            // SAFETY: path is NUL terminated and points to valid storage for this call.
            let rc = unsafe {
                libc::mknod(
                    path.as_ptr(),
                    metadata.mode() as libc::mode_t,
                    metadata.rdev() as libc::dev_t,
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error().into());
            }
        }
        if !kind.is_file() || !hard_links.contains_key(&identity) {
            copy_host_metadata(source, &temporary)?;
        } else if published_fingerprint(source, Path::new(""))?
            != fingerprint_at(&temporary, Path::new(""))?
        {
            return Err(OverlayError::Apply(
                "target changed after staging at hardlink source".into(),
            ));
        }
        if kind.is_file() {
            File::open(&temporary)?.sync_all()?;
        }
        publication.leaf(
            directory,
            destination,
            Some((&temporary_owner, &temporary)),
            verify_target,
        )?;
        directory.sync_all()?;
        if kind.is_file() && metadata.nlink() > 1 {
            hard_links.insert(identity, destination.to_path_buf());
        }
        Ok::<_, OverlayError>(())
    })();
    let _ = fs::remove_file(&temporary);
    let _ = fs::remove_dir(&temporary_dir);
    result
}

fn snapshot_directory_raw(
    source: &Path,
    destination: &Path,
    hard_links: &mut HashMap<(u64, u64), PathBuf>,
) -> Result<(), OverlayError> {
    ensure_directory(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        snapshot_entry_raw(
            &entry.path(),
            &destination.join(entry.file_name()),
            hard_links,
        )?;
    }
    copy_snapshot_metadata(source, destination)?;
    File::open(destination)?.sync_all()?;
    Ok(())
}

fn snapshot_entry_raw(
    source: &Path,
    destination: &Path,
    hard_links: &mut HashMap<(u64, u64), PathBuf>,
) -> Result<(), OverlayError> {
    let metadata = fs::symlink_metadata(source)?;
    let kind = metadata.file_type();
    if kind.is_dir() {
        return snapshot_directory_raw(source, destination, hard_links);
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    remove_path(destination)?;
    if kind.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(source)?, destination)?;
    } else if kind.is_file() {
        let identity = (metadata.dev(), metadata.ino());
        if metadata.nlink() > 1
            && let Some(existing) = hard_links.get(&identity)
        {
            fs::hard_link(existing, destination)?;
            return Ok(());
        }
        fs::copy(source, destination)?;
        if metadata.nlink() > 1 {
            hard_links.insert(identity, destination.to_path_buf());
        }
    } else {
        let path = c_path(destination)?;
        // SAFETY: the C path and metadata remain valid for this call.
        let rc = unsafe {
            libc::mknod(
                path.as_ptr(),
                metadata.mode() as libc::mode_t,
                metadata.rdev() as libc::dev_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    copy_snapshot_metadata(source, destination)?;
    if kind.is_file() {
        crate::sys::order_before_publish(&File::open(destination)?)?;
    }
    Ok(())
}

/// Copy physical identity and raw control attributes for reopening an upper.
/// Unlike target publication, this does not interpret logical identity controls.
pub fn copy_snapshot_metadata(source: &Path, destination: &Path) -> io::Result<()> {
    copy_metadata(source, destination, MetadataCopy::RawSnapshot)?;
    let source_c = c_path(source)?;
    let destination_c = c_path(destination)?;
    for name in OPAQUE_XATTRS {
        let name = CString::new(name).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        if let Ok(value) = get_host_xattr(&source_c, &name)
            && let Err(error) = set_host_xattr(&destination_c, &name, &value)
            && !matches!(
                error.raw_os_error(),
                Some(libc::EPERM) | Some(libc::EACCES) | Some(libc::ENOTSUP)
            )
        {
            return Err(error);
        }
    }
    Ok(())
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

/// Publish logical mode and ordinary xattrs, never private controls. A non-root
/// caller publishing its own backing object with a different guest UID uses
/// its effective UID and GID. Otherwise request the logical owner and group.
/// Logical identity errors are returned before any destination metadata mutation.
/// Native symlink/special-file and unprivileged ownership limitations still apply.
pub fn copy_host_metadata(source: &Path, destination: &Path) -> io::Result<()> {
    copy_metadata(source, destination, MetadataCopy::LogicalTarget)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MetadataCopy {
    LogicalTarget,
    RawSnapshot,
}

// A guest can own a caller-backed file as root. Apply and recovery must
// predict the same host owner without learning it from a mutable target.
fn map_guest_owner(source: &Path, uid: &mut u32, gid: &mut u32) -> io::Result<()> {
    // SAFETY: reading effective process credentials has no preconditions.
    let caller = unsafe { libc::geteuid() };
    if caller != 0 && *uid != caller && fs::symlink_metadata(source)?.uid() == caller {
        *uid = caller;
        // SAFETY: getegid has no preconditions.
        *gid = unsafe { libc::getegid() };
    }
    Ok(())
}

/// Advisory only: compare a staged leaf with its current destination using
/// publication ownership, content, mode and xattrs. Never authorizes a write.
/// Tree operations and linked files require a wider comparison and stay pending.
pub fn proposal_satisfied(record: &OverlayRecord, change: &ChangeEntry) -> io::Result<bool> {
    let path = change.relative_path();
    if record.state != OverlayState::Staged
        || path.as_os_str().is_empty()
        || !path.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return Ok(false);
    }
    let target = crate::core::layer_metadata(&record.target, &path)?;
    if change.kind == ChangeKind::Deleted {
        return Ok(target.is_none()
            && matches!(
                change.old_type,
                Some(ChangeEntryType::File | ChangeEntryType::Symlink)
            ));
    }
    if !matches!(change.kind, ChangeKind::Added | ChangeKind::Modified) {
        return Ok(false);
    }
    let (Some((_, dst)), Some((_, src))) = (
        target,
        crate::core::layer_metadata(record.upper.path(), &path)?,
    ) else {
        return Ok(false);
    };
    if src.nlink() != 1
        || dst.nlink() != 1
        || src.len() != dst.len()
        || src.file_type() != dst.file_type()
        || !(src.is_file() || src.is_symlink())
    {
        return Ok(false);
    }
    let desired = published_fingerprint(record.upper.path(), &path)?;
    Ok(!matches!(desired, PathFingerprint::Absent)
        && desired == fingerprint_at(&record.target, &path)?)
}

fn published_fingerprint(root: &Path, path: &Path) -> io::Result<PathFingerprint> {
    let mut desired = fingerprint_at(root, path)?;
    match &mut desired {
        PathFingerprint::Absent => {}
        PathFingerprint::File { uid, gid, .. }
        | PathFingerprint::Directory { uid, gid, .. }
        | PathFingerprint::Symlink { uid, gid, .. }
        | PathFingerprint::Other { uid, gid, .. } => {
            let source = if path.as_os_str().is_empty() {
                root.to_owned()
            } else {
                root.join(path)
            };
            map_guest_owner(&source, uid, gid)?;
        }
    }
    Ok(desired)
}

fn copy_metadata(source: &Path, destination: &Path, copy: MetadataCopy) -> io::Result<()> {
    copy_metadata_with_mode(source, destination, copy, None)
}

fn copy_metadata_with_mode(
    source: &Path,
    destination: &Path,
    copy: MetadataCopy,
    mode: Option<u32>,
) -> io::Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    let identity = match copy {
        MetadataCopy::LogicalTarget => {
            let mut identity = crate::logical_identity(source, &metadata)?;
            map_guest_owner(source, &mut identity.uid, &mut identity.gid)?;
            identity
        }
        MetadataCopy::RawSnapshot => crate::backend::UnixIdentity {
            uid: metadata.uid(),
            gid: metadata.gid(),
            mode: metadata.mode(),
        },
    };
    let nofollow = metadata.file_type().is_symlink();
    let source = c_path(source)?;
    let destination_c = c_path(destination)?;

    // Preserve ownership where permitted. An unprivileged apply still preserves
    // all metadata it is allowed to own instead of failing the whole transaction.
    let flags = if nofollow {
        libc::AT_SYMLINK_NOFOLLOW
    } else {
        0
    };
    // SAFETY: both C strings and syscall arguments remain valid for each call.
    let chown_rc = unsafe {
        libc::fchownat(
            libc::AT_FDCWD,
            destination_c.as_ptr(),
            identity.uid,
            identity.gid,
            flags,
        )
    };
    if chown_rc != 0 {
        let error = io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES)) {
            return Err(error);
        }
    }
    if !nofollow {
        fs::set_permissions(
            destination,
            fs::Permissions::from_mode(mode.unwrap_or(identity.mode) & 0o7777),
        )?;
    }
    copy_host_xattrs(&source, &destination_c, copy)?;

    let times = [
        libc::timespec {
            tv_sec: metadata.atime(),
            tv_nsec: metadata.atime_nsec(),
        },
        libc::timespec {
            tv_sec: metadata.mtime(),
            tv_nsec: metadata.mtime_nsec(),
        },
    ];
    // SAFETY: destination and times are valid for the duration of the call.
    let rc = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            destination_c.as_ptr(),
            times.as_ptr(),
            flags,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        let error = io::Error::last_os_error();
        if nofollow
            && matches!(
                error.raw_os_error(),
                Some(libc::ENOTSUP) | Some(libc::EPERM)
            )
        {
            Ok(())
        } else {
            Err(error)
        }
    }
}

fn copy_host_xattrs(source: &CString, destination: &CString, copy: MetadataCopy) -> io::Result<()> {
    let names = list_host_xattrs(source)?;
    let destination_names = list_host_xattrs(destination)?;
    for name in destination_names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let private_control = crate::is_private_metadata_xattr(std::ffi::OsStr::from_bytes(name));
        if (copy == MetadataCopy::LogicalTarget && private_control)
            || OPAQUE_XATTRS.iter().any(|marker| marker.as_bytes() == name)
            || !names
                .split(|byte| *byte == 0)
                .any(|source_name| source_name == name)
        {
            let name =
                CString::new(name).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
            if let Err(error) = remove_host_xattr(destination, &name)
                && ((copy == MetadataCopy::LogicalTarget && private_control)
                    || !matches!(
                        error.raw_os_error(),
                        Some(libc::EPERM) | Some(libc::EACCES) | Some(libc::ENOTSUP)
                    ))
            {
                return Err(error);
            }
        }
    }
    for name in names.split(|byte| *byte == 0).filter(|name| {
        !name.is_empty()
            && (copy == MetadataCopy::RawSnapshot
                || !crate::is_private_metadata_xattr(std::ffi::OsStr::from_bytes(name)))
            && !OPAQUE_XATTRS
                .iter()
                .any(|marker| marker.as_bytes() == *name)
    }) {
        let name = CString::new(name).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        let value = get_host_xattr(source, &name)?;
        if let Err(error) = set_host_xattr(destination, &name, &value)
            && (crate::is_private_metadata_xattr(std::ffi::OsStr::from_bytes(name.as_bytes()))
                || !matches!(
                    error.raw_os_error(),
                    Some(libc::EPERM) | Some(libc::EACCES) | Some(libc::ENOTSUP)
                ))
        {
            return Err(error);
        }
    }
    Ok(())
}

fn clear_opaque_xattrs(path: &Path) -> Result<(), OverlayError> {
    let path = c_path(path)?;
    for name in OPAQUE_XATTRS {
        let name = CString::new(name).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        if get_host_xattr(&path, &name).is_ok_and(|value| value == b"y") {
            remove_host_xattr(&path, &name)?;
        }
    }
    Ok(())
}

fn remove_host_xattr(path: &CString, name: &CString) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    // SAFETY: both strings are NUL terminated and valid for this call.
    let rc = unsafe { libc::removexattr(path.as_ptr(), name.as_ptr(), libc::XATTR_NOFOLLOW) };
    #[cfg(not(target_os = "macos"))]
    // SAFETY: both strings are NUL terminated and valid for this call.
    let rc = unsafe { libc::lremovexattr(path.as_ptr(), name.as_ptr()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn list_host_xattrs(path: &CString) -> io::Result<Vec<u8>> {
    #[cfg(target_os = "macos")]
    let list = |buffer: *mut libc::c_char, size| unsafe {
        libc::listxattr(path.as_ptr(), buffer, size, libc::XATTR_NOFOLLOW)
    };
    #[cfg(not(target_os = "macos"))]
    let list =
        |buffer: *mut libc::c_char, size| unsafe { libc::llistxattr(path.as_ptr(), buffer, size) };
    let needed = list(std::ptr::null_mut(), 0);
    if needed < 0 {
        let error = io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(libc::ENOTSUP)) {
            return Ok(Vec::new());
        }
        return Err(error);
    }
    let mut names = vec![0; needed as usize];
    if !names.is_empty() {
        let actual = list(names.as_mut_ptr().cast(), names.len());
        if actual < 0 {
            return Err(io::Error::last_os_error());
        }
        names.truncate(actual as usize);
    }
    Ok(names)
}

fn get_host_xattr(path: &CString, name: &CString) -> io::Result<Vec<u8>> {
    #[cfg(target_os = "macos")]
    let get = |buffer: *mut libc::c_void, size| unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            buffer,
            size,
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    #[cfg(not(target_os = "macos"))]
    let get = |buffer: *mut libc::c_void, size| unsafe {
        libc::lgetxattr(path.as_ptr(), name.as_ptr(), buffer, size)
    };
    let needed = get(std::ptr::null_mut(), 0);
    if needed < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut value = vec![0; needed as usize];
    if !value.is_empty() {
        let actual = get(value.as_mut_ptr().cast(), value.len());
        if actual < 0 {
            return Err(io::Error::last_os_error());
        }
        value.truncate(actual as usize);
    }
    Ok(value)
}

fn set_host_xattr(path: &CString, name: &CString, value: &[u8]) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let rc = unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    #[cfg(not(target_os = "macos"))]
    let rc = unsafe {
        libc::lsetxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn walk_upper(
    root: &Path,
    dir: &Path,
    visit: &mut dyn FnMut(PathBuf, bool) -> Result<(), OverlayError>,
) -> Result<(), OverlayError> {
    walk_upper_metadata(root, dir, &mut |relative, whiteout, _metadata| {
        visit(relative, whiteout)
    })
}

fn walk_upper_metadata(
    root: &Path,
    dir: &Path,
    visit: &mut dyn FnMut(PathBuf, bool, fs::Metadata) -> Result<(), OverlayError>,
) -> Result<(), OverlayError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        // Interrupted copy-up artifacts are neither changes nor deletion markers.
        if is_copy_up_directory(&entry)? {
            continue;
        }
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|e| OverlayError::Apply(e.to_string()))?
            .to_path_buf();
        let is_wh = path
            .file_name()
            .is_some_and(|name| name.as_bytes().starts_with(WHITEOUT_PREFIX.as_bytes()));
        let metadata = fs::symlink_metadata(&path)?;
        let recurse = metadata.is_dir() && !is_wh;
        visit(rel, is_wh, metadata)?;
        if recurse {
            walk_upper_metadata(root, &path, visit)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[rstest::rstest]
    #[case::same("source")]
    #[case::ancestor(".")]
    #[case::descendant("source/new/subdir")]
    #[case::alias("alias")]
    #[case::alias_child("alias/missing")]
    fn raw_restore_rejects_overlap_before_mutation(#[case] destination: &str) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("marker"), b"original").unwrap();
        std::os::unix::fs::symlink(&source, root.join("alias")).unwrap();
        let err = restore_overlay_upper(&source, &root.join(destination)).unwrap_err();
        assert!(matches!(err, OverlayError::InvalidConfig(_)));
        assert_eq!(fs::read(source.join("marker")).unwrap(), b"original");
        assert_eq!(fs::read_dir(&source).unwrap().count(), 1);
        assert!(root.join("alias").is_symlink());
    }

    #[rstest::rstest]
    #[case::empty("")]
    #[case::root("/")]
    #[case::current(".")]
    #[case::parent("..")]
    #[case::implicit_parent("backup")]
    fn backup_paths_require_a_name_and_explicit_parent(#[case] path: &str) {
        assert!(matches!(
            backup_parts(Path::new(path)),
            Err(OverlayError::Apply(_))
        ));
    }

    #[rstest::rstest]
    #[case::explicit_current(b"./backup", b".", b"backup")]
    #[case::relative(b"parent/backup", b"parent", b"backup")]
    #[case::absolute(b"/tmp/backup", b"/tmp", b"backup")]
    #[case::raw_name(b"./\xff-backup", b".", b"\xff-backup")]
    fn checked_backup_parts_preserve_path_bytes(
        #[case] path: &[u8],
        #[case] parent: &[u8],
        #[case] name: &[u8],
    ) {
        let (actual_parent, actual_name) =
            backup_parts(Path::new(OsStr::from_bytes(path))).unwrap();
        assert_eq!(actual_parent.as_os_str().as_bytes(), parent);
        assert_eq!(actual_name.as_bytes(), name);
    }

    #[rstest::rstest]
    fn nameless_backup_paths_fail_before_initialization_or_receipt_access() {
        let tmp = tempdir().unwrap();
        let child = tmp.path().join("child");
        fs::create_dir(&child).unwrap();
        fs::write(tmp.path().join("keep"), b"retained").unwrap();
        let path = child.join("..");
        let initialized = std::cell::Cell::new(false);
        assert!(
            publish_backup_dir(&path, |_| {
                initialized.set(true);
                Ok(())
            })
            .is_err()
        );
        assert!(!initialized.get());
        assert!(open_backup_dir(&path).is_err());
        assert!(!tmp.path().join(".pvisor-owner").exists());
        assert_eq!(fs::read(tmp.path().join("keep")).unwrap(), b"retained");
        assert_eq!(fs::read_dir(&child).unwrap().count(), 0);
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
    }

    #[rstest::rstest]
    #[case::ascii("backup")]
    #[case::unicode("备份-é")]
    fn backup_receipts_reject_invalid_state_without_adopting_or_deleting_data(
        #[case] name: &str,
        #[values("missing", "mismatch", "directory")] fault: &str,
    ) {
        let tmp = tempdir().unwrap();
        let backup = tmp.path().join(name);
        let directory = open_backup_dir(&backup).unwrap();
        let inode = directory.metadata().unwrap().ino();
        let receipt = backup.join(".pvisor-owner");
        assert_eq!(fs::read(&receipt).unwrap(), name.as_bytes());
        fs::write(backup.join("keep"), b"retained").unwrap();
        drop(directory);
        match fault {
            "missing" => fs::remove_file(&receipt).unwrap(),
            "mismatch" => fs::write(&receipt, vec![b'x'; name.len()]).unwrap(),
            "directory" => {
                fs::remove_file(&receipt).unwrap();
                fs::create_dir(&receipt).unwrap();
            }
            _ => unreachable!(),
        }
        let error = open_backup_dir(&backup).unwrap_err();
        match fault {
            "missing" => assert!(
                matches!(error, OverlayError::Io(ref error) if error.kind() == io::ErrorKind::NotFound)
            ),
            "mismatch" => assert!(error.to_string().contains("receipt mismatch")),
            "directory" => assert!(error.to_string().contains("unowned apply backup")),
            _ => unreachable!(),
        }
        assert_eq!(fs::symlink_metadata(&backup).unwrap().ino(), inode);
        assert_eq!(fs::read(backup.join("keep")).unwrap(), b"retained");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
        match fault {
            "missing" => assert!(!receipt.exists()),
            "mismatch" => assert_eq!(fs::read(&receipt).unwrap(), vec![b'x'; name.len()]),
            "directory" => {
                assert!(receipt.is_dir());
                fs::remove_dir(&receipt).unwrap();
            }
            _ => unreachable!(),
        }
        fs::write(&receipt, name.as_bytes()).unwrap();
        let reopened = open_backup_dir(&backup).unwrap();
        assert_eq!(reopened.metadata().unwrap().ino(), inode);
        assert_eq!(fs::read(&receipt).unwrap(), name.as_bytes());
        assert_eq!(fs::read(backup.join("keep")).unwrap(), b"retained");
    }

    #[rstest::rstest]
    #[case::existing(b"target")]
    #[case::missing(b"nested/missing")]
    #[case::raw_bytes(b"\xff-target")]
    #[case::nul_byte(b"target\0suffix")]
    fn target_lock_names_are_bounded_ascii_and_retain_ownership_until_drop(#[case] name: &[u8]) {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join(OsStr::from_bytes(name));
        if name == b"target" {
            fs::create_dir(&target).unwrap();
        }
        let locks = tmp.path().join("locks");
        let owner = TargetApplyLock::acquire_in(&target, &locks).unwrap();
        let entries = fs::read_dir(&locks)
            .unwrap()
            .collect::<io::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(entries.len(), 1);
        let name = entries[0].file_name();
        let bytes = name.as_bytes();
        assert_eq!(bytes.len(), 69);
        assert_eq!(&bytes[64..], b".lock");
        assert!(
            bytes[..64]
                .iter()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
        );
        let contender = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(entries[0].path())
            .unwrap();
        assert_eq!(
            fs2::FileExt::try_lock_exclusive(&contender)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        drop(owner);
        fs2::FileExt::try_lock_exclusive(&contender).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[rstest::rstest]
    fn scoped_fingerprints_preserve_root_leaf_absence_and_no_follow_semantics() {
        let tmp = tempdir().unwrap();
        let (record, _, boundary) = project_fixture(tmp.path());
        std::os::unix::fs::symlink("../outside", boundary.target.join("link")).unwrap();
        let target = ProjectTarget::open(&record, &boundary).unwrap();
        for relative in ["", "a", "missing", "missing/leaf", "link"] {
            assert_eq!(
                target
                    .fingerprint(&Path::new("project").join(relative))
                    .unwrap(),
                fingerprint_at(&boundary.target, Path::new(relative)).unwrap()
            );
        }
        for path in [
            "",
            "../project/a",
            "project/../outside",
            "outside",
            "/project/a",
        ] {
            assert!(target.fingerprint(Path::new(path)).is_err());
        }
        assert_eq!(fs::read(record.target.join("project/a")).unwrap(), b"old");
        assert_eq!(fs::read(record.target.join("outside")).unwrap(), b"old");
        assert_eq!(
            fs::read(record.upper.path().join("project/a")).unwrap(),
            b"new"
        );
    }

    // All scoped tests use a temporary root mimic, bypassing only the public
    // target='/' admission check. No test applies to the actual host root.
    #[cfg(target_os = "linux")]
    fn project_fixture(root: &Path) -> (OverlayRecord, Vec<PathBuf>, ProjectApplyBoundary) {
        let target = root.join("target");
        let upper = root.join("upper");
        fs::create_dir_all(target.join("project")).unwrap();
        for name in ["project/a", "project/b", "outside"] {
            fs::write(target.join(name), b"old").unwrap();
        }
        let record = late_conflict_record(&target, &upper);
        let lowers = vec![target.clone()];
        crate::stage::begin(
            &record.stage_dir.join("preimages"),
            pvisor_core::overlay::StageDurability::Strict,
        )
        .unwrap();
        let core = OverlayCore::new_with_exclusions_and_preimages(
            lowers.clone(),
            upper.clone(),
            Some(record.upper.work_dir.clone()),
            vec![],
            Some(record.stage_dir.join("preimages")),
        )
        .unwrap();
        for name in ["project/a", "project/b", "outside"] {
            fs::write(core.copy_up(Path::new(name)).unwrap(), b"new").unwrap();
        }
        core.create_dir(Path::new("project/new"), 0o755).unwrap();
        let mut file = core
            .create_file(Path::new("project/new/file"), 0o644, libc::O_WRONLY)
            .unwrap();
        io::Write::write_all(&mut file, b"created").unwrap();
        drop(file);
        drop(core);
        crate::stage::seal(&upper, &record.stage_dir.join("preimages")).unwrap();
        let identity = fs::metadata(target.join("project")).unwrap();
        let boundary = ProjectApplyBoundary {
            target: target.join("project"),
            overlay_prefix: "project".into(),
            device: identity.dev(),
            inode: identity.ino(),
        };
        (record, lowers, boundary)
    }

    #[cfg(target_os = "linux")]
    fn nested_project_fixture_with_backing(
        root: &Path,
        private: bool,
    ) -> (OverlayRecord, Vec<PathBuf>, ProjectApplyBoundary) {
        let target = root.join("target");
        let upper = root.join("upper");
        fs::create_dir_all(target.join("project/nested")).unwrap();
        fs::write(target.join("project/nested/file"), b"old").unwrap();
        let record = late_conflict_record(&target, &upper);
        let lowers = vec![target.clone()];
        crate::stage::begin(
            &record.stage_dir.join("preimages"),
            pvisor_core::overlay::StageDurability::Strict,
        )
        .unwrap();
        let layout = crate::OverlayLayout::new(lowers.clone(), target.clone()).unwrap();
        let layout = if private {
            layout.with_private_backing()
        } else {
            layout
        };
        let core = OverlayCore::new_for_layout(
            layout,
            upper.clone(),
            Some(record.upper.work_dir.clone()),
            vec![],
            Some(record.stage_dir.join("preimages")),
        )
        .unwrap();
        fs::write(
            core.copy_up(Path::new("project/nested/file")).unwrap(),
            b"new",
        )
        .unwrap();
        drop(core);
        crate::stage::seal(&upper, &record.stage_dir.join("preimages")).unwrap();
        let identity = fs::metadata(target.join("project")).unwrap();
        let boundary = ProjectApplyBoundary {
            target: target.join("project"),
            overlay_prefix: "project".into(),
            device: identity.dev(),
            inode: identity.ino(),
        };
        (record, lowers, boundary)
    }

    #[cfg(target_os = "linux")]
    fn nested_project_fixture(root: &Path) -> (OverlayRecord, Vec<PathBuf>, ProjectApplyBoundary) {
        nested_project_fixture_with_backing(root, true)
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_nested_copyup_timestamps_are_not_candidates_and_all_completes() {
        for private in [false, true] {
            let tmp = tempdir().unwrap();
            let (mut record, lowers, boundary) =
                nested_project_fixture_with_backing(tmp.path(), private);
            let nested = record.upper.path().join("project/nested");
            File::open(&nested)
                .unwrap()
                .set_times(
                    fs::FileTimes::new()
                        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(123)),
                )
                .unwrap();
            let all = ApplySelection::default();
            let before = tree_observation(tmp.path());
            let preview = preview_project_apply(&record, &lowers, &all, &boundary).unwrap();
            assert_eq!(tree_observation(tmp.path()), before);
            assert_eq!(preview.candidates.len(), 1);
            assert_eq!(preview.selected.len(), 1);
            assert!(preview.required.is_empty());
            assert_eq!(
                preview.selected[0].relative_path(),
                Path::new("project/nested/file")
            );
            let outcome = apply_project_selected(&mut record, &lowers, &all, &boundary).unwrap();
            assert!(outcome.remaining.is_empty(), "{:?}", outcome.remaining);
            assert!(overlay_changes(&record, &lowers).unwrap().is_empty());
            assert_eq!(record.state, OverlayState::Applied);
            assert_eq!(
                fs::read(boundary.target.join("nested/file")).unwrap(),
                b"new"
            );
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_nested_real_metadata_blocks_all_and_survives_partial_child_apply() {
        for operation in ["chmod", "chown", "chgrp", "xattr", "explicit-mtime"] {
            let tmp = tempdir().unwrap();
            let (mut record, lowers, boundary) = nested_project_fixture(tmp.path());
            let nested = record.upper.path().join("project/nested");
            let identity =
                crate::logical_identity(&nested, &fs::metadata(&nested).unwrap()).unwrap();
            match operation {
                "chmod" => set_test_logical_identity(
                    &nested,
                    identity.uid,
                    identity.gid,
                    libc::S_IFDIR | 0o711,
                ),
                "chown" => set_test_logical_identity(
                    &nested,
                    identity.uid + 1,
                    identity.gid,
                    identity.mode,
                ),
                "chgrp" => set_test_logical_identity(
                    &nested,
                    identity.uid,
                    identity.gid + 1,
                    identity.mode,
                ),
                "xattr" => {
                    crate::sys::set_xattr(&nested, OsStr::new("user.intent"), b"staged", 0).unwrap()
                }
                "explicit-mtime" => {
                    crate::stage::resume(
                        &record.stage_dir.join("preimages"),
                        pvisor_core::overlay::StageDurability::Strict,
                        crate::stage::StageRecording::On,
                    )
                    .unwrap();
                    let core = OverlayCore::new_with_exclusions_and_preimages(
                        lowers.clone(),
                        record.upper.path().to_path_buf(),
                        Some(record.upper.work_dir.clone()),
                        vec![],
                        Some(record.stage_dir.join("preimages")),
                    )
                    .unwrap();
                    core.prepare_metadata_change(Path::new("project/nested"))
                        .unwrap();
                    File::open(&nested)
                        .unwrap()
                        .set_times(fs::FileTimes::new().set_modified(
                            std::time::UNIX_EPOCH + std::time::Duration::from_secs(123),
                        ))
                        .unwrap();
                }
                _ => unreachable!(),
            }
            crate::stage::seal(record.upper.path(), &record.stage_dir.join("preimages")).unwrap();
            let before = tree_observation(tmp.path());
            let all = ApplySelection::default();
            assert!(
                preview_project_apply(&record, &lowers, &all, &boundary)
                    .unwrap_err()
                    .to_string()
                    .contains("regular files and new directories only"),
                "{operation}"
            );
            assert!(apply_project_selected(&mut record, &lowers, &all, &boundary).is_err());
            assert_eq!(tree_observation(tmp.path()), before);
            assert!(!has_pending_applies(&record).unwrap());
            let parent_before =
                fingerprint_at(&record.target, Path::new("project/nested")).unwrap();
            let staged_before =
                fingerprint_at(record.upper.path(), Path::new("project/nested")).unwrap();
            let staged_mtime = fs::metadata(&nested).unwrap().modified().unwrap();
            let child = ApplySelection {
                paths: vec!["project/nested/file".into()],
                ..Default::default()
            };
            let outcome = apply_project_selected(&mut record, &lowers, &child, &boundary).unwrap();
            assert_eq!(outcome.remaining.len(), 1, "{operation}");
            assert_eq!(
                outcome.remaining[0].relative_path(),
                Path::new("project/nested")
            );
            assert!(recovery_fingerprint_matches(
                &fingerprint_at(&record.target, Path::new("project/nested")).unwrap(),
                &parent_before
            ));
            assert!(recovery_fingerprint_matches(
                &fingerprint_at(record.upper.path(), Path::new("project/nested")).unwrap(),
                &staged_before
            ));
            if operation == "explicit-mtime" {
                assert_eq!(
                    fs::metadata(&nested).unwrap().modified().unwrap(),
                    staged_mtime
                );
                let snapshot = tmp.path().join("raw-snapshot");
                snapshot_overlay_upper(&record, &snapshot).unwrap();
                assert!(
                    snapshot
                        .join("project/nested")
                        .join(crate::ROOT_METADATA_NAME)
                        .is_file()
                );
                assert_eq!(
                    fs::metadata(snapshot.join("project/nested"))
                        .unwrap()
                        .modified()
                        .unwrap(),
                    staged_mtime
                );
            }
            assert!(preview_project_apply(&record, &lowers, &all, &boundary).is_err());
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_nested_parent_conflict_is_checked_before_any_write() {
        for operation in ["mode", "xattr", "mtime", "matches-upper"] {
            let tmp = tempdir().unwrap();
            let (mut record, lowers, boundary) = nested_project_fixture(tmp.path());
            let parent = boundary.target.join("nested");
            match operation {
                "mode" => fs::set_permissions(&parent, fs::Permissions::from_mode(0o711)).unwrap(),
                "xattr" => {
                    crate::sys::set_xattr(&parent, OsStr::new("user.concurrent"), b"host", 0)
                        .unwrap()
                }
                "mtime" => {
                    File::open(&parent)
                        .unwrap()
                        .set_times(fs::FileTimes::new().set_modified(
                            std::time::UNIX_EPOCH + std::time::Duration::from_secs(123),
                        ))
                        .unwrap()
                }
                "matches-upper" => {
                    fs::set_permissions(&parent, fs::Permissions::from_mode(0o711)).unwrap();
                    let identity = fs::metadata(&parent).unwrap();
                    set_test_logical_identity(
                        &record.upper.path().join("project/nested"),
                        identity.uid(),
                        identity.gid(),
                        identity.mode(),
                    );
                    seal_fixture(&record);
                    // Comparing only to the live lower would incorrectly hide intent.
                    assert!(
                        overlay_changes(&record, &lowers)
                            .unwrap()
                            .iter()
                            .any(|change| change.relative_path() == Path::new("project/nested"))
                    );
                }
                _ => unreachable!(),
            }
            let before = tree_observation(tmp.path());
            let child = ApplySelection {
                paths: vec!["project/nested/file".into()],
                ..Default::default()
            };
            assert!(
                preview_project_apply(&record, &lowers, &child, &boundary)
                    .unwrap_err()
                    .to_string()
                    .contains("target changed")
            );
            assert!(apply_project_selected(&mut record, &lowers, &child, &boundary).is_err());
            assert_eq!(tree_observation(tmp.path()), before);
            assert!(!has_pending_applies(&record).unwrap());
        }
    }

    #[cfg(target_os = "linux")]
    fn project_private_permission_fixture(
        root: &Path,
        file_mode: u32,
    ) -> (
        OverlayRecord,
        Vec<PathBuf>,
        ProjectApplyBoundary,
        ApplySelection,
    ) {
        let (record, lowers, boundary) = project_fixture(root);
        let upper = record.upper.path();
        let owner = fs::metadata(upper).unwrap();
        crate::sys::set_xattr(upper, OsStr::new(crate::PRIVATE_BACKING_XATTR), b"1", 0).unwrap();
        set_test_logical_identity(upper, owner.uid(), owner.gid(), owner.mode());
        let directory = upper.join("project/new");
        let file = directory.join("file");
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        set_test_logical_identity(&directory, owner.uid(), owner.gid(), libc::S_IFDIR | 0o555);
        set_test_logical_identity(&file, owner.uid(), owner.gid(), libc::S_IFREG | file_mode);
        crate::sys::set_xattr(
            &directory,
            OsStr::new("user.permission-test"),
            b"directory",
            0,
        )
        .unwrap();
        crate::sys::set_xattr(&file, OsStr::new("user.permission-test"), b"file", 0).unwrap();
        crate::stage::seal(upper, &record.stage_dir.join("preimages")).unwrap();
        let selection = ApplySelection {
            paths: vec!["project/new/file".into()],
            ..Default::default()
        };
        (record, lowers, boundary, selection)
    }

    #[cfg(target_os = "linux")]
    fn project_test_intent(
        record: &OverlayRecord,
        plan: ApplyPlan,
        preimages: Vec<PathPreimage>,
    ) -> ApplyRecord {
        ApplyRecord {
            schema_version: PROJECT_APPLY_SCHEMA_VERSION,
            apply_id: "permissions-recovery".into(),
            created_at_unix_ms: 1,
            overlay_id: record.id.clone(),
            overlay_generation: record.generation,
            target: record.target.clone(),
            selection: ApplySelection {
                paths: vec!["project/new/file".into()],
                ..Default::default()
            },
            changes: plan.selected,
            planned_paths: plan.selected_paths.into_iter().collect(),
            preimages,
            state: ApplyRecordState::Prepared,
            remaining_changes: 0,
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_nonroot_private_writeonly_preflight_and_recovery_fail_before_writes() {
        // SAFETY: geteuid has no preconditions. Run this test as the real caller,
        // not via sudo or simulated root; root cannot exercise DAC failures.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tmp = tempdir().unwrap();
        let (mut record, lowers, boundary, selection) =
            project_private_permission_fixture(tmp.path(), 0o200);
        let before = tree_observation(tmp.path());
        let error = preview_project_apply(&record, &lowers, &selection, &boundary).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot safely recover permissions"),
            "{error}"
        );
        let error =
            apply_project_selected(&mut record, &lowers, &selection, &boundary).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot safely recover permissions"),
            "{error}"
        );
        assert_eq!(tree_observation(tmp.path()), before);
        assert!(!has_pending_applies(&record).unwrap());
        assert!(!boundary.target.join("new").exists());
        // An older writer may already have persisted this unsupported intent.
        // Recovery must reject it before creating even the supporting directory.
        let plan = plan_overlay_apply_in_scope(
            &record,
            &lowers,
            &selection,
            ApplyTargetKind::FilesystemRoot,
            Some(&boundary.overlay_prefix),
        )
        .unwrap();
        let preimages = prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected)
            .unwrap()
            .into_iter()
            .filter(|preimage| {
                preimage
                    .relative_path()
                    .starts_with(&boundary.overlay_prefix)
            })
            .collect();
        let apply = project_test_intent(&record, plan, preimages);
        append_apply_record_scoped(&record, apply, Some(&boundary)).unwrap();
        let before = tree_observation(tmp.path());
        assert!(
            recover_pending_applies(&mut record, &lowers)
                .unwrap_err()
                .to_string()
                .contains("cannot safely recover permissions")
        );
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_nonroot_private_readonly_directory_finalizes_after_children_and_recovers() {
        // SAFETY: geteuid has no preconditions; a root run does not test DAC.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        // Cover empty working/final directories and interruption after the
        // readonly child and final directory metadata are both durable.
        for interrupted_mode in [
            None,
            Some((0o755, false)),
            Some((0o555, false)),
            Some((0o555, true)),
        ] {
            let tmp = tempdir().unwrap();
            let (mut record, lowers, boundary, selection) =
                project_private_permission_fixture(tmp.path(), 0o444);
            let before = tree_observation(tmp.path());
            let preview = preview_project_apply(&record, &lowers, &selection, &boundary).unwrap();
            assert_eq!(
                preview.required[0].relative_path(),
                Path::new("project/new")
            );
            assert_eq!(tree_observation(tmp.path()), before);
            if let Some((mode, published)) = interrupted_mode {
                let (target, plan, preimages) =
                    prepare_project_apply(&record, &lowers, &selection, &boundary).unwrap();
                let apply = project_test_intent(&record, plan, preimages);
                append_apply_record_scoped(&record, apply.clone(), Some(&boundary)).unwrap();
                if published {
                    publish_project_apply(&record, &apply, &target, false).unwrap();
                } else {
                    let (parent, destination) = target.parent(Path::new("project/new")).unwrap();
                    fs::create_dir(&destination).unwrap();
                    copy_metadata_with_mode(
                        &record.upper.path().join("project/new"),
                        &destination,
                        MetadataCopy::LogicalTarget,
                        Some(mode | 0o700),
                    )
                    .unwrap();
                    fs::set_permissions(&destination, fs::Permissions::from_mode(mode)).unwrap();
                    Batch {
                        record: &record,
                        id: &apply.apply_id,
                    }
                    .remember_directory(
                        Path::new("project/new"),
                        &File::open(&destination).unwrap(),
                    )
                    .unwrap();
                    parent.sync_all().unwrap();
                }
                let current = target.fingerprint(Path::new("project/new")).unwrap();
                let desired =
                    fingerprint_at(record.upper.path(), Path::new("project/new")).unwrap();
                let pending = load_apply_records(&record.stage_dir).unwrap();
                assert!(
                    project_desired_matches(
                        &current,
                        &desired,
                        Path::new("project/new"),
                        &pending[0].changes
                    ),
                    "mode {mode:o}: current {current:?}, desired {desired:?}"
                );
                recover_pending_applies(&mut record, &lowers).unwrap();
            } else {
                apply_project_selected(&mut record, &lowers, &selection, &boundary).unwrap();
            }
            let directory = boundary.target.join("new");
            let file = directory.join("file");
            assert_eq!(fs::read(&file).unwrap(), b"created");
            assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
            assert_eq!(fs::metadata(&directory).unwrap().mode() & 0o7777, 0o555);
            assert_eq!(fs::metadata(&file).unwrap().mode() & 0o7777, 0o444);
            assert_eq!(
                get_host_xattr(
                    &c_path(&directory).unwrap(),
                    &CString::new("user.permission-test").unwrap()
                )
                .unwrap(),
                b"directory"
            );
            assert_eq!(
                get_host_xattr(
                    &c_path(&file).unwrap(),
                    &CString::new("user.permission-test").unwrap()
                )
                .unwrap(),
                b"file"
            );
            assert_no_private_controls(&directory);
            assert_no_private_controls(&file);
            assert!(!has_pending_applies(&record).unwrap());
            assert_eq!(fs::read(record.target.join("outside")).unwrap(), b"old");
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn tree_observation(root: &Path) -> BTreeMap<PathBuf, (u32, i64, i64, Vec<u8>)> {
        fn visit(
            root: &Path,
            path: &Path,
            result: &mut BTreeMap<PathBuf, (u32, i64, i64, Vec<u8>)>,
        ) {
            let metadata = fs::symlink_metadata(path).unwrap();
            let bytes = if metadata.is_file() {
                fs::read(path).unwrap()
            } else {
                Vec::new()
            };
            result.insert(
                path.strip_prefix(root).unwrap().to_path_buf(),
                (
                    metadata.mode(),
                    metadata.mtime(),
                    metadata.mtime_nsec(),
                    bytes,
                ),
            );
            if metadata.is_dir() {
                for entry in fs::read_dir(path).unwrap() {
                    visit(root, &entry.unwrap().path(), result);
                }
            }
        }
        let mut result = BTreeMap::new();
        visit(root, root, &mut result);
        result
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_preview_is_readonly_and_separates_requested_dependencies() {
        let tmp = tempdir().unwrap();
        let (record, lowers, boundary) = project_fixture(tmp.path());
        let selection = ApplySelection {
            paths: vec!["project/new/file".into()],
            ..Default::default()
        };
        let before = tree_observation(tmp.path());
        let preview = preview_project_apply(&record, &lowers, &selection, &boundary).unwrap();
        assert_eq!(
            preview
                .selected
                .iter()
                .map(ChangeEntry::relative_path)
                .collect::<Vec<_>>(),
            vec![PathBuf::from("project/new/file")]
        );
        assert_eq!(
            preview
                .required
                .iter()
                .map(ChangeEntry::relative_path)
                .collect::<Vec<_>>(),
            vec![PathBuf::from("project/new")]
        );
        assert!(
            preview
                .candidates
                .iter()
                .all(|change| change.relative_path().starts_with("project"))
        );
        assert_eq!(tree_observation(tmp.path()), before);
        let excluded = ApplySelection {
            excludes: vec!["project/new".into()],
            ..selection.clone()
        };
        assert!(preview_project_apply(&record, &lowers, &excluded, &boundary).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
        // Public entry points never permit a directory-target override.
        assert!(preview_overlay_apply_scoped(&record, &lowers, &selection, &boundary).is_err());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_preview_conflict_pending_and_dirty_stage_never_write() {
        let tmp = tempdir().unwrap();
        let (record, lowers, boundary) = project_fixture(tmp.path());
        let selection = ApplySelection {
            paths: vec!["project/a".into()],
            ..Default::default()
        };
        fs::write(boundary.target.join("a"), b"concurrent").unwrap();
        let before = tree_observation(tmp.path());
        assert!(
            preview_project_apply(&record, &lowers, &selection, &boundary)
                .unwrap_err()
                .to_string()
                .contains("target changed")
        );
        assert!(preview_overlay_apply(&record, &lowers, &selection).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
        fs::write(boundary.target.join("a"), b"old").unwrap();
        let (_, plan, preimages) =
            prepare_project_apply(&record, &lowers, &selection, &boundary).unwrap();
        append_test_prepared(&record, &plan, preimages);
        for state in [ApplyRecordState::Prepared, ApplyRecordState::TargetApplied] {
            if state == ApplyRecordState::TargetApplied {
                mark_apply_target_applied(&record, "rootfs-simulation", vec![]).unwrap();
            }
            assert_eq!(
                load_apply_records(&record.stage_dir).unwrap()[0].state,
                state
            );
            let before = tree_observation(tmp.path());
            assert!(preview_project_apply(&record, &lowers, &selection, &boundary).is_err());
            assert!(preview_overlay_apply(&record, &lowers, &selection).is_err());
            assert_eq!(tree_observation(tmp.path()), before);
        }
        fs::remove_file(apply_ledger_path(&record.stage_dir)).unwrap();
        crate::stage::resume(
            &record.stage_dir.join("preimages"),
            pvisor_core::overlay::StageDurability::Strict,
            crate::stage::StageRecording::On,
        )
        .unwrap();
        let before = tree_observation(tmp.path());
        assert!(preview_project_apply(&record, &lowers, &selection, &boundary).is_err());
        assert!(preview_overlay_apply(&record, &lowers, &selection).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_hardlink_closure_cannot_cross_scope_or_exclusions() {
        let tmp = tempdir().unwrap();
        let (record, lowers, boundary) = project_fixture(tmp.path());
        fs::remove_file(record.upper.path().join("outside")).unwrap();
        fs::hard_link(
            record.upper.path().join("project/a"),
            record.upper.path().join("outside"),
        )
        .unwrap();
        let selection = ApplySelection {
            paths: vec!["project/a".into()],
            ..Default::default()
        };
        let before = tree_observation(tmp.path());
        assert!(
            preview_project_apply(&record, &lowers, &selection, &boundary)
                .unwrap_err()
                .to_string()
                .contains("crosses project boundary")
        );
        assert_eq!(tree_observation(tmp.path()), before);
        let excluded = ApplySelection {
            excludes: vec!["outside".into()],
            ..selection.clone()
        };
        assert!(preview_project_apply(&record, &lowers, &excluded, &boundary).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
        fs::remove_file(record.upper.path().join("outside")).unwrap();
        fs::hard_link(
            record.upper.path().join("project/a"),
            tmp.path().join("unrecorded-alias"),
        )
        .unwrap();
        let before = tree_observation(tmp.path());
        assert!(
            preview_project_apply(&record, &lowers, &selection, &boundary)
                .unwrap_err()
                .to_string()
                .contains("unrecorded aliases")
        );
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_partial_multiapply_and_global_recovery_keep_root_coordinates() {
        let tmp = tempdir().unwrap();
        let (mut record, lowers, boundary) = project_fixture(tmp.path());
        let first = ApplySelection {
            paths: vec!["project/new/file".into()],
            ..Default::default()
        };
        let outcome = apply_project_selected(&mut record, &lowers, &first, &boundary).unwrap();
        assert_eq!(
            fs::read(boundary.target.join("new/file")).unwrap(),
            b"created"
        );
        assert!(!outcome.remaining.is_empty());
        assert_eq!(fs::read(record.target.join("outside")).unwrap(), b"old");
        let selection = ApplySelection {
            paths: vec!["project/a".into(), "project/b".into()],
            ..Default::default()
        };
        let (target, plan, preimages) =
            prepare_project_apply(&record, &lowers, &selection, &boundary).unwrap();
        let apply = ApplyRecord {
            schema_version: PROJECT_APPLY_SCHEMA_VERSION,
            apply_id: "project-interrupted".into(),
            created_at_unix_ms: 1,
            overlay_id: record.id.clone(),
            overlay_generation: record.generation,
            target: record.target.clone(),
            selection,
            changes: plan.selected,
            planned_paths: plan.selected_paths.into_iter().collect(),
            preimages,
            state: ApplyRecordState::Prepared,
            remaining_changes: 0,
        };
        append_apply_record_scoped(&record, apply.clone(), Some(&boundary)).unwrap();
        // Model interruption after publishing only one of the two file changes.
        target.check_binding().unwrap();
        publish_test_leaf(&record, "project/a");
        assert_eq!(
            recover_pending_applies(&mut record, &lowers).unwrap(),
            vec!["project-interrupted"]
        );
        assert_eq!(fs::read(boundary.target.join("a")).unwrap(), b"new");
        assert_eq!(fs::read(boundary.target.join("b")).unwrap(), b"new");
        assert_eq!(fs::read(record.target.join("outside")).unwrap(), b"old");
        let ledger = load_apply_ledger(&record.stage_dir).unwrap();
        assert_eq!(ledger.schema_version, 3);
        assert_eq!(ledger.project_boundaries.len(), 2);
        assert!(ledger.records.iter().all(|apply| {
            apply.target == record.target
                && apply
                    .planned_paths
                    .iter()
                    .all(|path| path.starts_with("project"))
                && apply.state == ApplyRecordState::Committed
        }));
        // Exclude-only selection is still all eligible changes minus exclusions.
        // Only outside remains here, so no project changes match.
        let all = ApplySelection {
            excludes: vec!["project/b".into()],
            ..Default::default()
        };
        assert!(preview_project_apply(&record, &lowers, &all, &boundary).is_err());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_all_exclusions_hardlinks_deletes_and_unsupported_changes() {
        let tmp = tempdir().unwrap();
        let (mut record, lowers, boundary) = project_fixture(tmp.path());
        let all = ApplySelection {
            excludes: vec!["project/b".into(), "project/new".into()],
            ..Default::default()
        };
        let before = tree_observation(tmp.path());
        let preview = preview_project_apply(&record, &lowers, &all, &boundary).unwrap();
        assert_eq!(
            preview
                .selected
                .iter()
                .map(ChangeEntry::relative_path)
                .collect::<Vec<_>>(),
            vec![PathBuf::from("project/a")]
        );
        assert!(preview.required.is_empty());
        assert_eq!(tree_observation(tmp.path()), before);
        fs::remove_file(record.upper.path().join("project/b")).unwrap();
        fs::hard_link(
            record.upper.path().join("project/a"),
            record.upper.path().join("project/b"),
        )
        .unwrap();
        seal_fixture(&record);
        let selection = ApplySelection {
            paths: vec!["project/a".into()],
            ..Default::default()
        };
        let preview = preview_project_apply(&record, &lowers, &selection, &boundary).unwrap();
        assert_eq!(preview.required[0].relative_path(), Path::new("project/b"));
        apply_project_selected(&mut record, &lowers, &selection, &boundary).unwrap();
        let a = fs::metadata(boundary.target.join("a")).unwrap();
        let b = fs::metadata(boundary.target.join("b")).unwrap();
        assert_eq!((a.dev(), a.ino()), (b.dev(), b.ino()));

        let tmp = tempdir().unwrap();
        let (mut record, lowers, boundary) = project_fixture(tmp.path());
        fs::remove_file(record.upper.path().join("project/b")).unwrap();
        fs::write(record.upper.path().join("project/.wh.b"), b"").unwrap();
        seal_fixture(&record);
        let selection = ApplySelection {
            paths: vec!["project/b".into()],
            ..Default::default()
        };
        apply_project_selected(&mut record, &lowers, &selection, &boundary).unwrap();
        assert!(!boundary.target.join("b").exists());
        assert_eq!(fs::read(record.target.join("outside")).unwrap(), b"old");

        for kind in ["opaque", "directory-delete", "symlink", "special"] {
            let tmp = tempdir().unwrap();
            let (record, lowers, boundary) = project_fixture(tmp.path());
            let path = if kind == "opaque" || kind == "directory-delete" {
                "project/new"
            } else {
                "project/a"
            };
            match kind {
                "opaque" => {
                    fs::write(record.upper.path().join("project/new/.wh..wh..opq"), b"").unwrap()
                }
                "directory-delete" => {
                    fs::create_dir(boundary.target.join("new")).unwrap();
                    fs::remove_dir_all(record.upper.path().join("project/new")).unwrap();
                    fs::write(record.upper.path().join("project/.wh.new"), b"").unwrap();
                }
                "symlink" => {
                    fs::remove_file(record.upper.path().join(path)).unwrap();
                    std::os::unix::fs::symlink("/tmp", record.upper.path().join(path)).unwrap();
                }
                _ => {
                    fs::remove_file(record.upper.path().join(path)).unwrap();
                    let cpath = c_path(&record.upper.path().join(path)).unwrap();
                    // SAFETY: the temporary-directory path is valid and NUL terminated.
                    assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
                }
            }
            let selection = ApplySelection {
                paths: vec![path.into()],
                ..Default::default()
            };
            seal_fixture(&record);
            // FIFO contents are never read by this no-write observation.
            let target_before = tree_observation(&record.target);
            assert!(
                preview_project_apply(&record, &lowers, &selection, &boundary).is_err(),
                "{kind}"
            );
            assert_eq!(tree_observation(&record.target), target_before);
            assert!(!apply_ledger_path(&record.stage_dir).exists());
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_target_applied_recovery_switches_views_without_replay_and_requires_boundary() {
        let tmp = tempdir().unwrap();
        let (mut record, lowers, boundary) = project_fixture(tmp.path());
        let selection = ApplySelection {
            paths: vec!["project/a".into(), "project/b".into()],
            ..Default::default()
        };
        let (target, plan, preimages) =
            prepare_project_apply(&record, &lowers, &selection, &boundary).unwrap();
        let apply = ApplyRecord {
            schema_version: PROJECT_APPLY_SCHEMA_VERSION,
            apply_id: "target-applied".into(),
            created_at_unix_ms: 1,
            overlay_id: record.id.clone(),
            overlay_generation: record.generation,
            target: record.target.clone(),
            selection,
            changes: plan.selected,
            planned_paths: plan.selected_paths.into_iter().collect(),
            preimages,
            state: ApplyRecordState::Prepared,
            remaining_changes: 0,
        };
        append_apply_record_scoped(&record, apply.clone(), Some(&boundary)).unwrap();
        let directories = publish_project_apply(&record, &apply, &target, false).unwrap();
        mark_apply_target_applied(&record, &apply.apply_id, directories).unwrap();
        fs::remove_file(record.upper.path().join("project/a")).unwrap();
        fs::write(boundary.target.join("a"), b"post-publication edit").unwrap();
        let before = tree_observation(tmp.path());
        assert!(
            preview_project_apply(&record, &lowers, &ApplySelection::default(), &boundary).is_err()
        );
        assert_eq!(tree_observation(tmp.path()), before);
        recover_pending_applies(&mut record, &lowers).unwrap();
        assert_eq!(
            fs::read(boundary.target.join("a")).unwrap(),
            b"post-publication edit"
        );
        assert_eq!(fs::read(boundary.target.join("b")).unwrap(), b"new");
        let mut ledger = load_apply_ledger(&record.stage_dir).unwrap();
        ledger.project_boundaries.clear();
        fs::write(
            apply_ledger_path(&record.stage_dir),
            serde_json::to_vec(&ledger).unwrap(),
        )
        .unwrap();
        assert!(load_apply_records(&record.stage_dir).is_err());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn project_root_rebinding_and_symlink_parents_fail_closed() {
        use std::os::unix::fs::symlink;
        let tmp = tempdir().unwrap();
        let (mut record, lowers, boundary) = project_fixture(tmp.path());
        let selection = ApplySelection {
            paths: vec!["project/a".into()],
            ..Default::default()
        };
        let (_, plan, preimages) =
            prepare_project_apply(&record, &lowers, &selection, &boundary).unwrap();
        let apply = ApplyRecord {
            schema_version: PROJECT_APPLY_SCHEMA_VERSION,
            apply_id: "rebound".into(),
            created_at_unix_ms: 1,
            overlay_id: record.id.clone(),
            overlay_generation: record.generation,
            target: record.target.clone(),
            selection: selection.clone(),
            changes: plan.selected,
            planned_paths: plan.selected_paths.into_iter().collect(),
            preimages,
            state: ApplyRecordState::Prepared,
            remaining_changes: 0,
        };
        append_apply_record_scoped(&record, apply, Some(&boundary)).unwrap();
        fs::rename(&boundary.target, record.target.join("original-project")).unwrap();
        fs::create_dir(&boundary.target).unwrap();
        fs::write(boundary.target.join("a"), b"replacement").unwrap();
        let before = tree_observation(tmp.path());
        assert!(recover_pending_applies(&mut record, &lowers).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
        fs::remove_dir_all(&boundary.target).unwrap();
        symlink(record.target.join("original-project"), &boundary.target).unwrap();
        let before = tree_observation(tmp.path());
        assert!(recover_pending_applies(&mut record, &lowers).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
        fs::remove_file(&boundary.target).unwrap();
        fs::rename(record.target.join("original-project"), &boundary.target).unwrap();
        recover_pending_applies(&mut record, &lowers).unwrap();
        fs::create_dir_all(record.target.join("escape")).unwrap();
        fs::write(record.target.join("escape/file"), b"outside").unwrap();
        symlink(record.target.join("escape"), boundary.target.join("new")).unwrap();
        let selection = ApplySelection {
            paths: vec!["project/new/file".into()],
            ..Default::default()
        };
        let before = tree_observation(tmp.path());
        assert!(preview_project_apply(&record, &lowers, &selection, &boundary).is_err());
        assert!(apply_project_selected(&mut record, &lowers, &selection, &boundary).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
    }

    fn set_test_logical_identity(path: &Path, uid: u32, gid: u32, mode: u32) {
        crate::sys::set_xattr(
            path,
            OsStr::new(crate::OVERRIDE_STAT_XATTR),
            format!("{uid}:{gid}:{mode:o}").as_bytes(),
            0,
        )
        .unwrap();
    }

    fn assert_no_private_controls(path: &Path) {
        let names = list_host_xattrs(&c_path(path).unwrap()).unwrap();
        assert!(
            names
                .split(|byte| *byte == 0)
                .all(|name| !crate::is_private_metadata_xattr(OsStr::from_bytes(name))),
            "{}",
            path.display()
        );
    }

    #[rstest::rstest]
    #[case::new_file(false, None)]
    #[case::replace(true, None)]
    #[case::content_conflict(false, Some("content"))]
    #[case::mode_conflict(false, Some("mode"))]
    fn guest_owned_file_publication(
        #[case] existing: bool,
        #[case] conflict: Option<&'static str>,
    ) {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&upper).unwrap();
        let result = target.join("result.txt");
        if existing {
            fs::write(&result, b"original").unwrap();
        }
        let staged = upper.join("result.txt");
        fs::write(&staged, b"useful").unwrap();
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o600)).unwrap();
        set_test_logical_identity(&staged, 0, 0, 0o100644);
        fs::write(upper.join("scratch.txt"), b"temporary").unwrap();
        let mut record = late_conflict_record(&target, &upper);
        seal_manual_fixture(&record);
        if let Some(change) = conflict {
            let path = result.clone();
            BEFORE_BATCH_CHECK.set(Some(Box::new(move || match change {
                "content" => fs::write(path, b"edited").unwrap(),
                "mode" => fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap(),
                _ => unreachable!(),
            })));
        }
        let selection = ApplySelection {
            paths: vec!["result.txt".into()],
            ..Default::default()
        };
        let applied =
            apply_overlay_selected(&mut record, std::slice::from_ref(&target), &selection);
        assert!(!target.join("scratch.txt").exists());
        assert_eq!(fs::read(upper.join("scratch.txt")).unwrap(), b"temporary");
        if conflict.is_some() {
            assert!(applied.unwrap_err().to_string().contains("target changed"));
            assert!(has_pending_applies(&record).unwrap());
            assert!(recover_pending_applies(&mut record, std::slice::from_ref(&target)).is_err());
            assert_eq!(fs::read(staged).unwrap(), b"useful");
            if conflict == Some("content") {
                assert_eq!(fs::read(result).unwrap(), b"edited");
                return;
            }
            assert_eq!(fs::metadata(&result).unwrap().mode() & 0o7777, 0o600);
            fs::set_permissions(&result, fs::Permissions::from_mode(0o644)).unwrap();
            recover_pending_applies(&mut record, &[target]).unwrap();
        } else {
            assert_eq!(applied.unwrap().remaining.len(), 1);
        }
        assert_eq!(fs::read(&result).unwrap(), b"useful");
        assert_no_private_controls(&result);
        let meta = fs::metadata(result).unwrap();
        // SAFETY: reading effective process credentials has no preconditions.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        assert_eq!(meta.uid(), uid);
        assert_eq!(meta.gid(), if uid == 0 { 0 } else { gid });
        assert_eq!(meta.mode() & 0o7777, 0o644);
        assert_eq!(
            load_apply_records(&record.stage_dir).unwrap()[0].state,
            ApplyRecordState::Committed
        );
        assert!(!has_pending_applies(&record).unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn apply_private_backing_publishes_logical_metadata_without_controls() {
        for root_policy in [false, true] {
            let tmp = tempdir().unwrap();
            let target = tmp.path().join("target");
            let upper = tmp.path().join("upper");
            fs::create_dir(&target).unwrap();
            fs::create_dir_all(upper.join("directory")).unwrap();
            fs::write(upper.join("directory/file"), b"staged").unwrap();
            let uid = if unsafe { libc::geteuid() } == 0 {
                123
            } else {
                unsafe { libc::geteuid() }
            };
            let gid = if unsafe { libc::geteuid() } == 0 {
                456
            } else {
                unsafe { libc::getegid() }
            };
            for (path, physical, logical) in [
                (upper.clone(), 0o700, 0o40755),
                (upper.join("directory"), 0o700, 0o40751),
                // Permission-only overrides must also work through apply.
                (upper.join("directory/file"), 0o600, 0o754),
            ] {
                fs::set_permissions(&path, fs::Permissions::from_mode(physical)).unwrap();
                set_test_logical_identity(&path, uid, gid, logical);
                crate::sys::set_xattr(&path, OsStr::new(crate::PRIVATE_BACKING_XATTR), b"1", 0)
                    .unwrap();
                crate::sys::set_xattr(&path, OsStr::new("user.application"), b"keep", 0).unwrap();
            }
            if !root_policy {
                fs::write(upper.join(crate::ROOT_METADATA_NAME), b"").unwrap();
            }
            let mut record = late_conflict_record(&target, &upper);
            seal_manual_fixture(&record);
            let lower = vec![target.clone()];
            let review = overlay_changes(&record, &lower).unwrap();
            for (path, mode) in [("directory", 0o751), ("directory/file", 0o754)] {
                assert_eq!(
                    review
                        .iter()
                        .find(|change| change.relative_path() == Path::new(path))
                        .unwrap()
                        .mode,
                    Some(mode)
                );
            }
            if !root_policy {
                assert_eq!(
                    review
                        .iter()
                        .find(|change| change.relative_path().as_os_str().is_empty())
                        .unwrap()
                        .mode,
                    Some(0o755)
                );
            }
            apply_overlay_selected_for_target(
                &mut record,
                &lower,
                &ApplySelection::default(),
                Some(if root_policy {
                    ApplyTargetKind::FilesystemRoot
                } else {
                    ApplyTargetKind::Directory
                }),
            )
            .unwrap();
            for (relative, mode) in [("directory", 0o751), ("directory/file", 0o754)] {
                let path = target.join(relative);
                let metadata = fs::symlink_metadata(&path).unwrap();
                assert_eq!(
                    (metadata.uid(), metadata.gid(), metadata.mode() & 0o7777),
                    (uid, gid, mode)
                );
                assert_no_private_controls(&path);
                assert_eq!(
                    crate::sys::get_xattr(&path, OsStr::new("user.application")).unwrap(),
                    b"keep"
                );
            }
            assert_no_private_controls(&target);
            if !root_policy {
                let metadata = fs::metadata(&target).unwrap();
                assert_eq!(
                    (metadata.uid(), metadata.gid(), metadata.mode() & 0o7777),
                    (uid, gid, 0o755)
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn target_metadata_copy_removes_existing_private_controls() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let target = tmp.path().join("target");
        fs::write(&source, b"source").unwrap();
        fs::write(&target, b"target").unwrap();
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        for path in [&source, &target] {
            set_test_logical_identity(path, uid, gid, 0o100640);
            crate::sys::set_xattr(path, OsStr::new(crate::PRIVATE_BACKING_XATTR), b"1", 0).unwrap();
        }
        copy_host_metadata(&source, &target).unwrap();
        assert_no_private_controls(&target);
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o7777, 0o640);
        assert_eq!(fs::read(&target).unwrap(), b"target");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn raw_snapshot_metadata_preserves_physical_identity_and_private_controls() {
        let tmp = tempdir().unwrap();
        let upper = tmp.path().join("upper");
        fs::create_dir_all(upper.join("directory")).unwrap();
        fs::write(upper.join("directory/file"), b"raw").unwrap();
        for (path, physical, logical) in [
            (upper.clone(), 0o700, 0o40555),
            (upper.join("directory"), 0o700, 0o40550),
            (upper.join("directory/file"), 0o600, 0o100444),
        ] {
            fs::set_permissions(&path, fs::Permissions::from_mode(physical)).unwrap();
            set_test_logical_identity(&path, 123, 456, logical);
            crate::sys::set_xattr(&path, OsStr::new(crate::PRIVATE_BACKING_XATTR), b"1", 0)
                .unwrap();
        }
        // A virtual whiteout placeholder record must survive the raw snapshot
        // exactly like the other private controls.
        crate::sys::set_xattr(
            &upper.join("directory/file"),
            OsStr::new(crate::VIRTUAL_NODE_XATTR),
            b"c:0:0",
            0,
        )
        .unwrap();
        let record = late_conflict_record(&tmp.path().join("unused-target"), &upper);
        let snapshot = tmp.path().join("snapshot");
        let restored = tmp.path().join("restored");
        snapshot_overlay_upper(&record, &snapshot).unwrap();
        restore_overlay_upper(&snapshot, &restored).unwrap();
        for root in [&snapshot, &restored] {
            for relative in ["", "directory", "directory/file"] {
                let source = upper.join(relative);
                let path = root.join(relative);
                let original = fs::symlink_metadata(&source).unwrap();
                let actual = fs::symlink_metadata(&path).unwrap();
                assert_eq!(
                    (actual.uid(), actual.gid(), actual.mode()),
                    (original.uid(), original.gid(), original.mode())
                );
                let logical = crate::logical_identity(&path, &actual).unwrap();
                let expected = crate::logical_identity(&source, &original).unwrap();
                assert_eq!(
                    (logical.uid, logical.gid, logical.mode),
                    (expected.uid, expected.gid, expected.mode)
                );
                for name in [
                    crate::PRIVATE_BACKING_XATTR,
                    crate::OVERRIDE_STAT_XATTR,
                    crate::VIRTUAL_NODE_XATTR,
                ] {
                    // Presence and value must match; paths without the record
                    // stay absent on both sides.
                    assert_eq!(
                        crate::sys::get_xattr(&path, OsStr::new(name)).ok(),
                        crate::sys::get_xattr(&source, OsStr::new(name)).ok()
                    );
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn corrupt_logical_identity_fails_review_and_apply_before_any_target_write() {
        for relative in ["", "directory", "directory/z-bad"] {
            let tmp = tempdir().unwrap();
            let target = tmp.path().join("target");
            let upper = tmp.path().join("upper");
            fs::create_dir(&target).unwrap();
            fs::create_dir_all(upper.join("directory")).unwrap();
            fs::write(upper.join("a-valid"), b"must not apply").unwrap();
            fs::write(upper.join("directory/z-bad"), b"bad").unwrap();
            let corrupt = upper.join(relative);
            crate::sys::set_xattr(
                &corrupt,
                OsStr::new(crate::OVERRIDE_STAT_XATTR),
                b"invalid",
                0,
            )
            .unwrap();
            let mut record = late_conflict_record(&target, &upper);
            let lower = vec![target.clone()];
            assert!(overlay_changes(&record, &lower).is_err());
            assert!(
                apply_overlay_selected(&mut record, &lower, &ApplySelection::default()).is_err()
            );
            assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
            assert!(!record.stage_dir.join(APPLY_LEDGER_FILENAME).exists());
            // The public metadata helper must fail before chown/chmod/xattrs too.
            let before = fs::metadata(&target).unwrap();
            assert!(copy_host_metadata(&corrupt, &target).is_err());
            let after = fs::metadata(&target).unwrap();
            assert_eq!(
                (
                    before.uid(),
                    before.gid(),
                    before.mode(),
                    before.mtime(),
                    before.mtime_nsec()
                ),
                (
                    after.uid(),
                    after.gid(),
                    after.mode(),
                    after.mtime(),
                    after.mtime_nsec()
                )
            );
            assert_no_private_controls(&target);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn prepared_recovery_rejects_corrupt_identity_before_publishing_valid_siblings() {
        let tmp = tempdir().unwrap();
        let mut record = rootfs_file_fixture(tmp.path());
        let lower = vec![record.target.clone()];
        let plan = plan_overlay_apply(&record, &lower, &ApplySelection::default()).unwrap();
        let preimages =
            prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
        append_test_prepared(&record, &plan, preimages);
        let ledger = fs::read(record.stage_dir.join(APPLY_LEDGER_FILENAME)).unwrap();
        crate::sys::set_xattr(
            &record.upper.path().join("modified"),
            OsStr::new(crate::OVERRIDE_STAT_XATTR),
            b"invalid",
            0,
        )
        .unwrap();
        assert!(recover_pending_applies(&mut record, &lower).is_err());
        assert_eq!(fs::read(record.target.join("modified")).unwrap(), b"old");
        assert_eq!(fs::read(record.target.join("deleted")).unwrap(), b"old");
        assert!(!record.target.join("added").exists());
        assert_eq!(
            fs::read(record.stage_dir.join(APPLY_LEDGER_FILENAME)).unwrap(),
            ledger
        );
    }

    #[test]
    fn rootfs_target_classification_and_no_backup_are_pure() {
        assert_eq!(
            ApplyTargetKind::from_canonical_path(Path::new("/")),
            ApplyTargetKind::FilesystemRoot
        );
        assert_eq!(
            ApplyTargetKind::from_canonical_path(Path::new("/workspace")),
            ApplyTargetKind::Directory
        );
        // No filesystem access: even the backing paths need not exist.
        let record =
            late_conflict_record(Path::new("/"), Path::new("/nonexistent-pvisor-test/upper"));
        assert!(
            ApplyTargetKind::FilesystemRoot
                .backup_dir(&record, "pure-test")
                .unwrap()
                .is_none()
        );
        cleanup_apply_backups(&record, "pure-test", ApplyTargetKind::FilesystemRoot).unwrap();
    }

    fn seal_fixture(record: &OverlayRecord) {
        crate::stage::seal(record.upper.path(), &record.stage_dir.join("preimages")).unwrap();
    }

    // These fixtures synthesize upper entries directly, outside the normal writer.
    fn seal_manual_fixture(record: &OverlayRecord) {
        let changes = overlay_changes(record, std::slice::from_ref(&record.target)).unwrap();
        let temp = tempdir().unwrap();
        let core = OverlayCore::new_with_exclusions_and_preimages(
            vec![record.target.clone()],
            temp.path().join("upper"),
            None,
            vec![],
            Some(record.stage_dir.join("preimages")),
        )
        .unwrap();
        for entry in upper_inventory(record.upper.path()).unwrap() {
            if entry.metadata.is_dir() {
                core.observe_read(&entry.relative).unwrap();
            }
        }
        for change in changes {
            let path = change.relative_path();
            core.observe_read(&path).unwrap();
            if replaces_directory(&change)
                && fs::symlink_metadata(record.target.join(&path)).is_ok_and(|m| m.is_dir())
            {
                walk_upper(
                    &record.target,
                    &record.target.join(&path),
                    &mut |child, _| {
                        core.observe_read(&child)?;
                        Ok(())
                    },
                )
                .unwrap();
            }
        }
        drop(core);
        seal_fixture(record);
    }

    fn rootfs_file_fixture(root: &Path) -> OverlayRecord {
        let target = root.join("target");
        let upper = root.join("upper");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("modified"), b"old").unwrap();
        fs::write(target.join("deleted"), b"old").unwrap();
        let record = late_conflict_record(&target, &upper);
        let core = OverlayCore::new_with_exclusions_and_preimages(
            vec![target],
            upper.clone(),
            Some(record.upper.work_dir.clone()),
            vec![],
            Some(record.stage_dir.join("preimages")),
        )
        .unwrap();
        fs::write(core.copy_up(Path::new("modified")).unwrap(), b"new").unwrap();
        core.remove(Path::new("deleted"), false).unwrap();
        let mut added = core
            .create_file(Path::new("added"), 0o644, libc::O_WRONLY)
            .unwrap();
        io::Write::write_all(&mut added, b"added").unwrap();
        drop(added);
        drop(core);
        seal_fixture(&record);
        record
    }

    fn publish_test_leaf(record: &OverlayRecord, path: &str) {
        let ledger = load_apply_records(&record.stage_dir).unwrap();
        let batch = Batch {
            record,
            id: &ledger.last().unwrap().apply_id,
        };
        let destination = record.target.join(path);
        let parent = File::open(destination.parent().unwrap()).unwrap();
        copy_upper_entry_checked(
            Publication::Batch(batch),
            &parent,
            &record.upper.path().join(path),
            &destination,
            &mut HashMap::new(),
            &mut || Ok(()),
        )
        .unwrap();
    }

    fn append_test_prepared(
        record: &OverlayRecord,
        plan: &ApplyPlan,
        preimages: Vec<PathPreimage>,
    ) {
        append_apply_record(
            record,
            ApplyRecord {
                schema_version: APPLY_LEDGER_SCHEMA_VERSION,
                apply_id: "rootfs-simulation".into(),
                created_at_unix_ms: 1,
                overlay_id: record.id.clone(),
                overlay_generation: record.generation,
                target: record.target.clone(),
                selection: ApplySelection::default(),
                changes: plan.selected.clone(),
                planned_paths: plan.selected_paths.iter().cloned().collect(),
                preimages,
                state: ApplyRecordState::Prepared,
                remaining_changes: 0,
            },
        )
        .unwrap();
    }

    #[test]
    fn rootfs_file_selection_leaves_root_metadata_staged_but_all_and_root_fail() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&upper).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap();
        fs::set_permissions(&upper, fs::Permissions::from_mode(0o701)).unwrap();
        fs::write(target.join("file"), b"old").unwrap();
        fs::write(upper.join("file"), b"new").unwrap();
        let marker = upper.join(crate::ROOT_METADATA_NAME);
        fs::write(&marker, b"root metadata remains staged").unwrap();
        let mut record = late_conflict_record(&target, &upper);
        seal_manual_fixture(&record);
        let lower = vec![target.clone()];
        let kind = ApplyTargetKind::FilesystemRoot;
        let root_before = fs::metadata(&target).unwrap();
        for selection in [
            ApplySelection::default(),
            ApplySelection {
                paths: vec![PathBuf::from(".")],
                ..Default::default()
            },
        ] {
            let error =
                apply_overlay_selected_for_target(&mut record, &lower, &selection, Some(kind))
                    .unwrap_err();
            assert!(
                error.to_string().contains("root metadata changes"),
                "{error}"
            );
            assert_eq!(fs::read(target.join("file")).unwrap(), b"old");
            assert_eq!(fs::read(upper.join("file")).unwrap(), b"new");
            assert!(!record.stage_dir.join(APPLY_LEDGER_FILENAME).exists());
        }
        let selection = ApplySelection {
            paths: vec!["file".into()],
            ..Default::default()
        };
        let plan = plan_overlay_apply_for_target(&record, &lower, &selection, kind).unwrap();
        assert_eq!(plan.selected_paths, BTreeSet::from([PathBuf::from("file")]));
        let outcome =
            apply_overlay_selected_for_target(&mut record, &lower, &selection, Some(kind)).unwrap();
        assert_eq!(outcome.applied.len(), 1);
        assert_eq!(outcome.remaining.len(), 1);
        assert!(outcome.remaining[0].relative_path().as_os_str().is_empty());
        assert_eq!(fs::read(target.join("file")).unwrap(), b"new");
        assert_eq!(fs::read(&marker).unwrap(), b"root metadata remains staged");
        assert_eq!(record.state, OverlayState::Staged);
        let root_after = fs::metadata(&target).unwrap();
        assert_eq!(
            (root_before.mode(), root_before.uid(), root_before.gid()),
            (root_after.mode(), root_after.uid(), root_after.gid())
        );
        assert!(
            load_apply_records(&record.stage_dir)
                .unwrap()
                .iter()
                .all(|apply| apply.state == ApplyRecordState::Committed
                    && apply.planned_paths == [PathBuf::from("file")])
        );
    }

    #[test]
    fn selected_file_requires_new_ancestors_but_not_existing_directory_metadata() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir_all(target.join("existing")).unwrap();
        fs::set_permissions(target.join("existing"), fs::Permissions::from_mode(0o750)).unwrap();
        fs::create_dir_all(upper.join("existing/new/deep")).unwrap();
        fs::set_permissions(upper.join("existing"), fs::Permissions::from_mode(0o701)).unwrap();
        fs::set_permissions(
            upper.join("existing/new"),
            fs::Permissions::from_mode(0o751),
        )
        .unwrap();
        fs::set_permissions(
            upper.join("existing/new/deep"),
            fs::Permissions::from_mode(0o753),
        )
        .unwrap();
        fs::write(upper.join("existing/new/deep/file"), b"staged").unwrap();
        let mut record = late_conflict_record(&target, &upper);
        seal_manual_fixture(&record);
        let lower = vec![target.clone()];
        let selection = ApplySelection {
            paths: vec!["existing/new/deep/file".into()],
            ..Default::default()
        };
        let plan = plan_overlay_apply(&record, &lower, &selection).unwrap();
        assert_eq!(
            plan.selected_paths,
            BTreeSet::from([
                PathBuf::from("existing/new"),
                PathBuf::from("existing/new/deep"),
                PathBuf::from("existing/new/deep/file")
            ])
        );
        let outcome = apply_overlay_selected(&mut record, &lower, &selection).unwrap();
        assert_eq!(
            fs::read(target.join("existing/new/deep/file")).unwrap(),
            b"staged"
        );
        for (relative, mode) in [
            ("existing", 0o750),
            ("existing/new", 0o751),
            ("existing/new/deep", 0o753),
        ] {
            assert_eq!(
                fs::metadata(target.join(relative)).unwrap().mode() & 0o7777,
                mode
            );
        }
        assert_eq!(outcome.remaining.len(), 1);
        assert_eq!(outcome.remaining[0].relative_path(), Path::new("existing"));
        assert!(upper.join("existing").is_dir());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn preview_existing_parent_conflicts_preserve_host_and_stage() {
        // Document the current conservative ancestor fence, not a promise that
        // unrelated sibling namespace changes must always be conflicts.
        for compact in [false, true] {
            for selected in [
                "experiments/pvisor-case/scratch.txt",
                "experiments/pvisor-case",
            ] {
                for mutation in [
                    "sibling-create",
                    "sibling-delete",
                    "subdir-create",
                    "file-content",
                    "parent-mode",
                    "parent-xattr",
                    "parent-replace",
                    "parent-symlink",
                    "sibling-content",
                ] {
                    let tmp = tempdir().unwrap();
                    let target = tmp.path().join("target");
                    let upper = tmp.path().join("upper");
                    let directory = target.join("experiments/pvisor-case");
                    let file = Path::new("experiments/pvisor-case/scratch.txt");
                    fs::create_dir_all(&directory).unwrap();
                    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
                    fs::write(target.join(file), b"original file\n").unwrap();
                    fs::write(directory.join("sibling"), b"original sibling\n").unwrap();
                    // Make namespace mutations deterministically differ from
                    // the recorded timestamp, without sleeps or clock changes.
                    for path in [&directory, &target.join("experiments")] {
                        File::open(path)
                            .unwrap()
                            .set_times(fs::FileTimes::new().set_modified(
                                std::time::UNIX_EPOCH
                                    + std::time::Duration::from_secs(1_600_000_000),
                            ))
                            .unwrap();
                    }
                    let mut record = late_conflict_record(&target, &upper);
                    let journal = record.stage_dir.join("preimages");
                    let core = OverlayCore::new_with_exclusions_and_preimages(
                        vec![target.clone()],
                        upper.clone(),
                        Some(record.upper.work_dir.clone()),
                        vec![],
                        Some(journal.clone()),
                    )
                    .unwrap();
                    let core = if compact {
                        core.with_compact_preimages().unwrap()
                    } else {
                        core
                    };
                    fs::write(core.copy_up(file).unwrap(), b"modified file\n").unwrap();
                    drop(core);
                    crate::stage::seal(&upper, &journal).unwrap();
                    let lower = vec![target.clone()];
                    let selection = ApplySelection {
                        paths: vec![selected.into()],
                        ..Default::default()
                    };
                    let before = tree_observation(tmp.path());
                    let preview = preview_overlay_apply(&record, &lower, &selection).unwrap();
                    assert_eq!(preview.selected.len(), 1);
                    assert_eq!(preview.selected[0].relative_path(), file);
                    assert!(preview.required.is_empty());
                    assert_eq!(tree_observation(tmp.path()), before);
                    let preimages = load_preimages(&journal).unwrap();
                    let parent = preimages
                        .iter()
                        .find(|entry| entry.relative_path() == Path::new("experiments/pvisor-case"))
                        .unwrap();
                    let parent_identity = fs::metadata(&directory).unwrap();
                    match mutation {
                        "sibling-create" => {
                            fs::write(directory.join("editor.lock"), b"lock").unwrap()
                        }
                        "sibling-delete" => fs::remove_file(directory.join("sibling")).unwrap(),
                        "subdir-create" => fs::create_dir(directory.join("cache")).unwrap(),
                        "file-content" => fs::write(target.join(file), b"external file\n").unwrap(),
                        "parent-mode" => {
                            fs::set_permissions(&directory, fs::Permissions::from_mode(0o750))
                                .unwrap()
                        }
                        "parent-xattr" => crate::sys::set_xattr(
                            &directory,
                            OsStr::new("user.round8"),
                            b"external",
                            0,
                        )
                        .unwrap(),
                        "parent-replace" => {
                            fs::rename(&directory, target.join("saved-directory")).unwrap();
                            fs::create_dir(&directory).unwrap();
                            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
                                .unwrap();
                            fs::write(target.join(file), b"original file\n").unwrap();
                            fs::write(directory.join("sibling"), b"original sibling\n").unwrap();
                        }
                        "parent-symlink" => {
                            fs::rename(&directory, target.join("saved-directory")).unwrap();
                            std::os::unix::fs::symlink("../saved-directory", &directory).unwrap();
                        }
                        "sibling-content" => {
                            fs::write(directory.join("sibling"), b"external sibling\n").unwrap();
                        }
                        _ => unreachable!(),
                    }
                    if matches!(
                        mutation,
                        "sibling-create" | "sibling-delete" | "subdir-create"
                    ) {
                        let current =
                            fingerprint_at(&target, Path::new("experiments/pvisor-case")).unwrap();
                        assert!(!parent.state.matches(&current));
                        assert!(recovery_fingerprint_matches(&current, &parent.state));
                        let identity = fs::metadata(&directory).unwrap();
                        assert_eq!(
                            (identity.dev(), identity.ino()),
                            (parent_identity.dev(), parent_identity.ino())
                        );
                    }
                    let context = format!("{compact}/{selected}/{mutation}");
                    let before = tree_observation(tmp.path());
                    let parent_after_mutation =
                        fingerprint_at(&target, Path::new("experiments/pvisor-case")).unwrap();
                    let result = preview_overlay_apply(&record, &lower, &selection);
                    if mutation == "sibling-content" {
                        assert!(result.is_ok(), "{context}: {result:?}");
                    } else {
                        let conflict = match mutation {
                            "file-content" => target.join(file),
                            // Rebinding also changes the containing namespace;
                            // validation encounters that recorded ancestor first.
                            "parent-replace" | "parent-symlink" => target.join("experiments"),
                            _ => directory.clone(),
                        };
                        let message = format!(
                            "target changed after staging at {}; refusing to overwrite concurrent changes",
                            conflict.display()
                        );
                        assert!(
                            result.unwrap_err().to_string().contains(&message),
                            "{context}"
                        );
                        assert_eq!(tree_observation(tmp.path()), before, "{context}");
                        assert!(
                            apply_overlay_selected(&mut record, &lower, &selection)
                                .unwrap_err()
                                .to_string()
                                .contains(&message),
                            "{context}"
                        );
                    }
                    assert_eq!(tree_observation(tmp.path()), before, "{context}");
                    assert_eq!(
                        fingerprint_at(&target, Path::new("experiments/pvisor-case")).unwrap(),
                        parent_after_mutation,
                        "{context}"
                    );
                    assert_eq!(load_preimages(&journal).unwrap(), preimages, "{context}");
                    assert!(!has_pending_applies(&record).unwrap(), "{context}");
                    assert_eq!(fs::read(upper.join(file)).unwrap(), b"modified file\n");
                    if mutation == "parent-symlink" {
                        assert_eq!(
                            fs::read_link(&directory).unwrap(),
                            Path::new("../saved-directory")
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn existing_parent_recovery_tolerates_child_mtime_but_not_permission_changes() {
        for compact in [false, true] {
            for conflict in [false, true] {
                let tmp = tempdir().unwrap();
                let target = tmp.path().join("target");
                let upper = tmp.path().join("upper");
                fs::create_dir_all(target.join("directory")).unwrap();
                fs::write(target.join("directory/file"), b"old").unwrap();
                let mut record = late_conflict_record(&target, &upper);
                let core = OverlayCore::new_with_exclusions_and_preimages(
                    vec![target.clone()],
                    upper.clone(),
                    Some(record.upper.work_dir.clone()),
                    vec![],
                    Some(record.stage_dir.join("preimages")),
                )
                .unwrap();
                let core = if compact {
                    core.with_compact_preimages().unwrap()
                } else {
                    core
                };
                fs::write(core.copy_up(Path::new("directory/file")).unwrap(), b"new").unwrap();
                // Retain explicit, unselected parent intent across child recovery.
                core.prepare_metadata_change(Path::new("directory"))
                    .unwrap();
                drop(core);
                seal_fixture(&record);
                let lower = vec![target.clone()];
                let selection = ApplySelection {
                    paths: vec!["directory/file".into()],
                    ..Default::default()
                };
                let kind = ApplyTargetKind::FilesystemRoot;
                let plan =
                    plan_overlay_apply_for_target(&record, &lower, &selection, kind).unwrap();
                let preimages =
                    prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
                assert!(
                    preimages
                        .iter()
                        .any(|preimage| preimage.relative_path() == Path::new("directory"))
                );
                append_test_prepared(&record, &plan, preimages);
                let ledger = fs::read(record.stage_dir.join(APPLY_LEDGER_FILENAME)).unwrap();
                // Crash after publishing a child, before updating parent journal
                // timestamps or marking TargetApplied. Force a distinct mtime.
                publish_test_leaf(&record, "directory/file");
                let directory = target.join("directory");
                let metadata = fs::metadata(&directory).unwrap();
                let times = [
                    libc::timespec {
                        tv_sec: metadata.atime(),
                        tv_nsec: metadata.atime_nsec(),
                    },
                    libc::timespec {
                        tv_sec: metadata.mtime() + 10,
                        tv_nsec: metadata.mtime_nsec(),
                    },
                ];
                assert_eq!(
                    unsafe {
                        libc::utimensat(
                            libc::AT_FDCWD,
                            c_path(&directory).unwrap().as_ptr(),
                            times.as_ptr(),
                            0,
                        )
                    },
                    0
                );
                if conflict {
                    fs::set_permissions(
                        &directory,
                        fs::Permissions::from_mode((metadata.mode() & 0o7777) ^ 0o020),
                    )
                    .unwrap();
                }
                let _lock = TargetApplyLock::acquire(&target).unwrap();
                let result = recover_pending_applies_for_target(&mut record, &lower, kind);
                if conflict {
                    assert!(
                        result
                            .unwrap_err()
                            .to_string()
                            .contains("target changed after staging")
                    );
                    assert_eq!(
                        fs::read(record.stage_dir.join(APPLY_LEDGER_FILENAME)).unwrap(),
                        ledger
                    );
                    assert!(upper.join("directory/file").exists());
                } else {
                    result.unwrap();
                    let snapshot = tmp.path().join("residual");
                    snapshot_overlay_upper(&record, &snapshot).unwrap();
                    assert!(!snapshot.join("directory/file").exists());
                    assert!(snapshot.join("directory").is_dir());
                    assert_eq!(fs::read(upper.join("directory/file")).unwrap(), b"new");
                    assert_eq!(record.state, OverlayState::Staged);
                }
            }
        }
    }

    #[test]
    fn rootfs_prepared_recovery_rechecks_exclusions_and_denials_before_any_write() {
        for protection in ["excluded", "denied", "selection-excluded"] {
            let tmp = tempdir().unwrap();
            let mut record = rootfs_file_fixture(tmp.path());
            let lower = vec![record.target.clone()];
            let kind = ApplyTargetKind::FilesystemRoot;
            // A previously admitted plan is not authority to bypass current
            // policy or exclusions stored by an older Prepared writer.
            let plan =
                plan_overlay_apply_for_target(&record, &lower, &ApplySelection::default(), kind)
                    .unwrap();
            let preimages =
                prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
            append_test_prepared(&record, &plan, preimages);
            let ledger_path = record.stage_dir.join(APPLY_LEDGER_FILENAME);
            match protection {
                "excluded" => record.excluded_paths.push("modified".into()),
                "denied" => {
                    record.access_policy =
                        crate::FileAccessPolicy::new(vec!["modified".into()], vec![]).unwrap()
                }
                "selection-excluded" => {
                    let mut ledger: serde_json::Value =
                        serde_json::from_slice(&fs::read(&ledger_path).unwrap()).unwrap();
                    ledger["records"][0]["selection"]["excludes"] = serde_json::json!(["modified"]);
                    fs::write(&ledger_path, serde_json::to_vec(&ledger).unwrap()).unwrap();
                }
                _ => unreachable!(),
            }
            let before = fs::read(&ledger_path).unwrap();
            let _lock = TargetApplyLock::acquire(&record.target).unwrap();
            let error = recover_pending_applies_for_target(&mut record, &lower, kind).unwrap_err();
            assert!(
                error.to_string().contains(if protection == "excluded" {
                    "excluded path modified"
                } else {
                    "protected path modified"
                }),
                "{protection}: {error}"
            );
            assert_eq!(fs::read(&ledger_path).unwrap(), before);
            assert!(!record.target.join("added").exists());
            assert_eq!(fs::read(record.target.join("modified")).unwrap(), b"old");
            assert_eq!(fs::read(record.target.join("deleted")).unwrap(), b"old");
            assert_eq!(
                fs::read(record.upper.path().join("added")).unwrap(),
                b"added"
            );
            assert_eq!(
                fs::read(record.upper.path().join("modified")).unwrap(),
                b"new"
            );
            assert!(record.upper.path().join(".wh.deleted").exists());
            assert!(has_pending_applies(&record).unwrap());
        }
    }

    #[test]
    fn rootfs_files_apply_and_recover_without_a_backup_directory() {
        for pending in [
            None,
            Some(ApplyRecordState::Prepared),
            Some(ApplyRecordState::TargetApplied),
        ] {
            let tmp = tempdir().unwrap();
            let mut record = rootfs_file_fixture(tmp.path());
            let lower = vec![record.target.clone()];
            // Force only the private target policy, never a real `/` target.
            let kind = ApplyTargetKind::FilesystemRoot;
            // A foreign sibling backup proves root policy neither opens nor
            // removes a directory reserved for ordinary-target transactions.
            let backup = apply_backup_dir(&record, "rootfs-simulation").unwrap();
            fs::create_dir(&backup).unwrap();
            fs::write(backup.join("keep"), b"foreign").unwrap();
            if let Some(state) = pending {
                let plan = plan_overlay_apply_for_target(
                    &record,
                    &lower,
                    &ApplySelection::default(),
                    kind,
                )
                .unwrap();
                let preimages =
                    prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
                append_test_prepared(&record, &plan, preimages.clone());
                if state == ApplyRecordState::TargetApplied {
                    let directories = apply_prepared_target(
                        &record,
                        &plan.selected_paths,
                        &preimages,
                        &plan.selected,
                        &ApplySelection::default(),
                        false,
                        ApplyTarget {
                            apply_id: "rootfs-simulation",
                            kind,
                        },
                    )
                    .unwrap();
                    mark_apply_target_applied(&record, "rootfs-simulation", directories).unwrap();
                }
                let _lock = TargetApplyLock::acquire(&record.target).unwrap();
                assert_eq!(
                    recover_pending_applies_for_target(&mut record, &lower, kind).unwrap(),
                    ["rootfs-simulation"]
                );
                assert!(
                    recover_pending_applies_for_target(&mut record, &lower, kind)
                        .unwrap()
                        .is_empty()
                );
            } else {
                let outcome = apply_overlay_selected_for_target(
                    &mut record,
                    &lower,
                    &ApplySelection::default(),
                    Some(kind),
                )
                .unwrap();
                assert_eq!(outcome.applied.len(), 3);
            }
            assert_eq!(fs::read(record.target.join("modified")).unwrap(), b"new");
            assert_eq!(fs::read(record.target.join("added")).unwrap(), b"added");
            assert!(!record.target.join("deleted").exists());
            assert_eq!(record.state, OverlayState::Applied);
            assert!(
                load_apply_records(&record.stage_dir)
                    .unwrap()
                    .iter()
                    .all(|apply| apply.state == ApplyRecordState::Committed)
            );
            assert_eq!(fs::read(backup.join("keep")).unwrap(), b"foreign");
        }
    }

    #[test]
    fn rootfs_conflicts_and_protected_paths_still_block_file_writes() {
        for failure in ["conflict", "excluded", "denied", "immutable"] {
            let tmp = tempdir().unwrap();
            let mut record = rootfs_file_fixture(tmp.path());
            match failure {
                "conflict" => fs::write(record.target.join("modified"), b"host edit").unwrap(),
                "excluded" => record.excluded_paths.push("modified".into()),
                "denied" => {
                    record.access_policy =
                        crate::FileAccessPolicy::new(vec!["modified".into()], vec![]).unwrap()
                }
                "immutable" => record.protect_target = true,
                _ => unreachable!(),
            }
            let lower = vec![record.target.clone()];
            assert!(
                apply_overlay_selected_for_target(
                    &mut record,
                    &lower,
                    &ApplySelection::default(),
                    Some(ApplyTargetKind::FilesystemRoot)
                )
                .is_err()
            );
            assert!(!record.target.join("added").exists());
            assert_eq!(fs::read(record.target.join("deleted")).unwrap(), b"old");
            assert!(!record.stage_dir.join("apply-ledger.json").exists());
        }
    }

    #[rstest::rstest]
    #[case::directory(
        ApplyTargetKind::Directory,
        None,
        "select the directory as one atomic unit"
    )]
    #[case::filesystem_root(ApplyTargetKind::FilesystemRoot, None, "rootfs apply does not support")]
    #[case::project_scope(
        ApplyTargetKind::FilesystemRoot,
        Some("project"),
        "project-scoped apply does not support"
    )]
    fn opaque_child_refusal_only_recommends_supported_selection(
        #[case] target_kind: ApplyTargetKind,
        #[case] prefix: Option<&str>,
        #[case] expected: &str,
    ) {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        let directory = Path::new(prefix.unwrap_or("")).join("replaced");
        fs::create_dir_all(target.join(&directory)).unwrap();
        fs::create_dir_all(upper.join(&directory)).unwrap();
        fs::write(target.join(&directory).join("old"), b"host").unwrap();
        fs::write(upper.join(&directory).join(OPAQUE_WHITEOUT), b"").unwrap();
        fs::write(upper.join(&directory).join("new"), b"staged").unwrap();
        let record = late_conflict_record(&target, &upper);
        let error = plan_overlay_apply_in_scope(
            &record,
            std::slice::from_ref(&target),
            &ApplySelection {
                paths: vec![directory.join("new")],
                ..ApplySelection::default()
            },
            target_kind,
            prefix.map(Path::new),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(expected), "{error}");
        if target_kind == ApplyTargetKind::FilesystemRoot {
            assert!(
                !error.contains("select the directory as one atomic unit"),
                "{error}"
            );
            assert!(
                error.contains("leave this directory staged or drop"),
                "{error}"
            );
        }
        assert_eq!(
            fs::read(target.join(&directory).join("old")).unwrap(),
            b"host"
        );
        assert!(!target.join(&directory).join("new").exists());
        assert_eq!(
            fs::read(upper.join(&directory).join("new")).unwrap(),
            b"staged"
        );
        assert!(upper.join(&directory).join(OPAQUE_WHITEOUT).exists());
        assert!(!record.stage_dir.join("apply-ledger.json").exists());
    }

    #[test]
    fn rootfs_replacements_are_rejected_before_prepared_or_target_writes_and_on_recovery() {
        for operation in [
            "delete",
            "opaque",
            "directory-to-file",
            "file-to-directory",
            "root-metadata",
        ] {
            let tmp = tempdir().unwrap();
            let target = tmp.path().join("target");
            let upper = tmp.path().join("upper");
            fs::create_dir_all(target.join("dir")).unwrap();
            fs::write(target.join("dir/keep"), b"host").unwrap();
            fs::write(target.join("file"), b"host-file").unwrap();
            fs::create_dir(&upper).unwrap();
            match operation {
                "delete" => fs::write(upper.join(".wh.dir"), b"").unwrap(),
                "opaque" => {
                    fs::create_dir(upper.join("dir")).unwrap();
                    fs::write(upper.join("dir").join(OPAQUE_WHITEOUT), b"").unwrap();
                }
                "directory-to-file" => fs::write(upper.join("dir"), b"replacement").unwrap(),
                "file-to-directory" => fs::create_dir(upper.join("file")).unwrap(),
                "root-metadata" => fs::write(upper.join(crate::ROOT_METADATA_NAME), b"").unwrap(),
                _ => unreachable!(),
            }
            fs::write(upper.join("added"), b"must not apply").unwrap();
            let mut record = late_conflict_record(&target, &upper);
            seal_manual_fixture(&record);
            let lower = vec![target.clone()];
            let error = apply_overlay_selected_for_target(
                &mut record,
                &lower,
                &ApplySelection::default(),
                Some(ApplyTargetKind::FilesystemRoot),
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("rootfs apply does not support"),
                "{operation}: {error}"
            );
            assert!(!record.stage_dir.join("apply-ledger.json").exists());
            // Model a record written by an older implementation. Recovery must
            // reject both Prepared and TargetApplied before touching the upper.
            let plan = plan_overlay_apply(&record, &lower, &ApplySelection::default()).unwrap();
            append_test_prepared(&record, &plan, vec![]);
            for state in [ApplyRecordState::Prepared, ApplyRecordState::TargetApplied] {
                if state == ApplyRecordState::TargetApplied {
                    mark_apply_target_applied(&record, "rootfs-simulation", vec![]).unwrap();
                }
                let ledger = fs::read(record.stage_dir.join("apply-ledger.json")).unwrap();
                let error = recover_pending_applies_for_target(
                    &mut record,
                    &lower,
                    ApplyTargetKind::FilesystemRoot,
                )
                .unwrap_err();
                assert!(
                    error.to_string().contains("rootfs apply does not support"),
                    "{error}"
                );
                assert_eq!(
                    fs::read(record.stage_dir.join("apply-ledger.json")).unwrap(),
                    ledger
                );
                assert_eq!(fs::read(target.join("dir/keep")).unwrap(), b"host");
                assert_eq!(fs::read(target.join("file")).unwrap(), b"host-file");
                assert!(!target.join("added").exists());
                assert_eq!(fs::read(upper.join("added")).unwrap(), b"must not apply");
            }
        }
    }

    #[test]
    fn target_lock_coordinates_processes_with_different_tmpdirs() {
        const TARGET: &str = "PVISOR_TEST_APPLY_LOCK_TARGET";
        const READY: &str = "PVISOR_TEST_APPLY_LOCK_READY";
        if let Some(target) = std::env::var_os(TARGET) {
            let ready = PathBuf::from(std::env::var_os(READY).unwrap());
            fs::write(&ready, b"ready").unwrap();
            let _owner = TargetApplyLock::acquire(Path::new(&target)).unwrap();
            fs::write(ready.with_extension("acquired"), b"acquired").unwrap();
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let other_tmp = tmp.path().join("other-tmp");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&other_tmp).unwrap();
        let ready = tmp.path().join("child.ready");
        let owner = TargetApplyLock::acquire(&target).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "apply::tests::target_lock_coordinates_processes_with_different_tmpdirs",
            ])
            .env(TARGET, &target)
            .env(READY, &ready)
            .env("TMPDIR", &other_tmp)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ready.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let ready_observed = ready.exists();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let acquired_early = ready.with_extension("acquired").exists();
        drop(owner);
        while child.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let status = match child.try_wait().unwrap() {
            Some(status) => status,
            None => {
                child.kill().unwrap();
                child.wait().unwrap()
            }
        };
        assert!(ready_observed && !acquired_early && status.success());
        assert!(ready.with_extension("acquired").exists());
    }

    #[test]
    fn recovery_rechecks_protection_after_restoring_an_older_prepared_backup() {
        for denied in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("target");
            let upper = tmp.path().join("upper");
            fs::create_dir_all(target.join("dir")).unwrap();
            fs::write(target.join("dir/secret"), b"protected").unwrap();
            let mut record = late_conflict_record(&target, &upper);
            let core = OverlayCore::new_with_exclusions_and_preimages(
                vec![target.clone()],
                upper,
                Some(record.upper.work_dir.clone()),
                vec![],
                Some(record.stage_dir.join("preimages")),
            )
            .unwrap();
            core.remove(Path::new("dir/secret"), false).unwrap();
            core.remove(Path::new("dir"), true).unwrap();
            drop(core);
            seal_fixture(&record);
            let plan = plan_overlay_apply(
                &record,
                std::slice::from_ref(&target),
                &ApplySelection::default(),
            )
            .unwrap();
            let preimages =
                prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
            let apply_id = "older-prepared";
            let selection = ApplySelection {
                excludes: if denied {
                    vec![]
                } else {
                    vec!["dir/secret".into()]
                },
                ..Default::default()
            };
            append_apply_record(
                &record,
                ApplyRecord {
                    schema_version: APPLY_LEDGER_SCHEMA_VERSION,
                    apply_id: apply_id.into(),
                    created_at_unix_ms: 1,
                    overlay_id: record.id.clone(),
                    overlay_generation: record.generation,
                    target: target.clone(),
                    selection,
                    changes: plan.selected.clone(),
                    planned_paths: plan.selected_paths.iter().cloned().collect(),
                    preimages: preimages.clone(),
                    state: ApplyRecordState::Prepared,
                    remaining_changes: 0,
                },
            )
            .unwrap();
            install_replacements(
                Batch {
                    record: &record,
                    id: apply_id,
                },
                false,
                &plan.selected,
                &plan.selected_paths,
                &preimages,
                &mut HashMap::new(),
                &mut ReplacementParents::default(),
            )
            .unwrap();
            assert!(!target.join("dir").exists());
            if denied {
                record.access_policy =
                    crate::FileAccessPolicy::new(vec!["dir/secret".into()], vec![]).unwrap();
            }
            let error =
                recover_pending_applies(&mut record, std::slice::from_ref(&target)).unwrap_err();
            assert!(error.to_string().contains("protected path"), "{error}");
            assert_eq!(fs::read(target.join("dir/secret")).unwrap(), b"protected");
            assert!(has_pending_applies(&record).unwrap());
        }
    }

    fn late_conflict_record(target: &Path, upper: &Path) -> OverlayRecord {
        OverlayRecord {
            id: "late-conflict".into(),
            generation: 0,
            target: target.to_path_buf(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper.to_path_buf(),
                work_dir: upper.parent().unwrap().join("work"),
            },
            merged_dir: upper.parent().unwrap().join("merged"),
            stage_dir: upper.parent().unwrap().join("stage"),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        }
    }

    #[rstest::rstest]
    #[case::path("src", false, 2)]
    #[case::directory_glob("src", true, 1)]
    #[case::file_glob("src/*.rs", true, 1)]
    fn inventory_and_preview_share_selection_and_ancestor_exclusions(
        #[case] pattern: &str,
        #[case] glob: bool,
        #[case] count: usize,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir_all(upper.join("src/build")).unwrap();
        fs::write(upper.join("src/lib.rs"), b"source").unwrap();
        fs::write(upper.join("src/build/cache"), b"ignored").unwrap();
        let record = late_conflict_record(&target, &upper);
        seal_manual_fixture(&record);
        let before = tree_observation(&record.stage_dir);
        let mut selection = ApplySelection {
            excludes: vec!["src/build".into()],
            ..Default::default()
        };
        if glob {
            selection.includes.push(pattern.into());
        } else {
            selection.paths.push(pattern.into());
        }
        let compiled = CompiledApplySelection::compile(&selection).unwrap();
        let inventory = ApplyInventory::read(&record, std::slice::from_ref(&target)).unwrap();
        assert!(compiled.excluded(Path::new("src/build/cache")));
        let changes = inventory.changes().to_vec();
        let preview = inventory.preview(&compiled, None).unwrap();
        assert_eq!(preview.candidates, changes);
        assert_eq!(preview.candidates.len(), 4);
        assert_eq!(preview.selected.len(), count);
        assert_eq!(preview.required.len(), usize::from(pattern == "src/*.rs"));
        assert!(
            preview
                .selected
                .iter()
                .all(|c| !compiled.excluded(&c.relative_path()))
        );
        assert!(!target.join("src").exists());
        assert_eq!(tree_observation(&record.stage_dir), before);
    }

    #[test]
    fn apply_temporary_names_never_remove_unselected_host_objects() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let target = tmp.path().join("target");
        fs::write(&source, b"staged").unwrap();
        let collision = tmp
            .path()
            .join(format!(".pvisor-apply-{}", path_digest(&target)));
        for directory in [false, true] {
            if directory {
                fs::create_dir(&collision).unwrap();
                fs::write(collision.join("keep"), b"host").unwrap();
            } else {
                fs::write(&collision, b"host").unwrap();
            }
            copy_upper_entry(&source, &target, &mut HashMap::new()).unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"staged");
            let mut verify = || Err(OverlayError::Apply("injected conflict".into()));
            assert!(
                copy_upper_entry_checked(
                    Publication::Immediate("test"),
                    &File::open(tmp.path()).unwrap(),
                    &source,
                    &target,
                    &mut HashMap::new(),
                    &mut verify
                )
                .is_err()
            );
            assert_eq!(
                fs::read(if directory {
                    collision.join("keep")
                } else {
                    collision.clone()
                })
                .unwrap(),
                b"host"
            );
            remove_path(&collision).unwrap();
        }
    }

    #[test]
    fn interrupted_copy_up_is_not_a_host_deletion() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&upper).unwrap();
        fs::write(target.join(".pvisor-copyup-directory"), b"keep").unwrap();
        fs::write(target.join(".pvisor-copyup-file"), b"keep").unwrap();
        fs::create_dir(upper.join(".wh..pvisor-copyup-directory")).unwrap();
        fs::write(
            upper.join(".wh..pvisor-copyup-directory/content"),
            b"partial",
        )
        .unwrap();
        fs::write(upper.join(".wh..pvisor-copyup-file"), b"").unwrap();
        fs::write(upper.join("ordinary"), b"staged").unwrap();
        let record = late_conflict_record(&target, &upper);
        let changes = overlay_changes(&record, std::slice::from_ref(&target)).unwrap();
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().any(|change| change.relative_path()
            == Path::new(".pvisor-copyup-file")
            && change.kind == ChangeKind::Deleted));
        apply_directory(&upper, &target, &mut HashMap::new(), false).unwrap();
        assert_eq!(
            fs::read(target.join(".pvisor-copyup-directory")).unwrap(),
            b"keep"
        );
        assert!(!target.join(".pvisor-copyup-file").exists());
        assert_eq!(fs::read(target.join("ordinary")).unwrap(), b"staged");
        assert!(upper.join(".wh..pvisor-copyup-directory/content").exists());
        assert!(upper.join(".wh..pvisor-copyup-file").exists());
    }

    #[test]
    fn backup_cleanup_refuses_a_private_but_unowned_host_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        fs::create_dir(&target).unwrap();
        let record = late_conflict_record(&target, &tmp.path().join("upper"));
        let backup = apply_backup_dir(&record, "apply-id").unwrap();
        fs::DirBuilder::new().mode(0o700).create(&backup).unwrap();
        fs::write(backup.join("keep"), b"host").unwrap();
        assert!(cleanup_apply_backups(&record, "apply-id", ApplyTargetKind::Directory).is_err());
        assert_eq!(fs::read(backup.join("keep")).unwrap(), b"host");
        assert!(!backup.join(".pvisor-owner").exists());
    }

    #[test]
    fn stale_drop_cannot_overwrite_a_terminal_core_publication() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&upper).unwrap();
        let mut stale = late_conflict_record(&target, &upper);
        let mut published = stale.clone();
        published.state = OverlayState::Applied;
        write_overlay_record(&published).unwrap();
        assert!(discard_overlay(&mut stale).is_err());
        assert_eq!(
            load_overlay_record(&published.stage_dir).unwrap().state,
            OverlayState::Applied
        );
        stale.state = OverlayState::Staged;
        stale.generation += 1;
        assert!(!reconcile_terminal_overlay(&mut stale).unwrap());
        stale.generation -= 1;
        stale.id = "different".into();
        assert!(!reconcile_terminal_overlay(&mut stale).unwrap());
    }

    #[test]
    fn request_inventory_preserves_raw_names_markers_and_hardlink_closure() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&upper).unwrap();
        fs::create_dir(upper.join("dir")).unwrap();
        fs::write(upper.join("dir/a"), b"staged").unwrap();
        // APFS rejects invalid UTF-8 names; Linux still exercises raw-byte paths.
        let raw = PathBuf::from(OsString::from_vec(if cfg!(target_os = "macos") {
            "bé".as_bytes().to_vec()
        } else {
            vec![b'b', 0xff]
        }));
        fs::hard_link(upper.join("dir/a"), upper.join(&raw)).unwrap();
        fs::write(upper.join(".wh.deleted"), b"").unwrap();
        std::os::unix::fs::symlink("dir", upper.join("symlink")).unwrap();
        let record = late_conflict_record(&target, &upper);
        let inventory = upper_inventory(&upper).unwrap();
        assert_eq!(inventory.len(), 5);
        let groups = upper_hard_link_groups(&inventory);
        assert_eq!(groups.len(), 1);
        assert!(groups[0].contains(&raw));
        let changes = overlay_changes(&record, std::slice::from_ref(&target)).unwrap();
        assert!(changes.iter().any(
            |c| c.relative_path() == raw && c.path_bytes.is_some() != cfg!(target_os = "macos")
        ));
        assert!(changes.iter().any(|c| c.relative_path() == Path::new("deleted") && c.kind == ChangeKind::Deleted));
        let selection = ApplySelection {
            paths: vec![PathBuf::from("dir/a")],
            ..Default::default()
        };
        let plan = plan_overlay_apply(&record, std::slice::from_ref(&target), &selection).unwrap();
        assert_eq!(
            plan.selected_paths,
            [PathBuf::from("dir"), PathBuf::from("dir/a"), raw.clone()].into()
        );
        // A new request must not reuse old inode grouping after replacement.
        fs::remove_file(upper.join(&raw)).unwrap();
        fs::write(upper.join(&raw), b"independent").unwrap();
        let plan = plan_overlay_apply(&record, &[target], &selection).unwrap();
        assert!(!plan.selected_paths.contains(&raw));
    }

    #[rstest::rstest]
    #[case::fresh(false)]
    #[case::prepared(true)]
    fn file_to_directory_publishes_a_complete_tree(#[case] recover: bool) {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("entry"), b"old").unwrap();
        let mut record = late_conflict_record(&target, &upper);
        let core = OverlayCore::new_with_exclusions_and_preimages(
            vec![target.clone()],
            upper.clone(),
            None,
            vec![],
            Some(record.stage_dir.join("preimages")),
        )
        .unwrap();
        core.remove(Path::new("entry"), false).unwrap();
        core.create_dir(Path::new("entry"), 0o755).unwrap();
        let mut child = core
            .create_file(Path::new("entry/child"), 0o644, libc::O_WRONLY)
            .unwrap();
        io::Write::write_all(&mut child, b"new").unwrap();
        drop(child);
        drop(core);
        seal_fixture(&record);
        if recover {
            let lower = std::slice::from_ref(&target);
            let plan = plan_overlay_apply(&record, lower, &ApplySelection::default()).unwrap();
            let preimages =
                prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
            append_test_prepared(&record, &plan, preimages);
            recover_pending_applies(&mut record, lower).unwrap();
        } else {
            apply_overlay(&mut record).unwrap();
        }
        assert_eq!(fs::read(target.join("entry/child")).unwrap(), b"new");
        assert_eq!(record.state, OverlayState::Applied);
    }

    fn deletion_stage(root: &Path) -> OverlayRecord {
        let target = root.join("target");
        fs::create_dir_all(target.join("dir")).unwrap();
        fs::write(target.join("dir/file"), b"prior").unwrap();
        let record = late_conflict_record(&target, &root.join("upper"));
        let core = OverlayCore::new_with_exclusions_and_preimages(
            vec![target.clone()],
            record.upper.path().to_path_buf(),
            None,
            vec![],
            Some(record.stage_dir.join("preimages")),
        )
        .unwrap();
        core.remove(Path::new("dir/file"), false).unwrap();
        core.remove(Path::new("dir"), true).unwrap();
        drop(core);
        seal_fixture(&record);
        record
    }

    #[rstest::rstest]
    #[case::claim("tree-ready")]
    #[case::removed("tree-exchanged")]
    #[case::confirmed("target-applied")]
    fn directory_deletion_never_consumes_a_recreated_name(#[case] step: &str) {
        if crash_process::child().is_some() {
            let mut record = load_overlay_record(Path::new("stage")).unwrap();
            apply_overlay(&mut record).unwrap();
            return;
        }
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut record = deletion_stage(&root);
        write_overlay_record(&record).unwrap();
        crash_process::run(&root, step, true);
        let lower = [record.target.clone()];
        let path = record.target.join("dir");
        assert_eq!(path.exists(), step == "tree-ready");
        let original = root.join("original");
        if path.exists() {
            fs::rename(&path, &original).unwrap();
        }
        fs::create_dir(&path).unwrap();
        fs::write(path.join("file"), b"external").unwrap();
        if step != "target-applied" {
            assert!(recover_pending_applies(&mut record, &lower).is_err());
            assert_eq!(fs::read(path.join("file")).unwrap(), b"external");
            fs::rename(&path, root.join("winner")).unwrap();
            if step == "tree-ready" {
                fs::rename(&original, &path).unwrap();
            } else {
                assert_eq!(
                    fs::read(retained_tree(&record).join("file")).unwrap(),
                    b"prior"
                );
            }
        }
        recover_pending_applies(&mut record, &lower).unwrap();
        let winner = if step == "target-applied" {
            path
        } else {
            assert!(!path.exists());
            root.join("winner")
        };
        assert_eq!(fs::read(winner.join("file")).unwrap(), b"external");
    }

    #[rstest::rstest]
    #[case::old_file(false)]
    #[case::removed_directory(true)]
    fn concurrent_host_open_descriptor_keeps_displaced_bytes(#[case] remove_directory: bool) {
        use std::os::unix::fs::FileExt;
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let mut record = if remove_directory {
            deletion_stage(tmp.path())
        } else {
            partial_stage(tmp.path(), true)
        };
        let file = if remove_directory { "dir/file" } else { "a" };
        let writer = fs::OpenOptions::new()
            .write(true)
            .open(target.join(file))
            .unwrap();
        BEFORE_BATCH_CHECK.set(Some(Box::new(move || {
            writer.write_all_at(b"external", 0).unwrap()
        })));
        let error = apply_overlay(&mut record).unwrap_err();
        let ledger = load_apply_records(&record.stage_dir).unwrap();
        assert_eq!(ledger[0].state, ApplyRecordState::Prepared, "{error}");
        let retained = if remove_directory {
            retained_tree(&record).join("file")
        } else {
            fs::read_dir(&target)
                .unwrap()
                .map(|e| e.unwrap().path().join("original"))
                .find(|p| fs::read(p).is_ok_and(|bytes| bytes == b"external"))
                .unwrap()
        };
        assert_eq!(fs::read(&retained).unwrap(), b"external");
        assert!(recover_pending_applies(&mut record, &[target]).is_err());
        assert_eq!(fs::read(retained).unwrap(), b"external");
    }

    #[rstest::rstest]
    fn concurrent_host_joins_independent_files_before_commit() {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let upper = record.upper.path();
        fs::copy(upper.join("a"), upper.join("b")).unwrap();
        copy_host_metadata(&upper.join("a"), &upper.join("b")).unwrap();
        seal_fixture(&record);
        let target = record.target.clone();
        BEFORE_BATCH_CHECK.set(Some(Box::new(move || {
            fs::remove_file(target.join("b")).unwrap();
            fs::hard_link(target.join("a"), target.join("b")).unwrap();
        })));
        assert!(apply_overlay(&mut record).is_err());
        assert!(has_pending_applies(&record).unwrap());
        assert_eq!(
            fs::metadata(record.target.join("a")).unwrap().ino(),
            fs::metadata(record.target.join("b")).unwrap().ino()
        );
        assert!(record.upper.path().join("b").exists());
    }

    #[rstest::rstest]
    fn concurrent_host_splits_published_hardlinks_before_commit() {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let target = record.target.clone();
        let upper = record.upper.path();
        fs::remove_file(upper.join("b")).unwrap();
        fs::hard_link(upper.join("a"), upper.join("b")).unwrap();
        seal_fixture(&record);
        let leaf = target.join("b");
        BEFORE_BATCH_CHECK.set(Some(Box::new(move || {
            let copy = leaf.with_file_name("separate");
            fs::copy(&leaf, &copy).unwrap();
            copy_host_metadata(&leaf, &copy).unwrap();
            fs::rename(copy, leaf).unwrap();
        })));
        assert!(apply_overlay(&mut record).is_err());
        assert!(has_pending_applies(&record).unwrap());
        assert_ne!(
            fs::metadata(target.join("a")).unwrap().ino(),
            fs::metadata(target.join("b")).unwrap().ino()
        );
        assert!(record.upper.path().join("a").exists());
    }

    #[rstest::rstest]
    #[case::create("create")]
    #[case::overwrite("overwrite")]
    #[case::unlink("unlink")]
    #[case::directory_wins("directory")]
    fn concurrent_host_wins_after_final_check(#[case] operation: &str) {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&upper).unwrap();
        let file = target.join("a");
        if operation != "create" {
            fs::write(&file, b"prior").unwrap();
        }
        fs::write(
            upper.join(if operation == "unlink" { ".wh.a" } else { "a" }),
            b"staged",
        )
        .unwrap();
        let expected = fingerprint_at(&target, Path::new("a")).unwrap();
        let result = apply_selected_directory_checked(
            Publication::Immediate("test"),
            &upper,
            &target,
            Path::new(""),
            &[PathBuf::from("a")].into(),
            &mut HashMap::new(),
            &mut |path, _| {
                if path == Path::new("a") {
                    assert_eq!(fingerprint_at(&target, path)?, expected);
                    std::thread::scope(|scope| {
                        scope.spawn(|| {
                            if operation == "directory" {
                                fs::remove_file(&file).unwrap();
                                fs::create_dir(&file).unwrap();
                                fs::write(file.join("keep"), b"host").unwrap();
                            } else {
                                fs::write(&file, b"host").unwrap();
                            }
                        });
                    });
                }
                Ok(())
            },
        );
        let error = result.unwrap_err();
        let winner = if operation == "directory" {
            file.join("keep")
        } else {
            file
        };
        let contents = fs::read(winner).unwrap_or_else(|e| panic!("{e}; apply failed: {error}"));
        assert_eq!(contents, b"host", "apply failed: {error}");
    }

    #[rstest::rstest]
    #[case::during_publication(false)]
    #[case::during_batch_scan(true)]
    fn concurrent_host_edit_to_earlier_leaf_blocks_commit_and_view_switch(
        #[case] during_scan: bool,
    ) {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let target = record.target.clone();
        let selection = ApplySelection {
            paths: vec!["a".into(), "b".into()],
            ..Default::default()
        };
        let changed = target.join("a");
        let edit = changed.clone();
        let hook = if during_scan {
            &AFTER_BATCH_SCAN
        } else {
            &BEFORE_BATCH_CHECK
        };
        hook.with(|hook| {
            hook.set(Some(Box::new(move || {
                assert_eq!(fs::read(&edit).unwrap(), b"staged-a");
                fs::write(edit, b"host").unwrap();
            })))
        });
        let result = apply_overlay_selected(&mut record, std::slice::from_ref(&target), &selection);
        assert_eq!(fs::read(&changed).unwrap(), b"host");
        assert!(result.is_err());
        assert_eq!(
            load_apply_records(&record.stage_dir).unwrap()[0].state,
            ApplyRecordState::Prepared
        );
        assert_eq!(
            fs::read(record.upper.path().join("a")).unwrap(),
            b"staged-a"
        );
        assert_eq!(
            fs::read(record.upper.path().join("b")).unwrap(),
            b"staged-b"
        );
        assert!(recover_pending_applies(&mut record, std::slice::from_ref(&target)).is_err());
        assert_eq!(fs::read(&changed).unwrap(), b"host");
        fs::write(changed, b"old-a").unwrap();
        recover_pending_applies(&mut record, &[target]).unwrap();
        assert_eq!(record.state, OverlayState::Staged);
        assert_eq!(
            fs::read(record.upper.path().join("keep")).unwrap(),
            b"staged-keep"
        );
    }

    #[test]
    fn apply_rechecks_a_remaining_file_after_another_file_is_published() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&upper).unwrap();
        for name in ["a", "b"] {
            fs::write(target.join(name), b"original").unwrap();
            fs::write(upper.join(name), b"staged").unwrap();
        }
        let record = late_conflict_record(&target, &upper);
        let preimages = ["a", "b"].map(|name| PathPreimage {
            path: name.as_bytes().to_vec(),
            state: fingerprint_at(&target, Path::new(name)).unwrap(),
        });
        let index = preimages.iter().map(|p| (p.relative_path(), p)).collect();
        validate_target_preimages(&record, &preimages, &[], false).unwrap();
        let selected = [PathBuf::from("a"), PathBuf::from("b")].into();
        let mut injected = None;
        let error = apply_selected_directory_checked(
            Publication::Immediate("test"),
            &upper,
            &target,
            Path::new(""),
            &selected,
            &mut HashMap::new(),
            &mut |path, recursive| {
                if !path.as_os_str().is_empty()
                    && ["a", "b"]
                        .iter()
                        .any(|name| fs::read(target.join(name)).unwrap() == b"staged")
                {
                    fs::write(target.join(path), b"late host edit").unwrap();
                    injected = Some(path.to_path_buf());
                }
                validate_target_path(&record, &index, &[], false, path, recursive)
            },
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("target changed after staging"),
            "{error}"
        );
        assert_eq!(
            fs::read(target.join(injected.unwrap())).unwrap(),
            b"late host edit"
        );
        assert_eq!(
            ["a", "b"]
                .iter()
                .filter(|name| fs::read(target.join(name)).unwrap() == b"staged")
                .count(),
            1
        );
        for name in ["a", "b"] {
            assert_eq!(fs::read(upper.join(name)).unwrap(), b"staged");
        }
        assert!(fs::read_dir(&target).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .as_bytes()
                .starts_with(b".pvisor-apply-")
        }));
    }

    #[test]
    fn apply_rechecks_a_delete_after_preflight() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&upper).unwrap();
        fs::write(target.join("file"), b"original").unwrap();
        fs::write(upper.join(".wh.file"), b"").unwrap();
        let record = late_conflict_record(&target, &upper);
        let preimage = PathPreimage {
            path: b"file".to_vec(),
            state: fingerprint_at(&target, Path::new("file")).unwrap(),
        };
        validate_target_preimages(&record, std::slice::from_ref(&preimage), &[], false).unwrap();
        fs::write(target.join("file"), b"late host edit").unwrap();
        let index = [(PathBuf::from("file"), &preimage)].into();
        let error = apply_selected_directory_checked(
            Publication::Immediate("test"),
            &upper,
            &target,
            Path::new(""),
            &[PathBuf::from("file")].into(),
            &mut HashMap::new(),
            &mut |path, recursive| {
                validate_target_path(&record, &index, &[], false, path, recursive)
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("target changed after staging"));
        assert_eq!(fs::read(target.join("file")).unwrap(), b"late host edit");
        assert!(upper.join(".wh.file").is_file());
    }

    #[test]
    fn apply_preserves_directory_permissions_changed_during_child_publication() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&upper).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(upper.join("file"), b"staged").unwrap();
        fs::write(upper.join(crate::ROOT_METADATA_NAME), b"").unwrap();
        let selected = [PathBuf::new(), PathBuf::from("file")].into();
        let error = apply_selected_directory_checked(
            Publication::Immediate("test"),
            &upper,
            &target,
            Path::new(""),
            &selected,
            &mut HashMap::new(),
            &mut |path, _| {
                if path == Path::new("file") {
                    fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap();
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("target changed after staging"),
            "{error}"
        );
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o750);
        assert_eq!(fs::read(upper.join("file")).unwrap(), b"staged");
    }

    #[rstest::rstest]
    fn replacement_parent_rebound_during_install_keeps_host_tree() {
        let tmp = tempdir().unwrap();
        let root = File::open(tmp.path()).unwrap();
        let parent = tmp.path().join("p");
        let staged = tmp.path().join("staged");
        let destination = parent.join("entry");
        fs::create_dir(&parent).unwrap();
        fs::create_dir(&staged).unwrap();
        let result = ReplacementParents::default().rename(&parent, |held| {
            fs::rename(&parent, tmp.path().join("previous"))?;
            fs::create_dir(&parent)?;
            move_leaf(&root, &staged, held, &destination).map_err(Into::into)
        });
        assert!(result.is_err());
        assert!(!destination.exists());
        assert!(tmp.path().join("previous/entry").is_dir());
    }

    #[rstest::rstest]
    #[case::timestamp(false)]
    #[case::same_time_new_inode(true)]
    fn replacement_parent_rejects_late_changes(#[case] rebind: bool) {
        let tmp = tempdir().unwrap();
        let parent = tmp.path().join("p");
        fs::create_dir_all(parent.join("old")).unwrap();
        let mut parents = ReplacementParents::default();
        parents
            .rename(&parent, |held| {
                move_leaf(
                    held,
                    Path::new("old"),
                    &File::open(tmp.path())?,
                    Path::new("backup"),
                )
                .map_err(Into::into)
            })
            .unwrap();
        assert!(parents.check(&parent).unwrap());
        let modified = if rebind {
            let modified = fs::metadata(&parent).unwrap().modified().unwrap();
            fs::rename(&parent, tmp.path().join("original")).unwrap();
            fs::create_dir(&parent).unwrap();
            modified
        } else {
            std::time::UNIX_EPOCH
        };
        File::open(&parent).unwrap().set_modified(modified).unwrap();
        assert!(parents.check(&parent).is_err());
        assert!(tmp.path().join("backup").is_dir());
    }

    #[rstest::rstest]
    #[case::first_apply(false)]
    #[case::recovery(true)]
    fn prepared_nested_delete_rechecks_parent_after_its_own_rename(#[case] recovery: bool) {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir_all(target.join("p/old")).unwrap();
        fs::create_dir_all(upper.join("p")).unwrap();
        fs::write(upper.join("p/.wh.old"), b"").unwrap();
        File::open(target.join("p"))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        let record = late_conflict_record(&target, &upper);
        let changes = overlay_changes(&record, std::slice::from_ref(&target)).unwrap();
        let preimages = ["p", "p/old"].map(|name| PathPreimage {
            path: name.as_bytes().to_vec(),
            state: fingerprint_at(&target, Path::new(name)).unwrap(),
        });
        if recovery {
            install_replacements(
                Batch {
                    record: &record,
                    id: "nested",
                },
                false,
                &changes,
                &[PathBuf::from("p/old")].into(),
                &preimages,
                &mut HashMap::new(),
                &mut ReplacementParents::default(),
            )
            .unwrap();
        }
        let persisted = apply_prepared_target(
            &record,
            &[PathBuf::from("p/old")].into(),
            &preimages,
            &changes,
            &ApplySelection::default(),
            recovery,
            ApplyTarget {
                apply_id: "nested",
                kind: ApplyTargetKind::Directory,
            },
        )
        .unwrap();
        assert!(!target.join("p/old").exists());
        assert_eq!(
            persisted[0].state,
            fingerprint_at(&target, Path::new("p")).unwrap()
        );
    }

    #[rstest::rstest]
    fn nested_directory_backup_only_advances_its_own_parent_time(
        #[values(false, true)] compact: bool,
        #[values(false, true)] conflict: bool,
    ) {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let parent = target.join("p");
        let upper = tmp.path().join("upper");
        let mut record = late_conflict_record(&target, &upper);
        fs::create_dir_all(parent.join("old")).unwrap();
        fs::create_dir(parent.join("other")).unwrap();
        fs::write(parent.join("keep"), b"untouched").unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        File::open(&parent)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        let journal = record.stage_dir.join("preimages");
        fs::create_dir(&upper).unwrap();
        let core = OverlayCore::new_with_exclusions_and_preimages(
            vec![target.clone()],
            upper.clone(),
            None,
            vec![],
            Some(journal),
        )
        .unwrap();
        let core = if compact {
            core.with_compact_preimages().unwrap()
        } else {
            core
        };
        core.observe_read(Path::new("p")).unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(upper.join("p"))
            .unwrap();
        core.remove(Path::new("p/old"), true).unwrap();
        core.remove(Path::new("p/other"), true).unwrap();
        drop(core);
        seal_fixture(&record);
        if conflict {
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o750)).unwrap();
            let error = apply_overlay(&mut record).unwrap_err();
            assert!(
                error.to_string().contains("target changed after staging"),
                "{error}"
            );
            assert!(parent.join("old").is_dir() && parent.join("other").is_dir());
            assert!(load_apply_records(&record.stage_dir).unwrap().is_empty());
        } else {
            apply_overlay(&mut record).unwrap();
            assert!(!parent.join("old").exists() && !parent.join("other").exists());
            let ledger = load_apply_records(&record.stage_dir).unwrap();
            assert_eq!(ledger.len(), 1);
            assert_eq!(ledger[0].state, ApplyRecordState::Committed);
        }
        assert_eq!(fs::read(parent.join("keep")).unwrap(), b"untouched");
    }

    fn tree_stage(root: &Path, old_dir: bool, new_dir: bool) -> OverlayRecord {
        let record = late_conflict_record(&root.join("target"), &root.join("upper"));
        fs::create_dir(&record.target).unwrap();
        let entry = record.target.join("entry");
        if old_dir {
            fs::create_dir_all(entry.join("old")).unwrap();
            fs::write(entry.join("old/file"), b"prior").unwrap();
        } else {
            fs::write(entry, b"prior").unwrap();
        }
        let core = OverlayCore::new_with_exclusions_and_preimages(
            vec![record.target.clone()],
            record.upper.path().to_owned(),
            None,
            vec![],
            Some(record.stage_dir.join("preimages")),
        )
        .unwrap();
        if old_dir {
            core.remove(Path::new("entry/old/file"), false).unwrap();
            core.remove(Path::new("entry/old"), true).unwrap();
        }
        core.remove(Path::new("entry"), old_dir).unwrap();
        let file = if new_dir {
            core.create_dir(Path::new("entry"), 0o755).unwrap();
            core.create_dir(Path::new("entry/new"), 0o755).unwrap();
            "entry/new/file"
        } else {
            "entry"
        };
        let mut f = core
            .create_file(Path::new(file), 0o644, libc::O_WRONLY)
            .unwrap();
        io::Write::write_all(&mut f, b"candidate").unwrap();
        drop(f);
        if !old_dir && new_dir {
            core.hard_link(Path::new(file), Path::new("alias")).unwrap();
        }
        drop(core);
        seal_fixture(&record);
        write_overlay_record(&record).unwrap();
        record
    }

    #[rstest::rstest]
    #[case::directory(true, true)]
    #[case::file_to_directory(false, true)]
    #[case::directory_to_file(true, false)]
    fn tree_exchange_survives_process_death(#[case] old_dir: bool, #[case] new_dir: bool) {
        if let Some(step) = crash_process::child() {
            let mut record = load_overlay_record(Path::new("stage")).unwrap();
            if step == "recover" {
                let target = record.target.clone();
                recover_pending_applies(&mut record, &[target]).unwrap();
            } else {
                apply_overlay(&mut record).unwrap();
            }
            return;
        }
        for step in [
            "tree-built",
            "tree-ready",
            "tree-exchanged",
            "tree-synced",
            "target-applied",
            "tree-retired",
        ] {
            let tmp = tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let mut record = tree_stage(&root, old_dir, new_dir);
            let target = record.target.join("entry");
            let new = if new_dir {
                target.join("new/file")
            } else {
                target.clone()
            };
            let old = if old_dir {
                target.join("old/file")
            } else {
                target.clone()
            };
            crash_process::run(&root, step, true);
            assert!(target.exists(), "{step}: live name is missing");
            let before_exchange = matches!(step, "tree-built" | "tree-ready");
            if before_exchange {
                assert_eq!(fs::read(old).unwrap(), b"prior");
            } else {
                assert_eq!(fs::read(&new).unwrap(), b"candidate");
                assert!(!target.join("old").exists());
            }
            let installed = fs::symlink_metadata(&target).unwrap().ino();
            if matches!(step, "tree-ready" | "tree-exchanged" | "tree-synced") {
                let lower = record.target.clone();
                if old_dir && step == "tree-exchanged" {
                    record.access_policy =
                        crate::FileAccessPolicy::new(vec!["entry/old/file".into()], vec![])
                            .unwrap();
                    let before = tree_observation(&root);
                    let error = recover_pending_applies(&mut record, std::slice::from_ref(&lower))
                        .unwrap_err();
                    assert!(error.to_string().contains("protected path"), "{error}");
                    assert_eq!(tree_observation(&root), before);
                    record.access_policy = Default::default();
                }
                for entry in [&target, &retained_tree(&record)] {
                    let held = root.join("held");
                    fs::rename(entry, &held).unwrap();
                    for replace in [false, true] {
                        if replace {
                            fs::create_dir(entry).unwrap();
                            fs::write(entry.join("winner"), b"external").unwrap();
                        }
                        let before = tree_observation(&root);
                        assert!(
                            recover_pending_applies(&mut record, std::slice::from_ref(&lower))
                                .is_err()
                        );
                        assert_eq!(tree_observation(&root), before);
                    }
                    fs::remove_dir_all(entry).unwrap();
                    fs::rename(held, entry).unwrap();
                }
            }
            let expected = if matches!(step, "target-applied" | "tree-retired") {
                fs::write(&new, b"later edit").unwrap();
                b"later edit".as_slice()
            } else {
                b"candidate".as_slice()
            };
            for _ in 0..2 {
                crash_process::run(&root, "recover", false);
                assert_eq!(fs::read(&new).unwrap(), expected);
                if !old_dir && new_dir {
                    assert_eq!(
                        fs::metadata(record.target.join("alias")).unwrap().ino(),
                        fs::metadata(&new).unwrap().ino()
                    );
                }
                if !before_exchange {
                    assert_eq!(fs::symlink_metadata(&target).unwrap().ino(), installed);
                }
            }
            assert_eq!(
                load_overlay_record(&record.stage_dir).unwrap().state,
                OverlayState::Applied
            );
        }
    }

    fn retained_tree(record: &OverlayRecord) -> PathBuf {
        let id = &load_apply_records(&record.stage_dir).unwrap()[0].apply_id;
        let backup = apply_backup_dir(record, id).unwrap();
        fs::read_dir(backup)
            .unwrap()
            .map(|e| e.unwrap().path().join("original"))
            .find(|p| p.exists())
            .unwrap()
    }

    #[rstest::rstest]
    #[case::changed_descendant(false)]
    #[case::second_writer(true)]
    fn tree_exchange_compensates_only_over_its_own_candidate(#[case] second: bool) {
        let tmp = tempdir().unwrap();
        let mut record = tree_stage(tmp.path(), true, true);
        let entry = record.target.join("entry");
        let old = entry.join("old/file");
        publication::BEFORE_TREE_EXCHANGE.set(Some(Box::new(move || {
            fs::write(old, b"first host edit").unwrap();
        })));
        if second {
            let new = entry.join("new/file");
            publication::AFTER_EXCHANGE.set(Some(Box::new(move || {
                fs::write(new, b"second host edit").unwrap();
            })));
        }
        assert!(apply_overlay(&mut record).is_err());
        let retained = retained_tree(&record);
        if second {
            assert_eq!(
                fs::read(entry.join("new/file")).unwrap(),
                b"second host edit"
            );
            assert_eq!(
                fs::read(retained.join("old/file")).unwrap(),
                b"first host edit"
            );
        } else {
            assert_eq!(
                fs::read(entry.join("old/file")).unwrap(),
                b"first host edit"
            );
            assert_eq!(fs::read(retained.join("new/file")).unwrap(), b"candidate");
        }
        let target = record.target.clone();
        let snapshot = tree_observation(tmp.path());
        assert!(recover_pending_applies(&mut record, &[target]).is_err());
        assert_eq!(tree_observation(tmp.path()), snapshot);
    }

    #[rstest::rstest]
    #[case::added_child(false)]
    #[case::rebound_child(true)]
    fn tree_exchange_detects_same_timestamp_namespace_changes(#[case] rebind: bool) {
        let tmp = tempdir().unwrap();
        let mut record = tree_stage(tmp.path(), true, true);
        let parent = record.target.join("entry/new");
        let dir = parent.clone();
        AFTER_BATCH_SCAN.set(Some(Box::new(move || {
            let time = fs::metadata(&dir).unwrap().modified().unwrap();
            if rebind {
                let file = dir.join("file");
                let duplicate = dir.join("duplicate");
                fs::copy(&file, &duplicate).unwrap();
                copy_host_metadata(&file, &duplicate).unwrap();
                fs::rename(duplicate, file).unwrap();
            } else {
                fs::write(dir.join("unplanned"), b"external").unwrap();
            }
            File::open(dir).unwrap().set_modified(time).unwrap();
        })));
        assert!(apply_overlay(&mut record).is_err());
        assert_eq!(
            fs::read(retained_tree(&record).join("old/file")).unwrap(),
            b"prior"
        );
        let before = tree_observation(tmp.path());
        let target = record.target.clone();
        assert!(recover_pending_applies(&mut record, &[target]).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[rstest::rstest]
    fn tree_exchange_rejects_unrecorded_descendant_despite_restored_mtime() {
        let tmp = tempdir().unwrap();
        let mut record = tree_stage(tmp.path(), true, true);
        let dir = record.target.join("entry/old");
        let time = fs::metadata(&dir).unwrap().modified().unwrap();
        fs::write(dir.join("host"), b"concurrent").unwrap();
        File::open(&dir).unwrap().set_modified(time).unwrap();
        assert!(apply_overlay(&mut record).is_err());
        assert_eq!(fs::read(dir.join("host")).unwrap(), b"concurrent");
        assert!(load_apply_records(&record.stage_dir).unwrap().is_empty());
    }

    #[rstest::rstest]
    fn tree_exchange_retains_old_descriptor_writes_before_commit() {
        use std::os::unix::fs::FileExt;
        let tmp = tempdir().unwrap();
        let mut record = tree_stage(tmp.path(), true, false);
        let writer = File::options()
            .write(true)
            .open(record.target.join("entry/old/file"))
            .unwrap();
        AFTER_BATCH_SCAN.set(Some(Box::new(move || {
            writer.write_all_at(b"late write", 0).unwrap()
        })));
        assert!(apply_overlay(&mut record).is_err());
        let retained = retained_tree(&record).join("old/file");
        assert_eq!(fs::read(&retained).unwrap(), b"late write");
        assert_eq!(fs::read(record.target.join("entry")).unwrap(), b"candidate");
        let target = record.target.clone();
        assert!(recover_pending_applies(&mut record, &[target]).is_err());
        assert_eq!(fs::read(retained).unwrap(), b"late write");
    }

    #[test]
    fn tree_exchange_committed_cleanup_preserves_late_old_descriptor_writes() {
        use std::os::unix::fs::FileExt;
        if crash_process::child().is_some() {
            let mut record = load_overlay_record(Path::new("stage")).unwrap();
            apply_overlay(&mut record).unwrap();
            return;
        }
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let record = tree_stage(&root, true, true);
        let writer = File::options()
            .write(true)
            .open(record.target.join("entry/old/file"))
            .unwrap();
        crash_process::run(&root, "committed", true);
        writer.write_all_at(b"late write", 0).unwrap();
        let retained = retained_tree(&record).join("old/file");
        let target = record.target.clone();
        let mut reopened = load_overlay_record(&record.stage_dir).unwrap();
        for _ in 0..2 {
            let error =
                recover_pending_applies(&mut reopened, std::slice::from_ref(&target)).unwrap_err();
            assert!(error.to_string().contains("target changed"), "{error}");
            assert_eq!(fs::read(&retained).unwrap(), b"late write");
            assert_eq!(
                fs::read(target.join("entry/new/file")).unwrap(),
                b"candidate"
            );
        }
    }

    #[test]
    fn interrupted_directory_replacement_preserves_the_recorded_original() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir_all(target.join("replaced")).unwrap();
        fs::write(target.join("replaced/old"), b"original").unwrap();
        fs::create_dir_all(upper.join("replaced")).unwrap();
        fs::write(upper.join("replaced").join(OPAQUE_WHITEOUT), b"").unwrap();
        fs::write(upper.join("replaced/new"), b"desired").unwrap();
        let record = OverlayRecord {
            id: "backup-check".into(),
            generation: 0,
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper,
                work_dir: tmp.path().join("work"),
            },
            merged_dir: tmp.path().join("merged"),
            stage_dir: tmp.path().join("stage"),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        let changes = overlay_changes(&record, std::slice::from_ref(&target)).unwrap();
        let preimages = vec![
            PathPreimage {
                path: b"replaced".to_vec(),
                state: fingerprint_at(&target, Path::new("replaced")).unwrap(),
            },
            PathPreimage {
                path: b"replaced/old".to_vec(),
                state: fingerprint_at(&target, Path::new("replaced/old")).unwrap(),
            },
        ];
        let backup = apply_backup_dir(&record, "interrupted").unwrap();
        open_backup_dir(&backup).unwrap();
        assert_eq!(fs::read(target.join("replaced/old")).unwrap(), b"original");
        let unfinished = apply_backup_dir(&record, "interrupted")
            .unwrap()
            .join(format!("{}.new", path_digest(Path::new("replaced"))));
        fs::create_dir(&unfinished).unwrap();
        fs::write(unfinished.join("partial"), b"partial").unwrap();
        let selected = changes.iter().map(ChangeEntry::relative_path).collect();
        install_replacements(
            Batch {
                record: &record,
                id: "interrupted",
            },
            false,
            &changes,
            &selected,
            &preimages,
            &mut HashMap::new(),
            &mut ReplacementParents::default(),
        )
        .unwrap();
        let retained = publication::tree_claim(&backup, Path::new("replaced")).join("original/old");
        assert_eq!(fs::read(retained).unwrap(), b"original");
        assert_eq!(fs::read(target.join("replaced/new")).unwrap(), b"desired");
        assert!(!target.join("replaced/partial").exists());
        assert!(!target.join("replaced/old").exists());
        install_replacements(
            Batch {
                record: &record,
                id: "interrupted",
            },
            false,
            &changes,
            &selected,
            &preimages,
            &mut HashMap::new(),
            &mut ReplacementParents::default(),
        )
        .unwrap();
        fs::write(target.join("replaced/external"), b"do not overwrite").unwrap();
        assert!(
            install_replacements(
                Batch {
                    record: &record,
                    id: "interrupted"
                },
                false,
                &changes,
                &selected,
                &preimages,
                &mut HashMap::new(),
                &mut ReplacementParents::default(),
            )
            .is_err()
        );
        assert_eq!(
            fs::read(target.join("replaced/external")).unwrap(),
            b"do not overwrite"
        );
        cleanup_apply_backups(&record, "interrupted", ApplyTargetKind::Directory).unwrap();
    }
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn apply_copies_and_honors_whiteout() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir_all(target.join("keep")).unwrap();
        fs::write(target.join("keep/a.txt"), b"old").unwrap();
        fs::write(target.join("gone.txt"), b"x").unwrap();
        fs::create_dir_all(upper.join("keep")).unwrap();
        fs::write(upper.join("keep/a.txt"), b"new").unwrap();
        fs::write(upper.join("keep/b.txt"), b"added").unwrap();
        fs::write(upper.join(".wh.gone.txt"), b"").unwrap();

        let work = tmp.path().join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("scratch"), b"temporary").unwrap();
        let mut rec = OverlayRecord {
            id: "t".into(),
            generation: 0,
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper.clone(),
                work_dir: work.clone(),
            },
            merged_dir: tmp.path().join("merged"),
            stage_dir: tmp.path().to_path_buf(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        seal_manual_fixture(&rec);
        apply_overlay(&mut rec).unwrap();
        assert_eq!(
            fs::read_to_string(target.join("keep/a.txt")).unwrap(),
            "new"
        );
        assert_eq!(
            fs::read_to_string(target.join("keep/b.txt")).unwrap(),
            "added"
        );
        assert!(!target.join("gone.txt").exists());
        assert_eq!(rec.state, OverlayState::Applied);
        assert!(!upper.exists());
        assert!(!work.exists());
        assert!(tmp.path().join(META_FILENAME).is_file());
    }

    #[rstest::rstest]
    fn selective_apply_retains_pending_changes_and_can_repeat(
        #[values(false, true)] compact: bool,
        #[values(false, true)] interrupt: bool,
    ) {
        let selection = ApplySelection {
            paths: vec!["src/a.txt".into()],
            ..ApplySelection::default()
        };
        if crash_process::child().is_some() {
            let mut record = load_overlay_record(Path::new("stage")).unwrap();
            let target = record.target.clone();
            apply_overlay_selected(&mut record, &[target], &selection).unwrap();
            return;
        }
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let stage = tmp.path().join("stage");
        let upper = stage.join("upper");
        fs::create_dir_all(target.join("src")).unwrap();
        fs::write(target.join("src/a.txt"), b"old-a").unwrap();
        fs::write(target.join("src/b.txt"), b"old-b").unwrap();
        fs::write(target.join("gone.txt"), b"old-gone").unwrap();
        let core = crate::OverlayCore::new_with_exclusions_and_preimages(
            vec![target.clone()],
            upper.clone(),
            Some(stage.join("work")),
            Vec::new(),
            Some(stage.join("preimages")),
        )
        .unwrap();
        let core = if compact {
            core.with_compact_preimages().unwrap()
        } else {
            core
        };
        fs::write(core.copy_up(Path::new("src/a.txt")).unwrap(), b"new-a").unwrap();
        fs::write(core.copy_up(Path::new("src/b.txt")).unwrap(), b"new-b").unwrap();
        core.remove(Path::new("gone.txt"), false).unwrap();
        drop(core);
        let mut record = OverlayRecord {
            generation: 0,
            id: "selective".into(),
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper.clone(),
                work_dir: stage.join("work"),
            },
            merged_dir: stage.join("merged"),
            stage_dir: stage.clone(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };

        seal_fixture(&record);
        let first_remaining = if interrupt {
            write_overlay_record(&record).unwrap();
            crash_process::run(tmp.path(), "before-commit", true);
            record = load_overlay_record(&stage).unwrap();
            assert_eq!(
                load_apply_records(&stage).unwrap()[0].state,
                ApplyRecordState::TargetApplied
            );
            overlay_changes(&record, std::slice::from_ref(&target)).unwrap()
        } else {
            let first =
                apply_overlay_selected(&mut record, std::slice::from_ref(&target), &selection)
                    .unwrap();
            assert!(mark_apply_target_applied(&record, &first.apply_id, vec![]).is_err());
            first.remaining
        };
        assert_eq!(fs::read(target.join("src/a.txt")).unwrap(), b"new-a");
        assert_eq!(fs::read(target.join("src/b.txt")).unwrap(), b"old-b");
        assert!(target.join("gone.txt").exists());
        assert_eq!(record.state, OverlayState::Staged);
        assert!(
            first_remaining
                .iter()
                .any(|change| change.path == "src/b.txt")
        );
        assert!(upper.join("src/b.txt").is_file());
        assert!(upper.join(".wh.gone.txt").is_file());

        // Recovery must retain the shared parent's original permissions.
        let permissions = fs::metadata(target.join("src")).unwrap().permissions();
        fs::set_permissions(
            target.join("src"),
            fs::Permissions::from_mode(permissions.mode() ^ 0o020),
        )
        .unwrap();
        recover_pending_applies(&mut record, std::slice::from_ref(&target)).unwrap();
        let error = apply_overlay_selected(
            &mut record,
            std::slice::from_ref(&target),
            &ApplySelection {
                paths: vec!["src/b.txt".into()],
                ..ApplySelection::default()
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("target changed after staging"));
        fs::set_permissions(target.join("src"), permissions).unwrap();

        apply_overlay_selected(
            &mut record,
            std::slice::from_ref(&target),
            &ApplySelection {
                paths: vec!["gone.txt".into()],
                ..ApplySelection::default()
            },
        )
        .unwrap();
        assert!(!target.join("gone.txt").exists());
        assert_eq!(record.state, OverlayState::Staged);

        let final_apply = apply_overlay_selected(
            &mut record,
            std::slice::from_ref(&target),
            &ApplySelection {
                paths: vec!["src".into()],
                ..ApplySelection::default()
            },
        )
        .unwrap();
        assert_eq!(fs::read(target.join("src/b.txt")).unwrap(), b"new-b");
        assert!(final_apply.remaining.is_empty());
        assert_eq!(record.state, OverlayState::Applied);
        assert!(!upper.exists());

        let ledger = load_apply_records(&stage).unwrap();
        assert_eq!(ledger.len(), 3);
        assert!(
            ledger
                .iter()
                .all(|record| record.state == ApplyRecordState::Committed)
        );
        assert_eq!(ledger[0].remaining_changes, first_remaining.len());
        assert_eq!(ledger[2].remaining_changes, 0);
    }

    #[test]
    fn directory_replacement_checks_descendants_and_recovers_after_mutation() {
        for (operation, compact) in ["delete", "rename", "replace", "opaque"]
            .into_iter()
            .flat_map(|operation| [false, true].map(|compact| (operation, compact)))
        {
            let tmp = tempdir().unwrap();
            let target = tmp.path().join("target");
            let stage = tmp.path().join("stage");
            let upper = stage.join("upper");
            fs::create_dir_all(target.join("dir/nested")).unwrap();
            fs::write(target.join("dir/nested/file"), b"original").unwrap();
            let core = crate::OverlayCore::new_with_exclusions_and_preimages(
                vec![target.clone()],
                upper.clone(),
                Some(stage.join("work")),
                Vec::new(),
                Some(stage.join("preimages")),
            )
            .unwrap();
            let core = if compact {
                core.with_compact_preimages().unwrap()
            } else {
                core
            };
            if operation == "rename" {
                core.rename(Path::new("dir"), Path::new("moved"), false)
                    .unwrap();
            } else {
                core.remove(Path::new("dir/nested/file"), false).unwrap();
                core.remove(Path::new("dir/nested"), true).unwrap();
                core.remove(Path::new("dir"), true).unwrap();
                if operation == "replace" {
                    core.create_file(Path::new("dir"), 0o600, libc::O_WRONLY)
                        .unwrap();
                } else if operation == "opaque" {
                    core.create_dir(Path::new("dir"), 0o700).unwrap();
                }
            }
            let mut record = OverlayRecord {
                id: operation.into(),
                generation: 0,
                target: target.clone(),
                baseline_lower: None,
                upper: OverlayUpper {
                    upper_dir: upper.clone(),
                    work_dir: stage.join("work"),
                },
                merged_dir: stage.join("merged"),
                stage_dir: stage.clone(),
                excluded_paths: Vec::new(),
                access_policy: Default::default(),
                auto_apply: false,
                auto_discard: false,
                protect_target: false,
                state: OverlayState::Staged,
            };
            drop(core);
            seal_fixture(&record);
            fs::write(target.join("dir/nested/file"), b"concurrent").unwrap();
            let error = apply_overlay(&mut record).unwrap_err();
            assert!(
                error.to_string().contains("target changed after staging"),
                "{operation}: {error}"
            );
            assert_eq!(
                fs::read(target.join("dir/nested/file")).unwrap(),
                b"concurrent"
            );
            assert!(load_apply_records(&stage).unwrap().is_empty());

            fs::write(target.join("dir/nested/file"), b"original").unwrap();
            let plan = plan_overlay_apply(
                &record,
                std::slice::from_ref(&target),
                &ApplySelection::default(),
            )
            .unwrap();
            let preimages =
                prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
            append_apply_record(
                &record,
                ApplyRecord {
                    schema_version: APPLY_LEDGER_SCHEMA_VERSION,
                    apply_id: "recovery".into(),
                    created_at_unix_ms: 0,
                    overlay_id: record.id.clone(),
                    overlay_generation: 0,
                    target: target.clone(),
                    selection: ApplySelection::default(),
                    changes: plan.selected.clone(),
                    planned_paths: plan.selected_paths.iter().cloned().collect(),
                    preimages: preimages.clone(),
                    state: ApplyRecordState::Prepared,
                    remaining_changes: 0,
                },
            )
            .unwrap();
            // Crash after writing the target, before recording TargetApplied.
            apply_prepared_target(
                &record,
                &plan.selected_paths,
                &preimages,
                &plan.selected,
                &ApplySelection::default(),
                false,
                ApplyTarget {
                    apply_id: "recovery",
                    kind: ApplyTargetKind::Directory,
                },
            )
            .unwrap();
            recover_pending_applies(&mut record, std::slice::from_ref(&target))
                .unwrap_or_else(|e| panic!("{operation}: {e}"));
            assert_eq!(record.state, OverlayState::Applied, "{operation}");
            assert!(
                fs::read_dir(&target).unwrap().all(|e| !e
                    .unwrap()
                    .file_name()
                    .as_bytes()
                    .starts_with(b".pvisor-claim-")),
                "{operation}"
            );
            assert!(
                load_preimages(&stage.join("preimages")).unwrap().is_empty(),
                "{operation}"
            );
            assert!(!target.join("dir/nested/file").exists());
            if operation == "rename" {
                assert_eq!(
                    fs::read(target.join("moved/nested/file")).unwrap(),
                    b"original"
                );
            }
        }
    }

    #[test]
    fn applied_directory_descendants_can_be_modified_in_a_new_generation() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let stage = tmp.path().join("stage");
        let upper = stage.join("upper");
        fs::create_dir_all(target.join("dir/nested")).unwrap();
        fs::write(target.join("dir/nested/file"), b"original").unwrap();
        let create_core = || {
            crate::OverlayCore::new_with_exclusions_and_preimages(
                vec![target.clone()],
                upper.clone(),
                Some(stage.join("work")),
                Vec::new(),
                Some(stage.join("preimages")),
            )
            .unwrap()
        };
        let core = create_core();
        core.remove(Path::new("dir/nested/file"), false).unwrap();
        core.remove(Path::new("dir/nested"), true).unwrap();
        core.remove(Path::new("dir"), true).unwrap();
        let mut record = OverlayRecord {
            id: "reuse".into(),
            generation: 0,
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper.clone(),
                work_dir: stage.join("work"),
            },
            merged_dir: stage.join("merged"),
            stage_dir: stage.clone(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        drop(core);
        seal_fixture(&record);
        apply_overlay(&mut record).unwrap();
        fs::create_dir_all(target.join("dir/nested")).unwrap();
        fs::write(target.join("dir/nested/file"), b"new-baseline").unwrap();
        record.generation += 1;
        record.state = OverlayState::Staged;
        crate::stage::resume(
            &record.stage_dir.join("preimages"),
            crate::stage::StageDurability::Strict,
            crate::stage::StageRecording::On,
        )
        .unwrap();
        let core = create_core();
        fs::write(
            core.copy_up(Path::new("dir/nested/file")).unwrap(),
            b"second-change",
        )
        .unwrap();
        drop(core);
        seal_fixture(&record);
        apply_overlay(&mut record).unwrap();
        assert_eq!(
            fs::read(target.join("dir/nested/file")).unwrap(),
            b"second-change"
        );
    }

    #[test]
    fn apply_preserves_symlinked_target_roots_and_rejects_unsafe_locks() {
        use std::os::unix::fs::symlink;
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let alias = tmp.path().join("alias");
        let upper = tmp.path().join("upper");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&upper).unwrap();
        fs::write(upper.join("file"), b"new").unwrap();
        symlink(&target, &alias).unwrap();
        apply_selected_upper(&upper, &alias, &BTreeSet::from([PathBuf::from("file")])).unwrap();
        assert!(fs::symlink_metadata(&alias).unwrap().is_symlink());
        assert_eq!(fs::read(target.join("file")).unwrap(), b"new");
        let locks = tmp.path().join("locks");
        symlink(&target, &locks).unwrap();
        assert!(TargetApplyLock::acquire_in(&target, &locks).is_err());
        fs::remove_file(&locks).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&locks).unwrap();
        let lock = locks.join(format!(
            "{}.lock",
            path_digest(&target.canonicalize().unwrap())
        ));
        symlink(target.join("file"), &lock).unwrap();
        assert!(TargetApplyLock::acquire_in(&target, &locks).is_err());
        assert_eq!(fs::read(target.join("file")).unwrap(), b"new");
        fs::remove_file(&lock).unwrap();
        fs::write(&lock, b"").unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(TargetApplyLock::acquire_in(&target, &locks).is_ok());
        fs::set_permissions(&locks, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(TargetApplyLock::acquire_in(&target, &locks).is_err());
    }

    #[rstest::rstest]
    #[case::same("target", "target", true)]
    #[case::parent_first("target", "target/child", true)]
    #[case::child_first("target/child", "target", true)]
    #[case::siblings("target/child", "target/sibling", false)]
    fn target_lock_is_shared_across_tmpdirs(
        #[case] owner: &str,
        #[case] contender: &str,
        #[case] blocked: bool,
    ) {
        const TARGET: &str = "PVISOR_APPLY_LOCK_TEST_TARGET";
        if let Some(target) = std::env::var_os(TARGET) {
            let target = PathBuf::from(target);
            fs::write(target.join("waiting"), b"").unwrap();
            let _lock = TargetApplyLock::acquire(&target).unwrap();
            fs::write(target.join("acquired"), b"").unwrap();
            return;
        }
        let root = tempdir().unwrap();
        let target = root.path().join(contender);
        let owner = root.path().join(owner);
        let alternate = root.path().join("tmp");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&owner).unwrap();
        fs::create_dir(&alternate).unwrap();
        let lock = TargetApplyLock::acquire(&owner).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(TARGET, &target)
            .env("TMPDIR", &alternate)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !target.join("waiting").exists() {
            if blocked {
                assert!(child.try_wait().unwrap().is_none());
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("child did not reach lock acquisition");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if blocked {
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!target.join("acquired").exists());
            assert!(child.try_wait().unwrap().is_none());
            drop(lock);
        }
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("child did not acquire released lock");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(target.join("acquired").exists());
    }

    #[test]
    fn backup_initialization_failure_never_publishes_partial_ownership() {
        let root = tempdir().unwrap();
        let backup = root.path().join("backup");
        for bytes in [
            None,
            Some(b"partial".as_slice()),
            Some(b"backup".as_slice()),
        ] {
            let error = publish_backup_dir(&backup, |temporary| {
                if let Some(bytes) = bytes {
                    fs::write(temporary.join(".pvisor-owner"), bytes)?;
                }
                Err(io::Error::other("injected initialization/sync failure").into())
            })
            .unwrap_err();
            assert!(error.to_string().contains("injected"));
            assert!(!backup.exists());
        }
        // A crash can leave a private temporary sibling; recovery does not adopt it.
        let abandoned = root.path().join(".pvisor-apply-init-abandoned");
        fs::create_dir(&abandoned).unwrap();
        fs::write(abandoned.join(".pvisor-owner"), b"partial").unwrap();
        open_backup_dir(&backup).unwrap();
        assert_eq!(fs::read(backup.join(".pvisor-owner")).unwrap(), b"backup");
        assert_eq!(
            fs::read(abandoned.join(".pvisor-owner")).unwrap(),
            b"partial"
        );
        open_backup_dir(&backup).unwrap();
        let occupied = root.path().join("occupied");
        fs::DirBuilder::new().mode(0o700).create(&occupied).unwrap();
        assert!(open_backup_dir(&occupied).is_err());
        assert!(!occupied.join(".pvisor-owner").exists());
    }

    #[test]
    fn terminal_publication_before_commit_recovers_at_the_original_generation() {
        for compact in [false, true] {
            let tmp = tempdir().unwrap();
            let target = tmp.path().join("target");
            let upper = tmp.path().join("upper");
            fs::create_dir(&target).unwrap();
            fs::write(target.join("value"), b"old").unwrap();
            let mut record = late_conflict_record(&target, &upper);
            record.generation = 7;
            let core = OverlayCore::new_with_exclusions_and_preimages(
                vec![target.clone()],
                upper.clone(),
                Some(record.upper.work_dir.clone()),
                Vec::new(),
                Some(record.stage_dir.join("preimages")),
            )
            .unwrap();
            let core = if compact {
                core.with_compact_preimages().unwrap()
            } else {
                core
            };
            fs::write(core.copy_up(Path::new("value")).unwrap(), b"new").unwrap();
            drop(core);
            seal_fixture(&record);
            let selection = ApplySelection::default();
            let plan =
                plan_overlay_apply(&record, std::slice::from_ref(&target), &selection).unwrap();
            let preimages =
                prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
            let apply_id = "terminal-before-commit";
            append_apply_record(
                &record,
                ApplyRecord {
                    schema_version: APPLY_LEDGER_SCHEMA_VERSION,
                    apply_id: apply_id.into(),
                    created_at_unix_ms: pvisor_core::unix_now_ms(),
                    overlay_id: record.id.clone(),
                    overlay_generation: record.generation,
                    target: target.clone(),
                    selection,
                    changes: plan.selected.clone(),
                    planned_paths: plan.selected_paths.iter().cloned().collect(),
                    preimages: preimages.clone(),
                    state: ApplyRecordState::Prepared,
                    remaining_changes: 0,
                },
            )
            .unwrap();
            let directories = apply_prepared_target(
                &record,
                &plan.selected_paths,
                &preimages,
                &plan.selected,
                &ApplySelection::default(),
                false,
                ApplyTarget {
                    apply_id,
                    kind: ApplyTargetKind::Directory,
                },
            )
            .unwrap();
            mark_apply_target_applied(&record, apply_id, directories).unwrap();
            complete_target_applied(&mut record, std::slice::from_ref(&target)).unwrap();
            // Stop exactly after overlay.json is Applied, before Committed.
            let mut restarted = load_overlay_record(&record.stage_dir).unwrap();
            assert_eq!(restarted.state, OverlayState::Applied);
            assert_eq!(restarted.generation, 7);
            assert!(has_pending_applies(&restarted).unwrap());
            assert!(
                !load_preimages(&record.stage_dir.join("preimages"))
                    .unwrap()
                    .is_empty()
            );
            assert!(discard_overlay(&mut restarted).is_err());
            fs::write(target.join("value"), b"later host edit").unwrap();
            assert_eq!(
                recover_pending_applies(&mut restarted, std::slice::from_ref(&target)).unwrap(),
                vec![apply_id]
            );
            assert_eq!(restarted.generation, 7);
            assert!(!has_pending_applies(&restarted).unwrap());
            assert!(
                load_preimages(&record.stage_dir.join("preimages"))
                    .unwrap()
                    .is_empty()
            );
            let ledger = load_apply_records(&record.stage_dir).unwrap();
            assert_eq!(ledger[0].overlay_generation, 7);
            assert_eq!(ledger[0].state, ApplyRecordState::Committed);
            assert_eq!(fs::read(target.join("value")).unwrap(), b"later host edit");
            assert!(
                recover_pending_applies(&mut restarted, &[target])
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn prepared_apply_recovers_before_or_after_target_mutation() {
        for target_already_mutated in [false, true] {
            let tmp = tempdir().unwrap();
            let target = tmp.path().join("target");
            let stage = tmp.path().join("stage");
            let upper = stage.join("upper");
            fs::create_dir_all(&target).unwrap();
            fs::create_dir_all(&upper).unwrap();
            fs::write(target.join("value.txt"), b"old").unwrap();
            fs::write(upper.join("value.txt"), b"new").unwrap();
            let mut record = OverlayRecord {
                generation: 0,
                id: format!("recover-{target_already_mutated}"),
                target: target.clone(),
                baseline_lower: None,
                upper: OverlayUpper {
                    upper_dir: upper.clone(),
                    work_dir: stage.join("work"),
                },
                merged_dir: stage.join("merged"),
                stage_dir: stage.clone(),
                excluded_paths: Vec::new(),
                access_policy: Default::default(),
                auto_apply: false,
                auto_discard: false,
                protect_target: false,
                state: OverlayState::Staged,
            };
            seal_manual_fixture(&record);
            let selection = ApplySelection::default();
            let plan =
                plan_overlay_apply(&record, std::slice::from_ref(&target), &selection).unwrap();
            let preimages =
                prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
            let apply_id = format!("prepared-{target_already_mutated}");
            append_apply_record(
                &record,
                ApplyRecord {
                    schema_version: APPLY_LEDGER_SCHEMA_VERSION,
                    apply_id: apply_id.clone(),
                    created_at_unix_ms: pvisor_core::unix_now_ms(),
                    overlay_id: record.id.clone(),
                    overlay_generation: record.generation,
                    target: target.clone(),
                    selection,
                    changes: plan.selected.clone(),
                    planned_paths: plan.selected_paths.iter().cloned().collect(),
                    preimages,
                    state: ApplyRecordState::Prepared,
                    remaining_changes: 0,
                },
            )
            .unwrap();

            let mut next_generation = record.clone();
            next_generation.generation += 1;
            let stale =
                recover_pending_applies(&mut next_generation, std::slice::from_ref(&target))
                    .unwrap_err();
            assert!(stale.to_string().contains("generation"));

            if target_already_mutated {
                publish_test_leaf(&record, "value.txt");
                assert_eq!(fs::read(target.join("value.txt")).unwrap(), b"new");
                assert!(upper.join("value.txt").is_file());
            }

            assert_eq!(
                recover_pending_applies(&mut record, std::slice::from_ref(&target)).unwrap(),
                vec![apply_id.clone()]
            );
            assert_eq!(fs::read(target.join("value.txt")).unwrap(), b"new");
            assert_eq!(record.state, OverlayState::Applied);
            assert!(!upper.exists());
            let ledger = load_apply_records(&stage).unwrap();
            assert_eq!(ledger.len(), 1);
            assert_eq!(ledger[0].apply_id, apply_id);
            assert_eq!(ledger[0].state, ApplyRecordState::Committed);
            assert_eq!(ledger[0].remaining_changes, 0);
        }
    }

    // Build a real first-touch journal and durable Prepared intent, but stop
    // before target publication. All backing and recovery writes stay in root.
    fn partial_stage(root: &Path, compact: bool) -> OverlayRecord {
        let target = root.join("target");
        let upper = root.join("upper");
        fs::create_dir(&target).unwrap();
        for name in ["a", "b", "keep"] {
            fs::write(target.join(name), format!("old-{name}")).unwrap();
        }
        let record = late_conflict_record(&target, &upper);
        let core = OverlayCore::new_with_exclusions_and_preimages(
            vec![target.clone()],
            upper,
            Some(record.upper.work_dir.clone()),
            Vec::new(),
            Some(record.stage_dir.join("preimages")),
        )
        .unwrap();
        let core = if compact {
            core.with_compact_preimages().unwrap()
        } else {
            core
        };
        for name in ["a", "b", "keep"] {
            fs::write(
                core.copy_up(Path::new(name)).unwrap(),
                format!("staged-{name}"),
            )
            .unwrap();
        }
        drop(core);
        seal_fixture(&record);
        record
    }

    #[rstest::rstest]
    #[case::entries(false)]
    #[case::compact(true)]
    fn accepts_keep_the_original_journal_until_writer_reopen(#[case] compact: bool) {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), compact);
        let journal = record.stage_dir.join("preimages");
        let original = tree_observation(&journal);
        let lower = [record.target.clone()];
        for name in ["a", "b"] {
            apply_overlay_selected(
                &mut record,
                &lower,
                &ApplySelection {
                    paths: vec![name.into()],
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(tree_observation(&journal), original);
            assert!(record.upper.path().join(name).is_file());
            assert!(
                !load_preimages(&journal)
                    .unwrap()
                    .iter()
                    .any(|p| p.relative_path() == Path::new(name))
            );
        }
        let effective = load_preimages(&journal).unwrap();
        assert!(
            effective
                .iter()
                .any(|p| p.relative_path() == Path::new("keep"))
        );
        resume_view(&record);
        assert_eq!(crate::core::read_observations(&journal).unwrap(), effective);
        fs::write(record.target.join("a"), b"later").unwrap();
        let core = OverlayCore::new_with_exclusions_and_preimages(
            lower.to_vec(),
            record.upper.path().to_owned(),
            Some(record.upper.work_dir.clone()),
            vec![],
            Some(journal.clone()),
        )
        .unwrap();
        assert_eq!(
            fs::read(core.copy_up(Path::new("a")).unwrap()).unwrap(),
            b"later"
        );
        drop(core);
        assert!(load_preimages(&journal).unwrap().iter().any(|p| {
            p.relative_path() == Path::new("a")
                && p.state
                    .matches(&fingerprint_at(&record.target, Path::new("a")).unwrap())
        }));
    }

    #[rstest::rstest]
    #[case::entries(false)]
    #[case::compact(true)]
    fn checkpoint_and_branch_detach_only_the_remaining_workspace(#[case] compact: bool) {
        let tmp = tempdir().unwrap();
        let mut parent = partial_stage(tmp.path(), compact);
        let lower = [parent.target.clone()];
        let selection = ApplySelection {
            paths: vec!["a".into()],
            ..Default::default()
        };
        let result = apply_overlay_selected(&mut parent, &lower, &selection).unwrap();
        fs::write(parent.target.join("a"), b"host").unwrap();
        let checkpoint = tmp.path().join("checkpoint");
        let source = checkpoint.join("upper");
        let journal = checkpoint.join("preimages");
        ImmutableWorkspace::capture(&parent)
            .unwrap()
            .checkpoint(&checkpoint)
            .unwrap();
        assert!(crate::core::compact_preimages(&journal).unwrap());
        assert!(!source.join("a").exists());
        let observations = crate::load_preimages(&journal).unwrap();
        assert!(
            observations
                .iter()
                .all(|p| p.relative_path() != Path::new("a"))
        );
        assert_eq!(
            observations,
            crate::load_preimages(&parent.stage_dir.join("preimages")).unwrap()
        );
        let child = tmp.path().join("child");
        let upper = child.join("upper");
        let seed = child.join("preimages");
        assert!(
            ImmutableWorkspace::branch(&source, &journal, &upper, &upper.join("nested")).is_err()
        );
        assert!(!upper.exists());
        ImmutableWorkspace::branch(&source, &journal, &upper, &seed).unwrap();
        assert_eq!(observations, crate::load_preimages(&seed).unwrap());
        let generation = |path: &Path| crate::stage::read_changeset(path).unwrap().unwrap().id;
        assert_ne!(generation(&journal), generation(&seed));
        assert_ne!(
            generation(&journal),
            generation(&parent.stage_dir.join("preimages"))
        );
        let mut fork = parent.clone();
        fork.stage_dir = child;
        fork.upper.upper_dir = upper.clone();
        fork.upper.work_dir = fork.stage_dir.join("work");
        assert_eq!(overlay_changes(&fork, &lower).unwrap(), result.remaining);
        assert!(!upper.join("a").exists());
        fs::write(parent.target.join("b"), b"host-edit").unwrap();
        assert!(apply_overlay(&mut fork).is_err());
        assert_eq!(fs::read(parent.target.join("b")).unwrap(), b"host-edit");
        resume_view(&fork);
        fs::write(upper.join("keep"), b"child").unwrap();
        assert_eq!(fs::read(source.join("keep")).unwrap(), b"staged-keep");
        assert_eq!(
            fs::read(parent.upper.path().join("keep")).unwrap(),
            b"staged-keep"
        );
        assert_eq!(fs::read(parent.target.join("a")).unwrap(), b"host");
        fs::write(source.join("b"), b"corrupt").unwrap();
        let next = tmp.path().join("other");
        assert!(
            ImmutableWorkspace::branch(
                &source,
                &journal,
                &next.join("upper"),
                &next.join("preimages")
            )
            .is_err()
        );
        assert!(!next.exists());
    }

    #[rstest::rstest]
    #[case::initial(false)]
    #[case::after_accept(true)]
    fn a_well_formed_but_incomplete_baseline_cannot_seed_a_workspace(#[case] partial: bool) {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let lower = [record.target.clone()];
        if partial {
            apply_overlay_selected(
                &mut record,
                &lower,
                &ApplySelection {
                    paths: vec!["a".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let root = tmp.path().join("checkpoint");
        ImmutableWorkspace::capture(&record)
            .unwrap()
            .checkpoint(&root)
            .unwrap();
        let journal = record.stage_dir.join("preimages");
        let snapshot = root.join("preimages");
        for dir in [&journal, &snapshot] {
            let log = dir.join(crate::core::PREIMAGE_LOG_NAME);
            assert!(crate::preimage_log::PreimageLog::open(&log).is_err());
            let forged = dir.join("forged");
            let mut subset = crate::core::read_observations(dir).unwrap();
            subset.retain(|entry| entry.relative_path() != Path::new("keep"));
            crate::preimage_log::PreimageLog::seed(&forged, subset).unwrap();
            fs::rename(forged, log).unwrap();
        }
        let child = tmp.path().join("child");
        assert!(ImmutableWorkspace::capture(&record).is_err());
        assert!(
            ImmutableWorkspace::branch(
                &root.join("upper"),
                &snapshot,
                &child.join("upper"),
                &child.join("preimages")
            )
            .is_err()
        );
        assert!(!child.exists());
        let (policy, recording) = crate::stage::settings(&journal).unwrap();
        assert!(crate::stage::resume_at(record.upper.path(), &journal, policy, recording).is_err());
        assert!(
            apply_overlay_selected(
                &mut record,
                &lower,
                &ApplySelection {
                    paths: vec!["b".into()],
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert_eq!(fs::read(record.target.join("b")).unwrap(), b"old-b");
    }

    #[test]
    fn projection_digest_matches_the_ledger_for_text_and_raw_paths() {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let lower = [record.target.clone()];
        let selection = ApplySelection {
            paths: vec!["a".into()],
            ..Default::default()
        };
        apply_overlay_selected(&mut record, &lower, &selection).unwrap();
        let mut ledger = load_apply_ledger(&record.stage_dir).unwrap();
        for path in [b"a".as_slice(), b"\xff", b"\xfe"] {
            ledger.records[0].planned_paths = vec![OsStr::from_bytes(path).into()];
            let apply = &ledger.records[0];
            let wire = serde_json::to_value(apply).unwrap();
            let mut expected = Sha256::new();
            expected.update(
                serde_json::to_vec(&(&ledger.source, &ledger.resume, &ledger.references)).unwrap(),
            );
            expected.update(
                serde_json::to_vec(&(
                    &wire["planned_paths"],
                    &apply.changes,
                    apply.remaining_changes,
                ))
                .unwrap(),
            );
            assert_eq!(
                ledger.projection_digest().unwrap(),
                Some(expected.finalize().into())
            );
        }
    }

    #[rstest::rstest]
    #[case::journal("journal")]
    #[case::accepted_paths("paths")]
    #[case::directory_delta("directories")]
    fn changed_workspace_evidence_cannot_authorize_the_next_generation(#[case] fault: &str) {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let lower = [record.target.clone()];
        apply_overlay_selected(
            &mut record,
            &lower,
            &ApplySelection {
                paths: vec!["a".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let journal = record.stage_dir.join("preimages");
        let (policy, recording) = crate::stage::settings(&journal).unwrap();
        if fault == "journal" {
            let original = tmp.path().join("original");
            fs::rename(&journal, &original).unwrap();
            restore_overlay_upper(&original, &journal).unwrap();
            crate::stage::require_sealed(&journal).unwrap();
        } else {
            let path = apply_ledger_path(&record.stage_dir);
            let mut ledger = load_apply_ledger(&record.stage_dir).unwrap();
            if fault == "paths" {
                ledger.records[0].planned_paths.push("keep".into());
            } else {
                ledger.source.as_mut().unwrap().directories.insert(
                    path_digest(Path::new("keep")),
                    fingerprint_at(&record.target, Path::new("")).unwrap(),
                );
            }
            fs::write(path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        }
        let before = tree_observation(tmp.path());
        assert!(ImmutableWorkspace::capture(&record).is_err());
        assert!(preview_overlay_apply(&record, &lower, &ApplySelection::default()).is_err());
        assert!(crate::stage::resume_at(record.upper.path(), &journal, policy, recording).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[test]
    fn resume_refuses_a_different_upper_with_identical_contents() {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let lower = [record.target.clone()];
        apply_overlay_selected(
            &mut record,
            &lower,
            &ApplySelection {
                paths: vec!["a".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let copy = tmp.path().join("other");
        restore_overlay_upper(record.upper.path(), &copy).unwrap();
        let journal = record.stage_dir.join("preimages");
        let (policy, recording) = crate::stage::settings(&journal).unwrap();
        let err = crate::stage::resume_at(&copy, &journal, policy, recording).unwrap_err();
        assert!(err.to_string().contains("workspace upper changed"));
        assert_eq!(fs::read(copy.join("a")).unwrap(), b"staged-a");
        crate::stage::require_sealed(&journal).unwrap();
        resume_view(&record);
        record.state = OverlayState::Active;
        assert!(!needs_projection(&record).unwrap());
        assert!(!record.upper.path().join("a").exists());
        assert_eq!(fs::read(copy.join("a")).unwrap(), b"staged-a");
    }

    fn resume_view(record: &OverlayRecord) {
        let journal = record.stage_dir.join("preimages");
        let (policy, recording) = crate::stage::settings(&journal).unwrap();
        crate::stage::resume_at(record.upper.path(), &journal, policy, recording).unwrap();
    }

    #[test]
    fn crash_at_view_exchange_retains_unselected_directory_timestamp() {
        let selection = ApplySelection {
            paths: vec!["dir/file".into()],
            ..Default::default()
        };
        if crash_process::child().is_some() {
            let mut record = load_overlay_record(Path::new("stage")).unwrap();
            let lower = record.target.clone();
            apply_overlay_selected(&mut record, &[lower], &selection).unwrap();
            resume_view(&record);
            return;
        }
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let target = root.join("target");
        let upper = root.join("upper");
        fs::create_dir_all(target.join("dir")).unwrap();
        fs::write(target.join("dir/file"), b"before").unwrap();
        let record = late_conflict_record(&target, &upper);
        let core = OverlayCore::new_with_exclusions_and_preimages(
            vec![target.clone()],
            upper.clone(),
            None,
            vec![],
            Some(record.stage_dir.join("preimages")),
        )
        .unwrap();
        fs::write(core.copy_up(Path::new("dir/file")).unwrap(), b"after").unwrap();
        core.prepare_metadata_change(Path::new("dir")).unwrap();
        let directory = upper.join("dir");
        let intended = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1234);
        File::open(&directory)
            .unwrap()
            .set_modified(intended)
            .unwrap();
        drop(core);
        seal_fixture(&record);
        write_overlay_record(&record).unwrap();
        crash_process::run(&root, "view-exchanged", true);
        assert!(!upper.join("dir/file").exists());
        assert_eq!(fs::read(target.join("dir/file")).unwrap(), b"after");
        resume_view(&record);
        assert_eq!(
            fs::metadata(directory).unwrap().modified().unwrap(),
            intended
        );
    }

    fn assert_interrupted_exchange(
        root: &Path,
        record: &mut OverlayRecord,
        apply_id: &str,
        before_exchange: bool,
    ) {
        let (winner, name) = ["a", "b"]
            .into_iter()
            .find_map(|name| {
                let path = record.target.join(name);
                let bytes = fs::read(&path).unwrap();
                assert!(
                    bytes == format!("old-{name}").as_bytes()
                        || bytes == format!("staged-{name}").as_bytes()
                );
                let claim = publication::claim_path(&path, apply_id).unwrap();
                claim.join("original").exists().then_some((path, name))
            })
            .unwrap();
        let original = fs::read(&winner).unwrap();
        assert_eq!(
            original,
            format!("{}-{name}", if before_exchange { "old" } else { "staged" }).as_bytes()
        );
        let held = root.join("held");
        let baseline = format!("old-{name}");
        fs::rename(&winner, &held).unwrap();
        let target = record.target.clone();
        for replacement in [
            None,
            Some(b"won during interruption".as_slice()),
            Some(&original),
            Some(baseline.as_bytes()),
        ] {
            if let Some(content) = replacement {
                fs::write(&winner, content).unwrap();
            }
            let before = tree_observation(root);
            assert!(recover_pending_applies(record, std::slice::from_ref(&target)).is_err());
            assert_eq!(tree_observation(root), before);
        }
        fs::rename(&held, &winner).unwrap();
        let claim = publication::claim_path(&winner, apply_id).unwrap();
        let slot = claim.join("original");
        fs::rename(&slot, &held).unwrap();
        fs::copy(&held, &slot).unwrap();
        copy_host_metadata(&held, &slot).unwrap();
        assert_eq!(
            fingerprint_at(&held, Path::new("")).unwrap(),
            fingerprint_at(&slot, Path::new("")).unwrap()
        );
        let before = tree_observation(root);
        assert!(recover_pending_applies(record, std::slice::from_ref(&target)).is_err());
        assert_eq!(tree_observation(root), before);
        fs::rename(held, slot).unwrap();
        let receipt = claim.join(".pvisor-owner");
        let bytes = fs::read(&receipt).unwrap();
        fs::write(&receipt, b"{}").unwrap();
        let before = tree_observation(root);
        assert!(recover_pending_applies(record, &[target]).is_err());
        assert_eq!(tree_observation(root), before);
        fs::write(receipt, bytes).unwrap();
    }

    #[rstest::rstest]
    #[case::before_install("leaf-claimed", false)]
    #[case::after_install("leaf-exchanged", false)]
    #[case::host_removed("leaf-exchanged", true)]
    fn interrupted_addition_requires_its_candidate(#[case] step: &str, #[case] removed: bool) {
        if crash_process::child().is_some() {
            let mut record = load_overlay_record(Path::new("stage")).unwrap();
            apply_overlay(&mut record).unwrap();
            return;
        }
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let target = root.join("target");
        fs::create_dir(&target).unwrap();
        let mut record = late_conflict_record(&target, &root.join("upper"));
        fs::create_dir(record.upper.path()).unwrap();
        fs::write(record.upper.path().join("new"), b"staged").unwrap();
        seal_manual_fixture(&record);
        write_overlay_record(&record).unwrap();
        crash_process::run(&root, step, true);
        let path = target.join("new");
        let before = fs::metadata(&path).ok().map(|m| m.ino());
        assert_eq!(before.is_some(), step == "leaf-exchanged");
        if removed {
            fs::remove_file(&path).unwrap();
        }
        let result = recover_pending_applies(&mut record, &[target]);
        if removed {
            assert!(result.is_err());
            assert!(!path.exists());
            assert!(has_pending_applies(&record).unwrap());
        } else {
            result.unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"staged");
            if let Some(ino) = before {
                assert_eq!(fs::metadata(path).unwrap().ino(), ino);
            }
        }
    }

    #[rstest::rstest]
    fn sealed_changes_do_not_follow_live_lower_or_mutated_upper() {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let lower = [record.target.clone()];
        let host = record.target.join("a");
        let before = overlay_changes(&record, &lower).unwrap();
        fs::rename(&host, tmp.path().join("moved")).unwrap();
        assert_eq!(overlay_changes(&record, &lower).unwrap(), before);
        assert!(preview_overlay_apply(&record, &lower, &ApplySelection::default()).is_err());
        fs::rename(tmp.path().join("moved"), &host).unwrap();
        fs::write(record.upper.path().join("a"), b"forged-a").unwrap();
        assert!(apply_overlay(&mut record).is_err());
        assert!(load_apply_records(&record.stage_dir).unwrap().is_empty());
        assert_eq!(fs::read(host).unwrap(), b"old-a");
    }

    #[rstest::rstest]
    #[case::extra(false)]
    #[case::missing(true)]
    fn partial_apply_refuses_unsealed_entries_before_publication(#[case] missing: bool) {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let lower = [record.target.clone()];
        let extra = record.upper.path().join("extra");
        if missing {
            fs::remove_file(record.upper.path().join("keep")).unwrap();
        } else {
            fs::write(&extra, b"unreviewed").unwrap();
        }
        assert!(
            overlay_changes(&record, &lower)
                .unwrap()
                .iter()
                .all(|entry| entry.path != "extra")
        );
        let select = ApplySelection {
            paths: vec!["a".into()],
            ..Default::default()
        };
        assert!(apply_overlay_selected(&mut record, &lower, &select).is_err());
        assert!(load_apply_records(&record.stage_dir).unwrap().is_empty());
        assert_eq!(fs::read(lower[0].join("a")).unwrap(), b"old-a");
        if !missing {
            assert_eq!(fs::read(extra).unwrap(), b"unreviewed");
        }
    }

    #[rstest::rstest]
    fn residual_view_keeps_whiteouts_symlinks_and_empty_directories() {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let lower = [record.target.clone()];
        let upper = record.upper.path().to_owned();
        let journal = record.stage_dir.join("preimages");
        let (policy, recording) = crate::stage::settings(&journal).unwrap();
        crate::stage::resume(&journal, policy, recording).unwrap();
        let core = OverlayCore::new_with_exclusions_and_preimages(
            lower.to_vec(),
            upper.clone(),
            None,
            vec![],
            Some(journal),
        )
        .unwrap()
        .with_compact_preimages()
        .unwrap();
        core.create_dir(Path::new("empty"), 0o755).unwrap();
        core.observe_read(Path::new("link")).unwrap();
        std::os::unix::fs::symlink("missing", upper.join("link")).unwrap();
        fs::remove_file(upper.join("b")).unwrap();
        fs::write(upper.join(".wh.b"), b"").unwrap();
        drop(core);
        seal_fixture(&record);
        let select = ApplySelection {
            paths: vec!["a".into()],
            ..Default::default()
        };
        apply_overlay_selected(&mut record, &lower, &select).unwrap();
        assert_eq!(
            fs::read_link(upper.join("link")).unwrap(),
            Path::new("missing")
        );
        assert!(upper.join("empty").is_dir());
        assert!(upper.join(".wh.b").is_file());
        apply_overlay(&mut record).unwrap();
        assert!(!lower[0].join("b").exists());
        assert!(lower[0].join("empty").is_dir());
        assert_eq!(
            fs::read_link(lower[0].join("link")).unwrap(),
            Path::new("missing")
        );
    }

    #[rstest::rstest]
    fn sealed_links_survive_checkpoint_copy_but_not_an_alias_split() {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let lower = [record.target.clone()];
        let upper = record.upper.path();
        fs::remove_file(upper.join("b")).unwrap();
        fs::hard_link(upper.join("a"), upper.join("b")).unwrap();
        seal_fixture(&record);
        let snapshot = tmp.path().join("snapshot");
        snapshot_overlay_upper(&record, &snapshot).unwrap();
        assert_ne!(
            fs::metadata(upper.join("a")).unwrap().ino(),
            fs::metadata(snapshot.join("a")).unwrap().ino()
        );
        record.upper.upper_dir = snapshot.clone();
        let select = ApplySelection {
            paths: vec!["a".into()],
            ..Default::default()
        };
        let preview = preview_overlay_apply(&record, &lower, &select).unwrap();
        assert_eq!(preview.required[0].relative_path(), Path::new("b"));
        fs::remove_file(snapshot.join("b")).unwrap();
        fs::copy(snapshot.join("a"), snapshot.join("b")).unwrap();
        copy_snapshot_metadata(&snapshot.join("a"), &snapshot.join("b")).unwrap();
        assert!(apply_overlay_selected(&mut record, &lower, &select).is_err());
        assert!(load_apply_records(&record.stage_dir).unwrap().is_empty());
        assert_eq!(fs::read(lower[0].join("a")).unwrap(), b"old-a");
    }

    #[rstest::rstest]
    fn resealed_generation_can_change_a_previously_accepted_path() {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let lower = [record.target.clone()];
        let select = ApplySelection {
            paths: vec!["a".into()],
            ..Default::default()
        };
        apply_overlay_selected(&mut record, &lower, &select).unwrap();
        let journal = record.stage_dir.join("preimages");
        let sealed = tree_observation(&journal);
        assert!(crate::stage::seal(record.upper.path(), &journal).is_err());
        assert_eq!(tree_observation(&journal), sealed);
        assert_eq!(overlay_changes(&record, &lower).unwrap().len(), 2);
        resume_view(&record);
        let core = OverlayCore::new_with_exclusions_and_preimages(
            lower.to_vec(),
            record.upper.path().to_owned(),
            None,
            vec![],
            Some(journal),
        )
        .unwrap()
        .with_compact_preimages()
        .unwrap();
        fs::write(core.copy_up(Path::new("a")).unwrap(), b"second").unwrap();
        drop(core);
        seal_fixture(&record);
        assert_eq!(overlay_changes(&record, &lower).unwrap().len(), 3);
        let outcome = apply_overlay_selected(&mut record, &lower, &select).unwrap();
        assert_eq!(outcome.remaining.len(), 2);
        assert_eq!(fs::read(lower[0].join("a")).unwrap(), b"second");
    }

    #[rstest::rstest]
    fn partial_apply_defers_materialization_and_preserves_the_proposal() {
        let tmp = tempdir().unwrap();
        let mut record = partial_stage(tmp.path(), true);
        let lower = [record.target.clone()];
        let upper = record.upper.path().to_path_buf();
        let old = fs::metadata(&upper).unwrap().ino();
        let keep = fs::metadata(upper.join("keep")).unwrap().ino();
        let seal = record.stage_dir.join("preimages/sealed-v1");
        let sealed = fs::read(&seal).unwrap();
        let result = apply_overlay_selected(
            &mut record,
            &lower,
            &ApplySelection {
                paths: vec!["a".into(), "b".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(result.remaining.len(), 1);
        assert_eq!(fs::read(&seal).unwrap(), sealed);
        assert_eq!(fs::metadata(&upper).unwrap().ino(), old);
        assert!(needs_projection(&record).unwrap());
        assert_eq!(fs::read(upper.join("a")).unwrap(), b"staged-a");
        assert_eq!(overlay_status(&record).unwrap().changed_files, 1);
        assert_eq!(fs::metadata(upper.join("keep")).unwrap().ino(), keep);
        assert_eq!(fs::metadata(upper.join("keep")).unwrap().nlink(), 1);
        fs::write(lower[0].join("a"), b"later").unwrap();
        assert_eq!(overlay_changes(&record, &lower).unwrap(), result.remaining);
        let snapshot = tmp.path().join("snapshot");
        snapshot_overlay_upper(&record, &snapshot).unwrap();
        assert!(!snapshot.join("a").exists());
        assert_eq!(fs::read(snapshot.join("keep")).unwrap(), b"staged-keep");
        let mut corrupt = sealed;
        *corrupt.last_mut().unwrap() ^= 1;
        fs::write(seal, corrupt).unwrap();
        assert!(overlay_changes(&record, &lower).is_err());
        assert!(apply_overlay(&mut record).is_err());
        assert_eq!(fs::read(lower[0].join("a")).unwrap(), b"later");
    }

    #[rstest::rstest]
    #[case::unclaimed("prepared")]
    #[case::installed("leaf-exchanged")]
    #[case::retiring("leaf-retiring")]
    fn recovery_requires_publication_identity(#[case] step: &str) {
        if crash_process::child().is_some() {
            let mut record = load_overlay_record(Path::new("stage")).unwrap();
            apply_overlay(&mut record).unwrap();
            return;
        }
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut record = partial_stage(&root, true);
        write_overlay_record(&record).unwrap();
        crash_process::run(&root, step, true);
        let target = record.target.clone();
        let a = target.join("a");
        if step == "prepared" {
            fs::write(&a, b"staged-a").unwrap();
            let alias = root.join("alias");
            fs::hard_link(&a, &alias).unwrap();
            let before = tree_observation(&root);
            for _ in 0..2 {
                assert!(
                    recover_pending_applies(&mut record, std::slice::from_ref(&target)).is_err()
                );
                assert_eq!(tree_observation(&root), before);
                assert_eq!(
                    fs::metadata(&a).unwrap().ino(),
                    fs::metadata(&alias).unwrap().ino()
                );
            }
        } else {
            let installed = ["a", "b", "keep"]
                .into_iter()
                .map(|name| target.join(name))
                .filter(|path| fs::read(path).unwrap().starts_with(b"staged-"))
                .map(|path| (path.clone(), fs::metadata(path).unwrap().ino()))
                .collect::<Vec<_>>();
            assert!(!installed.is_empty());
            let live = &installed[0].0;
            let held = root.join("held");
            fs::rename(live, &held).unwrap();
            fs::copy(&held, live).unwrap();
            copy_snapshot_metadata(&held, live).unwrap();
            assert_ne!(fs::metadata(live).unwrap().ino(), installed[0].1);
            assert!(recover_pending_applies(&mut record, std::slice::from_ref(&target)).is_err());
            assert!(has_pending_applies(&record).unwrap());
            assert_eq!(fs::read(live).unwrap(), fs::read(&held).unwrap());
            fs::rename(held, live).unwrap();
            recover_pending_applies(&mut record, &[target]).unwrap();
            for (path, inode) in installed {
                assert_eq!(fs::metadata(path).unwrap().ino(), inode);
            }
        }
    }

    #[test]
    fn immutable_workspace_recovers_partial_apply_and_writer_handoff() {
        if let Some(step) = crash_process::child() {
            let mut record = load_overlay_record(Path::new("stage")).unwrap();
            let lowers = [record.baseline_lower.clone().unwrap()];
            let selection = ApplySelection {
                paths: vec!["a".into()],
                ..Default::default()
            };
            apply_overlay_selected(&mut record, &lowers, &selection).unwrap();
            if step.starts_with("journal-") || step.starts_with("view-") {
                resume_view(&record);
            }
            return;
        }
        for step in [
            "prepared",
            "leaf-exchanged",
            "target-applied",
            "view-exchanged",
            "journal-building",
            "journal-exchanged",
        ] {
            let tmp = tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let target = root.join("target");
            let lower = root.join("snapshot");
            for dir in [&target, &lower] {
                fs::create_dir(dir).unwrap();
                for name in ["a", "b"] {
                    fs::write(dir.join(name), b"original").unwrap();
                }
            }
            let mut record = late_conflict_record(&target, &root.join("upper"));
            record.baseline_lower = Some(lower.clone());
            let journal = record.stage_dir.join("preimages");
            let layout = crate::OverlayLayout::with_baseline(
                vec![lower.clone()],
                target.clone(),
                Some(&lower),
            )
            .unwrap()
            .with_lower_mutability(vec![crate::LayerMutability::Immutable])
            .unwrap();
            let core = OverlayCore::new_for_layout_with_compact_preimages(
                layout,
                record.upper.path().to_owned(),
                Some(record.upper.work_dir.clone()),
                vec![],
                Some(journal.clone()),
            )
            .unwrap();
            for name in ["a", "b"] {
                fs::write(core.copy_up(Path::new(name)).unwrap(), b"proposal").unwrap();
            }
            drop(core);
            seal_fixture(&record);
            write_overlay_record(&record).unwrap();
            crash_process::run(&root, step, true);
            let confirmed = !matches!(step, "prepared" | "leaf-exchanged");
            if confirmed {
                fs::write(target.join("a"), b"later").unwrap();
            }
            for _ in 0..2 {
                recover_pending_applies(&mut record, std::slice::from_ref(&lower)).unwrap();
                assert_eq!(
                    fs::read_to_string(target.join("a")).unwrap(),
                    if confirmed { "later" } else { "proposal" }
                );
                assert_eq!(fs::read(target.join("b")).unwrap(), b"original");
            }
            resume_view(&record);
            assert!(!record.upper.path().join("a").exists());
            assert_eq!(
                fs::read(record.upper.path().join("b")).unwrap(),
                b"proposal"
            );
            assert!(crate::stage::require_sealed(&journal).is_err());
            assert!(!journal.join("log-v2").exists());
            assert!(!journal.join("entries").exists());
            let remaining = crate::load_preimages(&journal).unwrap();
            assert_eq!(remaining.len(), 1);
            assert_eq!(remaining[0].path, b"b");
        }
    }

    #[test]
    fn process_death_preserves_apply_intent_and_discard_decision() {
        if let Some(step) = crash_process::child() {
            let mut record = load_overlay_record(Path::new("stage")).unwrap();
            let lowers = [record.target.clone()];
            if step.starts_with("drop-") || step == "retry-drop" {
                discard_overlay(&mut record).unwrap();
            } else if step == "recover" {
                recover_pending_applies(&mut record, &lowers).unwrap();
            } else {
                let selection = ApplySelection {
                    paths: vec!["a".into(), "b".into()],
                    ..Default::default()
                };
                apply_overlay_selected(&mut record, &lowers, &selection).unwrap();
                if step.starts_with("view-") || step.starts_with("journal-") {
                    resume_view(&record);
                }
            }
            return;
        }

        for step in [
            "prepared",
            "leaf-receipt",
            "leaf-claimed",
            "leaf-exchanged",
            "leaf-installed",
            "first-target",
            "leaf-retiring",
            "target-applied",
            "view-building",
            "view-ready",
            "view-exchanged",
            "journal-building",
            "journal-ready",
            "journal-exchanged",
            "committed",
        ] {
            let tmp = tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let mut record = partial_stage(&root, true);
            write_overlay_record(&record).unwrap();
            crash_process::run(&root, step, true);
            let ledger = load_apply_records(&record.stage_dir).unwrap();
            assert_eq!(ledger.len(), 1);
            let state = match step {
                "prepared" | "leaf-receipt" | "leaf-claimed" | "leaf-exchanged"
                | "leaf-installed" | "leaf-retiring" | "first-target" => ApplyRecordState::Prepared,
                "committed" | "view-ready" | "view-building" | "view-exchanged"
                | "journal-building" | "journal-ready" | "journal-exchanged" => {
                    ApplyRecordState::Committed
                }
                _ => ApplyRecordState::TargetApplied,
            };
            assert_eq!(ledger[0].state, state, "{step}");
            if state != ApplyRecordState::Committed {
                assert!(discard_overlay(&mut record).is_err());
                let mut stale = record.clone();
                stale.state = OverlayState::Applied;
                let before = tree_observation(&root);
                assert!(
                    recover_pending_applies(&mut stale, std::slice::from_ref(&record.target))
                        .is_err()
                );
                assert_eq!(tree_observation(&root), before);
            }
            let selected = ["a", "b"];
            let published = selected
                .iter()
                .filter(|name| {
                    fs::read(record.target.join(name))
                        .is_ok_and(|content| content == format!("staged-{name}").as_bytes())
                })
                .count();
            assert_eq!(
                published,
                match step {
                    "prepared" | "leaf-receipt" | "leaf-claimed" => 0,
                    "leaf-exchanged" | "leaf-installed" | "first-target" => 1,
                    _ => 2,
                }
            );
            if matches!(step, "leaf-claimed" | "leaf-exchanged" | "leaf-installed") {
                assert_interrupted_exchange(
                    &root,
                    &mut record,
                    &ledger[0].apply_id,
                    step == "leaf-claimed",
                );
            }
            let upper = record.upper.path();
            if matches!(step, "view-ready" | "view-building") {
                assert!(selected.iter().all(|name| upper.join(name).exists()));
            }
            if step == "view-exchanged" {
                assert_eq!(
                    selected
                        .iter()
                        .filter(|name| upper.join(name).exists())
                        .count(),
                    0
                );
            }
            if step == "target-applied" {
                use std::io::Write;
                let log = record
                    .stage_dir
                    .join("preimages")
                    .join(crate::core::PREIMAGE_LOG_NAME);
                fs::OpenOptions::new()
                    .append(true)
                    .open(log)
                    .unwrap()
                    .write_all(b"PVR2")
                    .unwrap();
                assert!(crate::stage::require_sealed(&record.stage_dir.join("preimages")).is_err());
            }
            // A confirmed target must never be replayed over a subsequent host edit.
            let a = record.target.join("a");
            if state != ApplyRecordState::Prepared {
                fs::write(&a, b"later").unwrap();
            }
            for _ in 0..2 {
                crash_process::run(&root, "recover", false);
                let committed = load_apply_records(&record.stage_dir).unwrap();
                assert_eq!(committed.len(), 1);
                assert_eq!(committed[0].apply_id, ledger[0].apply_id);
                assert_eq!(committed[0].state, ApplyRecordState::Committed);
                assert_eq!(
                    fs::read_to_string(&a).unwrap(),
                    if state == ApplyRecordState::Prepared {
                        "staged-a"
                    } else {
                        "later"
                    }
                );
                assert_eq!(fs::read(record.target.join("b")).unwrap(), b"staged-b");
                assert!(fs::read_dir(&record.target).unwrap().all(|entry| {
                    !entry
                        .unwrap()
                        .file_name()
                        .as_bytes()
                        .starts_with(b".pvisor-claim-")
                }));
                assert_eq!(fs::read(record.target.join("keep")).unwrap(), b"old-keep");
                assert_eq!(fs::read(upper.join("keep")).unwrap(), b"staged-keep");
                assert_eq!(
                    overlay_changes(&record, std::slice::from_ref(&record.target))
                        .unwrap()
                        .iter()
                        .map(|c| c.path.as_str())
                        .collect::<Vec<_>>(),
                    ["keep"]
                );
            }
            let journal = record.stage_dir.join("preimages");
            let id = changeset::identity(&journal).unwrap();
            resume_view(&record);
            if step == "journal-exchanged" {
                assert_eq!(id, changeset::identity(&journal).unwrap());
            }
            for dir in [&root, &record.stage_dir] {
                assert!(fs::read_dir(dir).unwrap().all(|entry| {
                    !entry
                        .unwrap()
                        .file_name()
                        .as_bytes()
                        .starts_with(b".pvisor-view-")
                }));
            }
            assert!(!upper.join("a").exists() && !upper.join("b").exists());
            assert_eq!(fs::read(upper.join("keep")).unwrap(), b"staged-keep");
        }

        for step in [
            "drop-before-decision",
            "drop-decided",
            "drop-upper",
            "drop-work",
        ] {
            let tmp = tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let record = partial_stage(&root, false);
            write_overlay_record(&record).unwrap();
            fs::write(record.target.join("accepted"), b"accepted").unwrap();
            crash_process::run(&root, step, true);
            let mut current = load_overlay_record(&record.stage_dir).unwrap();
            if step == "drop-before-decision" {
                assert_eq!(current.state, OverlayState::Staged);
                for name in ["a", "b", "keep"] {
                    assert_eq!(
                        fs::read_to_string(current.upper.path().join(name)).unwrap(),
                        format!("staged-{name}")
                    );
                }
            } else {
                assert_eq!(current.state, OverlayState::Discarded);
                assert!(apply_overlay(&mut current).is_err());
            }
            assert_eq!(
                current.upper.path().exists(),
                matches!(step, "drop-before-decision" | "drop-decided")
            );
            assert_eq!(current.upper.work_dir.exists(), step != "drop-work");
            for _ in 0..2 {
                crash_process::run(&root, "retry-drop", false);
                assert_eq!(
                    load_overlay_record(&record.stage_dir).unwrap().state,
                    OverlayState::Discarded
                );
                assert!(!current.upper.path().exists() && !current.upper.work_dir.exists());
                assert_eq!(
                    fs::read(current.target.join("accepted")).unwrap(),
                    b"accepted"
                );
                assert_eq!(fs::read(current.target.join("a")).unwrap(), b"old-a");
            }
        }
    }

    fn interrupted_partial_apply_fixture(root: &Path, compact: bool) -> (OverlayRecord, ApplyPlan) {
        let record = partial_stage(root, compact);
        let target = record.target.clone();
        let selection = ApplySelection {
            paths: vec!["a".into(), "b".into()],
            ..ApplySelection::default()
        };
        let plan = plan_overlay_apply(&record, std::slice::from_ref(&target), &selection).unwrap();
        let preimages =
            prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
        append_apply_record(
            &record,
            ApplyRecord {
                schema_version: APPLY_LEDGER_SCHEMA_VERSION,
                apply_id: "interrupted-partial".into(),
                created_at_unix_ms: 0,
                overlay_id: record.id.clone(),
                overlay_generation: record.generation,
                target,
                selection,
                changes: plan.selected.clone(),
                planned_paths: plan.selected_paths.iter().cloned().collect(),
                preimages,
                state: ApplyRecordState::Prepared,
                remaining_changes: 0,
            },
        )
        .unwrap();
        (record, plan)
    }

    #[rstest::rstest]
    #[case::same_size_edit("edit")]
    #[case::file_mtime("mtime")]
    #[case::missing_file("missing")]
    #[case::lost_upper("upper")]
    #[case::replaced_target("target")]
    fn pending_replay_refuses_substituted_backing(#[case] fault: &str) {
        let tmp = tempdir().unwrap();
        let (mut record, _) = interrupted_partial_apply_fixture(tmp.path(), true);
        let target = record.target.clone();
        let upper = record.upper.path();
        match fault {
            "edit" => {
                let path = upper.join("a");
                let original_time = fs::metadata(&path).unwrap().modified().unwrap();
                fs::write(&path, b"changed!").unwrap();
                File::open(&path)
                    .unwrap()
                    .set_modified(original_time)
                    .unwrap();
            }
            "mtime" => File::open(upper.join("a"))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH)
                .unwrap(),
            "missing" => fs::remove_file(upper.join("b")).unwrap(),
            "upper" => fs::rename(upper, tmp.path().join("lost")).unwrap(),
            "target" => {
                fs::rename(&target, tmp.path().join("original")).unwrap();
                fs::create_dir(&target).unwrap();
                for name in ["a", "b", "keep"] {
                    fs::hard_link(tmp.path().join("original").join(name), target.join(name))
                        .unwrap();
                }
            }
            _ => unreachable!(),
        }
        let before = tree_observation(tmp.path());
        let error = recover_pending_applies(&mut record, &[target]).unwrap_err();
        assert!(error.to_string().contains("backing"), "{error}");
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[test]
    fn pending_recovery_rejects_a_complete_duplicate_after_the_seal() {
        use std::io::Write;
        let tmp = tempdir().unwrap();
        let (mut record, _) = interrupted_partial_apply_fixture(tmp.path(), true);
        let log = record
            .stage_dir
            .join("preimages")
            .join(crate::core::PREIMAGE_LOG_NAME);
        let bytes = fs::read(&log).unwrap();
        let first = bytes.iter().position(|&b| b == b'\n').unwrap() + 1;
        fs::OpenOptions::new()
            .append(true)
            .open(log)
            .unwrap()
            .write_all(&bytes[first..])
            .unwrap();
        let before = tree_observation(tmp.path());
        let lower = [record.target.clone()];
        assert!(recover_pending_applies(&mut record, &lower).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[rstest::rstest]
    fn pending_replay_only_repairs_a_torn_append_after_the_durable_prefix(
        #[values(false, true)] truncated_prefix: bool,
    ) {
        use std::io::Write;
        let tmp = tempdir().unwrap();
        let (mut record, _) = interrupted_partial_apply_fixture(tmp.path(), true);
        let target = record.target.clone();
        let journal = record.stage_dir.join("preimages");
        let log = journal.join(crate::core::PREIMAGE_LOG_NAME);
        let file = fs::OpenOptions::new().append(true).open(&log).unwrap();
        if truncated_prefix {
            file.set_len(file.metadata().unwrap().len() - 1).unwrap();
        } else {
            (&file).write_all(b"PVR2").unwrap();
        }
        drop(file);
        let before = tree_observation(tmp.path());
        assert!(crate::stage::require_sealed(&journal).is_err());
        let result = recover_pending_applies(&mut record, std::slice::from_ref(&target));
        if truncated_prefix {
            assert!(result.is_err());
            assert_eq!(tree_observation(tmp.path()), before);
        } else {
            assert_eq!(result.unwrap(), ["interrupted-partial"]);
            crate::stage::require_sealed(&journal).unwrap();
            assert_eq!(fs::read(target.join("b")).unwrap(), b"staged-b");
            assert_eq!(
                fs::read(record.upper.path().join("keep")).unwrap(),
                b"staged-keep"
            );
        }
    }

    #[rstest::rstest]
    fn pending_replay_rechecks_immutable_target_before_any_writes() {
        let tmp = tempdir().unwrap();
        let (mut record, _) = interrupted_partial_apply_fixture(tmp.path(), true);
        record.protect_target = true;
        let before = tree_observation(tmp.path());
        let target = record.target.clone();
        assert!(recover_pending_applies(&mut record, &[target]).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[rstest::rstest]
    fn sealed_stage_without_upper_cannot_offer_an_empty_plan() {
        let tmp = tempdir().unwrap();
        let record = partial_stage(tmp.path(), true);
        fs::rename(record.upper.path(), tmp.path().join("missing")).unwrap();
        let before = tree_observation(tmp.path());
        assert!(
            preview_overlay_apply(
                &record,
                std::slice::from_ref(&record.target),
                &ApplySelection::default()
            )
            .is_err()
        );
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[rstest::rstest]
    fn pending_replay_rejects_duplicate_batch_ids() {
        let tmp = tempdir().unwrap();
        let (mut record, _) = interrupted_partial_apply_fixture(tmp.path(), false);
        let ledger = record.stage_dir.join(APPLY_LEDGER_FILENAME);
        let mut intent: serde_json::Value =
            serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
        let batch = intent["records"][0].clone();
        intent["records"].as_array_mut().unwrap().push(batch);
        fs::write(ledger, serde_json::to_vec(&intent).unwrap()).unwrap();
        let target = record.target.clone();
        let before = tree_observation(tmp.path());
        assert!(recover_pending_applies(&mut record, &[target]).is_err());
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[test]
    fn nested_target_holds_shared_lock_on_ancestor() {
        let root = tempdir().unwrap();
        let target = root.path().canonicalize().unwrap();
        let child = target.join("child");
        fs::create_dir(&child).unwrap();
        drop(TargetApplyLock::acquire(&target).unwrap());
        let locks = TargetApplyLock::directory();
        let parent = File::open(locks.join(format!("{}.lock", path_digest(&target)))).unwrap();
        let owner = TargetApplyLock::acquire(&child).unwrap();
        assert_eq!(
            fs2::FileExt::try_lock_exclusive(&parent)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        fs2::FileExt::try_lock_shared(&parent).unwrap();
        fs2::FileExt::unlock(&parent).unwrap();
        drop(owner);
        fs2::FileExt::try_lock_exclusive(&parent).unwrap();
    }

    #[rstest::rstest]
    fn prepared_recovery_rejects_missing_observations_before_publication(
        #[values(false, true)] compact: bool,
    ) {
        let tmp = tempdir().unwrap();
        let (mut record, _) = interrupted_partial_apply_fixture(tmp.path(), compact);
        let ledger = record.stage_dir.join(APPLY_LEDGER_FILENAME);
        let mut intent: serde_json::Value =
            serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
        intent["records"][0]["preimages"] = serde_json::json!([]);
        fs::write(&ledger, serde_json::to_vec(&intent).unwrap()).unwrap();
        let target = record.target.clone();
        fs::write(target.join("a"), b"host edit").unwrap();
        let before = tree_observation(tmp.path());
        let error = recover_pending_applies(&mut record, &[target]).unwrap_err();
        assert!(
            error.to_string().contains("inconsistent prepared"),
            "{error}"
        );
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[rstest::rstest]
    fn recovery_never_consumes_paths_outside_the_recorded_changes(
        #[values("prepared", "target_applied")] state: &str,
    ) {
        let tmp = tempdir().unwrap();
        let (mut record, _) = interrupted_partial_apply_fixture(tmp.path(), false);
        let ledger = record.stage_dir.join(APPLY_LEDGER_FILENAME);
        let mut intent: serde_json::Value =
            serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
        intent["records"][0]["state"] = state.into();
        intent["records"][0]["planned_paths"] = serde_json::json!(["a", "b", "keep"]);
        fs::write(&ledger, serde_json::to_vec(&intent).unwrap()).unwrap();
        let target = record.target.clone();
        let before = tree_observation(tmp.path());
        let error = recover_pending_applies(&mut record, &[target]).unwrap_err();
        assert!(
            error.to_string().contains("changes and paths disagree"),
            "{error}"
        );
        assert_eq!(tree_observation(tmp.path()), before);
    }

    #[rstest::rstest]
    #[case::before_recovery(true, 1)]
    #[case::before_intent(false, 2)]
    fn apply_target_check_blocks_recovery_and_new_intent(
        #[case] pending: bool,
        #[case] fail_at: usize,
    ) {
        let tmp = tempdir().unwrap();
        let (mut record, _) = interrupted_partial_apply_fixture(tmp.path(), false);
        let ledger = record.stage_dir.join(APPLY_LEDGER_FILENAME);
        if !pending {
            fs::remove_file(&ledger).unwrap();
        }
        let saved = fs::read(&ledger).ok();
        let target = record.target.clone();
        let checks = std::cell::Cell::new(0);
        let error = apply_overlay_selected_checked(
            &mut record,
            std::slice::from_ref(&target),
            &ApplySelection::default(),
            |path| {
                assert_eq!(path, target);
                checks.set(checks.get() + 1);
                if checks.get() == fail_at {
                    return Err(OverlayError::Apply("target binding rejected".into()));
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("target binding rejected"));
        assert_eq!(checks.get(), fail_at);
        assert_eq!(fs::read(ledger).ok(), saved);
        assert_eq!(fs::read(target.join("a")).unwrap(), b"old-a");
        assert_eq!(
            fs::read(record.upper.path().join("a")).unwrap(),
            b"staged-a"
        );
        assert_eq!(record.state, OverlayState::Staged);
    }

    #[test]
    fn committed_cleanup_permission_retry_preserves_host_edits_and_candidates() {
        if unsafe { libc::geteuid() } == 0 {
            return; // Root bypasses the owned fixture's DAC obstruction.
        }
        for compact in [false, true] {
            let tmp = tempdir().unwrap();
            let (mut record, plan) = interrupted_partial_apply_fixture(tmp.path(), compact);
            let target = record.target.clone();
            let apply = load_apply_records(&record.stage_dir).unwrap().remove(0);
            assert_eq!(plan.selected_paths.len(), 2);
            assert_eq!(
                recover_pending_applies_locked(&mut record, std::slice::from_ref(&target)).unwrap(),
                vec![apply.apply_id.clone()]
            );
            // Model an owned replacement backup left after logical commit.
            let backup = apply_backup_dir(&record, &apply.apply_id).unwrap();
            drop(open_backup_dir(&backup).unwrap());
            fs::write(backup.join("original"), b"original backup").unwrap();
            fs::write(target.join("a"), b"later host edit").unwrap();
            let ledger_path = record.stage_dir.join(APPLY_LEDGER_FILENAME);
            let committed = fs::read(&ledger_path).unwrap();
            let journal = record.stage_dir.join("preimages");
            let preimages = serde_json::to_value(load_preimages(&journal).unwrap()).unwrap();
            let log =
                compact.then(|| fs::read(journal.join(crate::core::PREIMAGE_LOG_NAME)).unwrap());

            // Contents can be removed, but the final rmdir is denied. Restore
            // permissions before assertions so a failed test can clean its root.
            let permissions = fs::metadata(tmp.path()).unwrap().permissions();
            fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o500)).unwrap();
            let failed = recover_pending_applies_locked(&mut record, std::slice::from_ref(&target));
            fs::set_permissions(tmp.path(), permissions).unwrap();
            let OverlayError::ApplyFailure(failure) = failed.unwrap_err() else {
                panic!("cleanup failure must identify the committed apply");
            };
            assert_eq!(failure.apply_id, apply.apply_id);
            assert_eq!(failure.last_confirmed, Some(ApplyRecordState::Committed));
            assert!(
                matches!(*failure.source, OverlayError::Io(ref e) if e.kind() == io::ErrorKind::PermissionDenied)
            );
            assert_eq!(
                fs::read(backup.join(".pvisor-owner")).unwrap(),
                backup.file_name().unwrap().as_bytes()
            );
            assert!(!backup.join("original").exists());
            for _ in 0..2 {
                let mut restarted = load_overlay_record(&record.stage_dir).unwrap();
                assert!(
                    recover_pending_applies_locked(&mut restarted, std::slice::from_ref(&target))
                        .unwrap()
                        .is_empty()
                );
                assert!(!has_pending_applies(&restarted).unwrap());
                assert!(!backup.exists());
                assert_eq!(fs::read(&ledger_path).unwrap(), committed);
                assert_eq!(
                    serde_json::to_value(load_preimages(&journal).unwrap()).unwrap(),
                    preimages
                );
                if let Some(before) = &log {
                    assert_eq!(
                        &fs::read(journal.join(crate::core::PREIMAGE_LOG_NAME)).unwrap(),
                        before
                    );
                }
                assert_eq!(fs::read(target.join("a")).unwrap(), b"later host edit");
                assert_eq!(fs::read(target.join("b")).unwrap(), b"staged-b");
                assert_eq!(fs::read(target.join("keep")).unwrap(), b"old-keep");
                assert_eq!(
                    fs::read(record.upper.path().join("keep")).unwrap(),
                    b"staged-keep"
                );
                assert_eq!(
                    overlay_changes(&record, std::slice::from_ref(&record.target))
                        .unwrap()
                        .iter()
                        .map(|c| c.path.as_str())
                        .collect::<Vec<_>>(),
                    ["keep"]
                );
                assert_eq!(
                    fs::read(record.upper.path().join("a")).unwrap(),
                    b"staged-a"
                );
                assert_eq!(
                    fs::read(record.upper.path().join("b")).unwrap(),
                    b"staged-b"
                );
            }
        }
    }

    #[test]
    fn backup_receipt_restoration_never_overwrites_or_reauthorizes_a_rebound_path() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        fs::create_dir(&target).unwrap();
        let record = late_conflict_record(&target, &tmp.path().join("upper"));
        let backup = apply_backup_dir(&record, "receipt-retry").unwrap();
        let directory = open_backup_dir(&backup).unwrap();
        let moved = tmp.path().join("moved-owned-backup");
        fs::rename(&backup, &moved).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&backup).unwrap();
        fs::write(backup.join("keep"), b"unowned").unwrap();
        fs::write(moved.join(".pvisor-owner"), b"collision").unwrap();
        assert_eq!(
            restore_backup_receipt(&directory, backup.file_name().unwrap())
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(moved.join(".pvisor-owner")).unwrap(), b"collision");
        fs::remove_file(moved.join(".pvisor-owner")).unwrap();
        std::os::unix::fs::symlink("keep", moved.join(".pvisor-owner")).unwrap();
        assert!(restore_backup_receipt(&directory, backup.file_name().unwrap()).is_err());
        assert!(
            fs::symlink_metadata(moved.join(".pvisor-owner"))
                .unwrap()
                .is_symlink()
        );
        fs::remove_file(moved.join(".pvisor-owner")).unwrap();
        restore_backup_receipt(&directory, backup.file_name().unwrap()).unwrap();
        assert_eq!(
            fs::read(moved.join(".pvisor-owner")).unwrap(),
            backup.file_name().unwrap().as_bytes()
        );
        assert!(!backup.join(".pvisor-owner").exists());
        assert!(
            cleanup_apply_backups(&record, "receipt-retry", ApplyTargetKind::Directory).is_err()
        );
        assert_eq!(fs::read(backup.join("keep")).unwrap(), b"unowned");
    }

    #[test]
    fn interrupted_prepared_retries_preserve_conflicts_and_unselected_candidates() {
        for compact in [false, true] {
            let tmp = tempdir().unwrap();
            let (mut record, plan) = interrupted_partial_apply_fixture(tmp.path(), compact);
            let target = record.target.clone();
            let journal = record.stage_dir.join("preimages");
            let ledger_path = record.stage_dir.join(APPLY_LEDGER_FILENAME);
            let ledger_before = fs::read(&ledger_path).unwrap();
            let preimages_before = serde_json::to_value(load_preimages(&journal).unwrap()).unwrap();

            // Simulate interruption after only a was published, with Prepared
            // still durable. A later host edit is neither baseline nor desired.
            publish_test_leaf(&record, "a");
            fs::write(target.join("a"), b"later host edit").unwrap();
            for _ in 0..2 {
                // Exercise the lock-owned implementation, not the public entry
                // that intentionally creates a lock in global /tmp.
                let error =
                    recover_pending_applies_locked(&mut record, std::slice::from_ref(&target))
                        .unwrap_err();
                assert!(error.to_string().contains("target changed after staging"));
                let OverlayError::ApplyFailure(failure) = &error else {
                    panic!("prepared recovery must retain its apply identity");
                };
                assert_eq!(failure.apply_id, "interrupted-partial");
                assert_eq!(failure.last_confirmed, Some(ApplyRecordState::Prepared));
                assert_eq!(fs::read(target.join("a")).unwrap(), b"later host edit");
                assert_eq!(fs::read(target.join("b")).unwrap(), b"old-b");
                assert_eq!(fs::read(target.join("keep")).unwrap(), b"old-keep");
                for name in ["a", "b", "keep"] {
                    assert_eq!(
                        fs::read(record.upper.path().join(name)).unwrap(),
                        format!("staged-{name}").as_bytes()
                    );
                }
                assert_eq!(fs::read(&ledger_path).unwrap(), ledger_before);
                assert_eq!(
                    serde_json::to_value(load_preimages(&journal).unwrap()).unwrap(),
                    preimages_before
                );
            }

            // Resolve in place on the verified installed inode.
            fs::write(target.join("a"), b"old-a").unwrap();
            assert_eq!(
                recover_pending_applies_locked(&mut record, std::slice::from_ref(&target)).unwrap(),
                vec!["interrupted-partial"]
            );
            assert_eq!(
                plan.selected_paths,
                BTreeSet::from(["a".into(), "b".into()])
            );
            assert_eq!(fs::read(target.join("a")).unwrap(), b"staged-a");
            assert_eq!(fs::read(target.join("b")).unwrap(), b"staged-b");
            assert_eq!(fs::read(target.join("keep")).unwrap(), b"old-keep");
            assert_eq!(record.state, OverlayState::Staged);
            assert_eq!(
                overlay_changes(&record, std::slice::from_ref(&target))
                    .unwrap()
                    .into_iter()
                    .map(|change| change.relative_path())
                    .collect::<Vec<_>>(),
                vec![PathBuf::from("keep")]
            );
            assert_eq!(
                load_preimages(&journal)
                    .unwrap()
                    .into_iter()
                    .map(|preimage| preimage.relative_path())
                    .collect::<Vec<_>>(),
                vec![PathBuf::from("keep")]
            );
            let committed = fs::read(&ledger_path).unwrap();
            assert!(
                recover_pending_applies_locked(&mut record, &[target])
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(fs::read(&ledger_path).unwrap(), committed);
            let ledger = load_apply_records(&record.stage_dir).unwrap();
            assert_eq!(ledger.len(), 1);
            assert_eq!(ledger[0].state, ApplyRecordState::Committed);
            assert_eq!(ledger[0].remaining_changes, 1);
        }
    }

    #[test]
    fn interrupted_target_applied_retries_do_not_replay_or_consume_twice() {
        for (compact, metadata_published) in [false, true]
            .into_iter()
            .flat_map(|compact| [false, true].map(move |published| (compact, published)))
        {
            let tmp = tempdir().unwrap();
            let (mut record, plan) = interrupted_partial_apply_fixture(tmp.path(), compact);
            let target = record.target.clone();
            let journal = record.stage_dir.join("preimages");
            let apply = load_apply_records(&record.stage_dir).unwrap().remove(0);
            let directories = apply_prepared_target(
                &record,
                &plan.selected_paths,
                &apply.preimages,
                &apply.changes,
                &apply.selection,
                false,
                ApplyTarget {
                    apply_id: &apply.apply_id,
                    kind: ApplyTargetKind::Directory,
                },
            )
            .unwrap();
            mark_apply_target_applied(&record, &apply.apply_id, directories).unwrap();
            if metadata_published {
                complete_target_applied(&mut record, std::slice::from_ref(&target)).unwrap();
                let mut projected = load_apply_ledger(&record.stage_dir).unwrap();
                projected.records.last_mut().unwrap().state = ApplyRecordState::Committed;
                let mut observations = crate::core::read_observations(&journal).unwrap();
                projected.project(&ChangeSet::require(&record).unwrap(), &mut observations);
                assert_eq!(observations.len(), 1);
                assert_eq!(observations[0].relative_path(), Path::new("keep"));
            } else {
                // Block metadata publication before commit.
                fs::create_dir(overlay_meta_path(&record.stage_dir)).unwrap();
            }
            // TargetApplied must never replay even a now-conflicting host edit.
            fs::write(target.join("a"), b"later host edit").unwrap();
            let preimages_before = serde_json::to_value(load_preimages(&journal).unwrap()).unwrap();
            if !metadata_published {
                let ledger_before = fs::read(record.stage_dir.join(APPLY_LEDGER_FILENAME)).unwrap();
                for _ in 0..2 {
                    let error =
                        recover_pending_applies_locked(&mut record, std::slice::from_ref(&target))
                            .unwrap_err();
                    let OverlayError::ApplyFailure(failure) = error else {
                        panic!("recovery failure must identify its apply");
                    };
                    assert_eq!(failure.apply_id, apply.apply_id);
                    assert_eq!(
                        failure.last_confirmed,
                        Some(ApplyRecordState::TargetApplied)
                    );
                    assert!(matches!(*failure.source, OverlayError::Persist(_)));
                    assert_eq!(fs::read(target.join("a")).unwrap(), b"later host edit");
                    assert_eq!(
                        overlay_changes(&record, std::slice::from_ref(&record.target))
                            .unwrap()
                            .iter()
                            .map(|c| c.path.as_str())
                            .collect::<Vec<_>>(),
                        ["keep"]
                    );
                    assert_eq!(
                        fs::read(record.upper.path().join("a")).unwrap(),
                        b"staged-a"
                    );
                    assert_eq!(
                        fs::read(record.upper.path().join("b")).unwrap(),
                        b"staged-b"
                    );
                    assert_eq!(
                        fs::read(record.upper.path().join("keep")).unwrap(),
                        b"staged-keep"
                    );
                    assert_eq!(
                        serde_json::to_value(load_preimages(&journal).unwrap()).unwrap(),
                        preimages_before
                    );
                    assert_eq!(
                        fs::read(record.stage_dir.join(APPLY_LEDGER_FILENAME)).unwrap(),
                        ledger_before
                    );
                }
                fs::remove_dir(overlay_meta_path(&record.stage_dir)).unwrap();
            }
            // Simulate a fresh metadata owner, still at the pending generation.
            let mut restarted = if metadata_published {
                load_overlay_record(&record.stage_dir).unwrap()
            } else {
                record.clone()
            };
            let log_before =
                compact.then(|| fs::read(journal.join(crate::core::PREIMAGE_LOG_NAME)).unwrap());
            assert_eq!(
                recover_pending_applies_locked(&mut restarted, std::slice::from_ref(&target))
                    .unwrap(),
                vec![apply.apply_id]
            );
            assert_eq!(fs::read(target.join("a")).unwrap(), b"later host edit");
            assert_eq!(fs::read(target.join("b")).unwrap(), b"staged-b");
            assert_eq!(fs::read(target.join("keep")).unwrap(), b"old-keep");
            assert_eq!(
                fs::read(record.upper.path().join("keep")).unwrap(),
                b"staged-keep"
            );
            let remaining = load_preimages(&journal).unwrap();
            assert_eq!(remaining.len(), 1);
            assert_eq!(remaining[0].relative_path(), Path::new("keep"));
            assert_eq!(
                serde_json::to_value(crate::core::read_observations(&journal).unwrap()).unwrap(),
                preimages_before
            );
            if let Some(before) = log_before {
                assert_eq!(
                    fs::read(journal.join(crate::core::PREIMAGE_LOG_NAME)).unwrap(),
                    before
                );
            }
            let committed = fs::read(record.stage_dir.join(APPLY_LEDGER_FILENAME)).unwrap();
            let journal_before_noop = serde_json::to_value(&remaining).unwrap();
            let log_before_noop =
                compact.then(|| fs::read(journal.join(crate::core::PREIMAGE_LOG_NAME)).unwrap());
            assert!(
                recover_pending_applies_locked(&mut restarted, std::slice::from_ref(&target))
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                serde_json::to_value(load_preimages(&journal).unwrap()).unwrap(),
                journal_before_noop
            );
            assert_eq!(
                fs::read(record.stage_dir.join(APPLY_LEDGER_FILENAME)).unwrap(),
                committed
            );
            if let Some(before) = log_before_noop {
                assert_eq!(
                    fs::read(journal.join(crate::core::PREIMAGE_LOG_NAME)).unwrap(),
                    before
                );
            }
            assert_eq!(
                overlay_changes(&restarted, &[target])
                    .unwrap()
                    .into_iter()
                    .map(|change| change.relative_path())
                    .collect::<Vec<_>>(),
                vec![PathBuf::from("keep")]
            );
            let ledger = load_apply_records(&record.stage_dir).unwrap();
            assert_eq!(ledger.len(), 1);
            assert_eq!(ledger[0].state, ApplyRecordState::Committed);
            assert_eq!(ledger[0].remaining_changes, 1);
            assert_eq!(restarted.state, OverlayState::Staged);
        }
    }

    #[test]
    fn apply_rejects_a_target_changed_after_first_touch() {
        let temporary = tempdir().unwrap();
        let target = temporary.path().join("target");
        let stage = temporary.path().join("stage");
        let upper = stage.join("upper");
        let work = stage.join("work");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("value.txt"), b"original").unwrap();
        let core = crate::OverlayCore::new_with_exclusions_and_preimages(
            vec![target.clone()],
            upper.clone(),
            Some(work.clone()),
            Vec::new(),
            Some(stage.join("preimages")),
        )
        .unwrap();
        core.copy_up(Path::new("value.txt")).unwrap();
        fs::write(upper.join("value.txt"), b"staged").unwrap();
        fs::write(target.join("value.txt"), b"concurrent").unwrap();

        let mut record = OverlayRecord {
            generation: 0,
            id: "conflicting-apply".into(),
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper.clone(),
                work_dir: work,
            },
            merged_dir: stage.join("merged"),
            stage_dir: stage.clone(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };

        drop(core);
        seal_fixture(&record);
        let error = apply_overlay(&mut record).unwrap_err();
        assert!(error.to_string().contains("target changed after staging"));
        assert_eq!(fs::read(target.join("value.txt")).unwrap(), b"concurrent");
        assert_eq!(fs::read(upper.join("value.txt")).unwrap(), b"staged");
        assert!(load_apply_records(&stage).unwrap().is_empty());
    }

    #[test]
    fn selected_child_requires_all_new_directory_ancestors() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let stage = tmp.path().join("stage");
        let upper = stage.join("upper");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(upper.join("parent/nested")).unwrap();
        fs::write(upper.join("parent/nested/selected"), b"selected").unwrap();
        fs::write(upper.join("parent/nested/unselected"), b"unselected").unwrap();
        let record = OverlayRecord {
            generation: 0,
            id: "ancestor-closure".into(),
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper,
                work_dir: stage.join("work"),
            },
            merged_dir: stage.join("merged"),
            stage_dir: stage,
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        let mut selection = ApplySelection {
            paths: vec!["parent/nested/selected".into()],
            ..ApplySelection::default()
        };
        let plan = plan_overlay_apply(&record, std::slice::from_ref(&target), &selection).unwrap();
        assert_eq!(
            plan.selected_paths,
            ["parent", "parent/nested", "parent/nested/selected"]
                .into_iter()
                .map(PathBuf::from)
                .collect()
        );
        selection.excludes = vec!["parent/nested".into()];
        let error =
            plan_overlay_apply(&record, std::slice::from_ref(&target), &selection).unwrap_err();
        // Exclusions cover descendants too, so initial selection rejects this
        // child before ancestor closure. It must not reintroduce the subtree.
        assert!(error.to_string().contains("no staged changes matched"));
    }

    #[test]
    fn target_applied_recovery_ignores_missing_accepted_opaque_marker() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let stage = tmp.path().join("stage");
        let upper = stage.join("upper");
        fs::create_dir_all(target.join("replaced")).unwrap();
        fs::create_dir_all(upper.join("replaced")).unwrap();
        fs::write(target.join("replaced/old"), b"old").unwrap();
        fs::write(upper.join("replaced").join(OPAQUE_WHITEOUT), b"").unwrap();
        fs::write(upper.join("replaced/new"), b"new").unwrap();
        let mut record = OverlayRecord {
            generation: 0,
            id: "opaque-recovery".into(),
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper.clone(),
                work_dir: stage.join("work"),
            },
            merged_dir: stage.join("merged"),
            stage_dir: stage.clone(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        let selection = ApplySelection {
            paths: vec!["replaced".into()],
            ..ApplySelection::default()
        };
        seal_manual_fixture(&record);
        let plan = plan_overlay_apply(&record, std::slice::from_ref(&target), &selection).unwrap();
        let preimages =
            prepare_apply_preimages(&record, &plan.selected_paths, &plan.selected).unwrap();
        let apply_id = "opaque-marker-loss".to_string();
        append_apply_record(
            &record,
            ApplyRecord {
                schema_version: APPLY_LEDGER_SCHEMA_VERSION,
                apply_id: apply_id.clone(),
                created_at_unix_ms: pvisor_core::unix_now_ms(),
                overlay_id: record.id.clone(),
                overlay_generation: record.generation,
                target: target.clone(),
                selection,
                changes: plan.selected.clone(),
                planned_paths: plan.selected_paths.iter().cloned().collect(),
                preimages: preimages.clone(),
                state: ApplyRecordState::Prepared,
                remaining_changes: 0,
            },
        )
        .unwrap();

        let directories = apply_prepared_target(
            &record,
            &plan.selected_paths,
            &preimages,
            &plan.selected,
            &ApplySelection::default(),
            false,
            ApplyTarget {
                apply_id: &apply_id,
                kind: ApplyTargetKind::Directory,
            },
        )
        .unwrap();
        mark_apply_target_applied(&record, &apply_id, directories).unwrap();
        assert!(!target.join("replaced/old").exists());
        assert_eq!(fs::read(target.join("replaced/new")).unwrap(), b"new");

        // Loss of an accepted marker cannot authorize replay after TargetApplied.
        fs::remove_file(upper.join("replaced").join(OPAQUE_WHITEOUT)).unwrap();
        assert_eq!(
            load_apply_records(&stage).unwrap()[0].state,
            ApplyRecordState::TargetApplied
        );

        assert_eq!(
            recover_pending_applies(&mut record, std::slice::from_ref(&target)).unwrap(),
            vec![apply_id]
        );
        assert_eq!(record.state, OverlayState::Applied);
        assert!(!upper.exists());
        assert_eq!(
            load_apply_records(&stage).unwrap()[0].state,
            ApplyRecordState::Committed
        );
    }

    #[test]
    fn glob_excludes_leave_matching_subtrees_staged() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let stage = tmp.path().join("stage");
        let upper = stage.join("upper");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(upper.join("src/generated")).unwrap();
        fs::write(upper.join("src/lib.rs"), b"accepted").unwrap();
        fs::write(upper.join("src/generated/code.rs"), b"pending").unwrap();
        let mut record = OverlayRecord {
            generation: 0,
            id: "glob".into(),
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper.clone(),
                work_dir: stage.join("work"),
            },
            merged_dir: stage.join("merged"),
            stage_dir: stage,
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };

        seal_manual_fixture(&record);
        let outcome = apply_overlay_selected(
            &mut record,
            std::slice::from_ref(&target),
            &ApplySelection {
                includes: vec!["src/**".into()],
                excludes: vec!["src/generated/**".into()],
                ..ApplySelection::default()
            },
        )
        .unwrap();
        assert_eq!(fs::read(target.join("src/lib.rs")).unwrap(), b"accepted");
        assert!(!target.join("src/generated/code.rs").exists());
        assert!(upper.join("src/generated/code.rs").is_file());
        assert!(
            outcome
                .remaining
                .iter()
                .any(|change| change.path == "src/generated/code.rs")
        );
        assert_eq!(record.state, OverlayState::Staged);
    }

    #[test]
    fn opaque_directory_requires_atomic_selection() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let stage = tmp.path().join("stage");
        let upper = stage.join("upper");
        fs::create_dir_all(target.join("replaced")).unwrap();
        fs::create_dir_all(upper.join("replaced")).unwrap();
        fs::write(target.join("replaced/old"), b"old").unwrap();
        fs::write(upper.join("replaced").join(OPAQUE_WHITEOUT), b"").unwrap();
        fs::write(upper.join("replaced/new"), b"new").unwrap();
        let mut record = OverlayRecord {
            generation: 0,
            id: "opaque-select".into(),
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper,
                work_dir: stage.join("work"),
            },
            merged_dir: stage.join("merged"),
            stage_dir: stage,
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };

        seal_manual_fixture(&record);
        let error = plan_overlay_apply(
            &record,
            std::slice::from_ref(&target),
            &ApplySelection {
                paths: vec!["replaced/new".into()],
                ..ApplySelection::default()
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("opaque directory replaced"));

        apply_overlay_selected(
            &mut record,
            std::slice::from_ref(&target),
            &ApplySelection {
                paths: vec!["replaced".into()],
                ..ApplySelection::default()
            },
        )
        .unwrap();
        assert!(!target.join("replaced/old").exists());
        assert_eq!(fs::read(target.join("replaced/new")).unwrap(), b"new");
    }

    #[test]
    fn selective_apply_expands_hard_link_groups() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let stage = tmp.path().join("stage");
        let upper = stage.join("upper");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&upper).unwrap();
        fs::write(upper.join("first"), b"linked").unwrap();
        fs::hard_link(upper.join("first"), upper.join("second")).unwrap();
        let mut record = OverlayRecord {
            generation: 0,
            id: "hard-links".into(),
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper,
                work_dir: stage.join("work"),
            },
            merged_dir: stage.join("merged"),
            stage_dir: stage,
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };

        seal_manual_fixture(&record);
        let outcome = apply_overlay_selected(
            &mut record,
            std::slice::from_ref(&target),
            &ApplySelection {
                paths: vec!["first".into()],
                ..ApplySelection::default()
            },
        )
        .unwrap();
        assert!(outcome.applied.iter().any(|change| change.path == "first"));
        assert!(outcome.applied.iter().any(|change| change.path == "second"));
        assert_eq!(
            fs::metadata(target.join("first")).unwrap().ino(),
            fs::metadata(target.join("second")).unwrap().ino()
        );
        assert_eq!(record.state, OverlayState::Applied);
    }

    #[test]
    fn apply_selection_rejects_parent_traversal() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&upper).unwrap();
        fs::write(upper.join("value"), b"value").unwrap();
        let record = OverlayRecord {
            generation: 0,
            id: "invalid-selection".into(),
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper,
                work_dir: tmp.path().join("work"),
            },
            merged_dir: tmp.path().join("merged"),
            stage_dir: tmp.path().to_path_buf(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        let error = plan_overlay_apply(
            &record,
            std::slice::from_ref(&target),
            &ApplySelection {
                paths: vec!["../outside".into()],
                ..ApplySelection::default()
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("cannot contain `..`"));
    }

    #[test]
    fn changeset_classifies_added_modified_deleted_and_opaque_entries() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir_all(target.join("dir")).unwrap();
        fs::write(target.join("modified.txt"), b"old").unwrap();
        fs::write(target.join("deleted.txt"), b"gone").unwrap();
        fs::write(target.join("dir/lower.txt"), b"lower").unwrap();
        fs::create_dir_all(upper.join("dir")).unwrap();
        fs::write(upper.join("modified.txt"), b"new").unwrap();
        fs::write(upper.join("added.txt"), b"added").unwrap();
        fs::write(upper.join(".wh.deleted.txt"), b"").unwrap();
        fs::write(upper.join("dir/.wh..wh..opq"), b"").unwrap();
        let record = OverlayRecord {
            generation: 0,
            id: "changes".into(),
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper,
                work_dir: tmp.path().join("work"),
            },
            merged_dir: tmp.path().join("merged"),
            stage_dir: tmp.path().to_path_buf(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };

        let changes = overlay_changes(&record, std::slice::from_ref(&target)).unwrap();
        assert!(
            changes
                .iter()
                .any(|change| change.path == "added.txt" && change.kind == ChangeKind::Added)
        );
        assert!(changes.iter().any(|change| {
            change.path == "modified.txt" && change.kind == ChangeKind::Modified
        }));
        assert!(
            changes.iter().any(|change| {
                change.path == "deleted.txt" && change.kind == ChangeKind::Deleted
            })
        );
        assert!(
            changes
                .iter()
                .any(|change| change.path == "dir" && change.kind == ChangeKind::Opaque)
        );
    }

    #[test]
    fn apply_rejects_an_immutable_image_target() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&upper).unwrap();
        fs::write(target.join("system"), b"cached").unwrap();
        fs::write(upper.join("system"), b"changed").unwrap();
        let mut record = OverlayRecord {
            generation: 0,
            id: "immutable".into(),
            target: target.clone(),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper,
                work_dir: tmp.path().join("work"),
            },
            merged_dir: tmp.path().join("merged"),
            stage_dir: tmp.path().to_path_buf(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: true,
            state: OverlayState::Staged,
        };
        seal_manual_fixture(&record);
        let error = apply_overlay(&mut record).unwrap_err();
        assert!(error.to_string().contains("immutable image rootfs"));
        assert_eq!(fs::read(target.join("system")).unwrap(), b"cached");
        assert_eq!(record.state, OverlayState::Staged);
    }

    #[test]
    fn apply_honors_opaque_before_children_and_preserves_posix_types() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let upper = tmp.path().join("upper");
        fs::create_dir_all(target.join("replaced")).unwrap();
        fs::write(target.join("replaced/old"), b"old").unwrap();
        fs::create_dir_all(upper.join("replaced")).unwrap();
        fs::write(upper.join("replaced").join(OPAQUE_WHITEOUT), b"").unwrap();
        fs::write(upper.join("replaced/new"), b"new").unwrap();
        fs::set_permissions(
            upper.join("replaced/new"),
            fs::Permissions::from_mode(0o751),
        )
        .unwrap();
        std::os::unix::fs::symlink("new", upper.join("replaced/link")).unwrap();
        fs::hard_link(upper.join("replaced/new"), upper.join("replaced/hard-link")).unwrap();

        apply_upper_onto_target(&upper, &target).unwrap();

        assert!(!target.join("replaced/old").exists());
        assert_eq!(fs::read(target.join("replaced/new")).unwrap(), b"new");
        assert_eq!(
            fs::read_link(target.join("replaced/link")).unwrap(),
            PathBuf::from("new")
        );
        let original = fs::metadata(target.join("replaced/new")).unwrap();
        let linked = fs::metadata(target.join("replaced/hard-link")).unwrap();
        assert_eq!(original.ino(), linked.ino());
        assert_eq!(original.mode() & 0o777, 0o751);
    }

    #[test]
    fn status_does_not_follow_symlinked_directories() {
        let tmp = tempdir().unwrap();
        let upper = tmp.path().join("upper");
        fs::create_dir_all(&upper).unwrap();
        std::os::unix::fs::symlink(tmp.path(), upper.join("loop")).unwrap();
        let record = OverlayRecord {
            generation: 0,
            id: "t".into(),
            target: tmp.path().join("target"),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper,
                work_dir: tmp.path().join("work"),
            },
            merged_dir: tmp.path().join("merged"),
            stage_dir: tmp.path().to_path_buf(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        let status = overlay_status(&record).unwrap();
        assert_eq!(status.changed_files, 1);
    }

    #[rstest::rstest]
    #[case::before_upper(false)]
    #[case::after_upper(true)]
    fn interrupted_discard_is_terminal_and_retryable(#[case] after_upper: bool) {
        let root = tempdir().unwrap();
        let target = root.path().join("target");
        let upper = root.path().join("upper");
        let mut record = late_conflict_record(&target, &upper);
        fs::create_dir(&target).unwrap();
        fs::write(target.join("kept"), b"accepted").unwrap();
        // A non-directory parent forces a cleanup failure even as root.
        let blocker = root.path().join("blocker");
        fs::write(&blocker, b"blocked").unwrap();
        if after_upper {
            record.upper.work_dir = blocker.join("work");
        } else {
            record.upper.upper_dir = blocker.join("upper");
        }
        if after_upper {
            fs::create_dir(&upper).unwrap();
            fs::write(upper.join("pending"), b"data").unwrap();
        }
        let mut stale = record.clone();
        assert!(discard_overlay(&mut record).is_err());
        let mut reopened = load_overlay_record(&record.stage_dir).unwrap();
        assert_eq!(reopened.state, OverlayState::Discarded);
        assert!(!upper.exists());
        fs::remove_file(&blocker).unwrap();
        fs::create_dir(&blocker).unwrap();
        let remaining = if after_upper {
            &reopened.upper.work_dir
        } else {
            &reopened.upper.upper_dir
        };
        fs::create_dir(remaining).unwrap();
        fs::write(remaining.join("pending"), b"data").unwrap();
        assert!(apply_overlay(&mut stale).is_err());
        assert_eq!(overlay_status(&reopened).unwrap().changed_files, 0);
        assert!(overlay_changes(&reopened, &[]).unwrap().is_empty());
        discard_overlay(&mut reopened).unwrap();
        assert!(!reopened.upper.upper_dir.exists() && !reopened.upper.work_dir.exists());
        assert_eq!(fs::read(target.join("kept")).unwrap(), b"accepted");
        assert!(!target.join("pending").exists());
    }

    #[test]
    fn stale_discard_retry_cannot_clean_a_reused_stage() {
        let root = tempdir().unwrap();
        let upper = root.path().join("upper");
        let mut old = late_conflict_record(&root.path().join("target"), &upper);
        let mut stale = old.clone();
        discard_overlay(&mut old).unwrap();
        let mut new = old.clone();
        new.state = OverlayState::Staged;
        new.generation += 1;
        write_overlay_record(&new).unwrap();
        fs::create_dir(&upper).unwrap();
        fs::write(upper.join("next"), b"new").unwrap();
        assert!(discard_overlay(&mut old).is_err());
        assert!(discard_overlay(&mut stale).is_err());
        assert!(apply_overlay(&mut stale).is_err());
        assert_eq!(fs::read(upper.join("next")).unwrap(), b"new");
    }

    #[test]
    fn discard_clears_upper() {
        let tmp = tempdir().unwrap();
        let upper = tmp.path().join("upper");
        fs::create_dir_all(&upper).unwrap();
        fs::write(upper.join("x"), b"1").unwrap();
        let mut rec = OverlayRecord {
            id: "t".into(),
            generation: 0,
            target: tmp.path().join("target"),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: upper.clone(),
                work_dir: tmp.path().join("work"),
            },
            merged_dir: tmp.path().join("merged"),
            stage_dir: tmp.path().to_path_buf(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        discard_overlay(&mut rec).unwrap();
        assert!(!upper.exists());
        assert_eq!(rec.state, OverlayState::Discarded);
    }

    #[test]
    fn terminal_decisions_are_idempotent_but_cannot_be_reversed() {
        let applied_root = tempdir().unwrap();
        let applied_target = applied_root.path().join("target");
        let applied_upper = applied_root.path().join("upper");
        fs::create_dir_all(&applied_target).unwrap();
        fs::create_dir_all(&applied_upper).unwrap();
        fs::write(applied_upper.join("value"), b"applied").unwrap();
        let mut applied = OverlayRecord {
            id: "applied-run".into(),
            generation: 0,
            target: applied_target,
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: applied_upper,
                work_dir: applied_root.path().join("work"),
            },
            merged_dir: applied_root.path().join("merged"),
            stage_dir: applied_root.path().to_path_buf(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        seal_manual_fixture(&applied);
        apply_overlay(&mut applied).unwrap();
        apply_overlay(&mut applied).unwrap();
        let error = discard_overlay(&mut applied).unwrap_err();
        assert_eq!(
            error.to_string(),
            "overlay applied-run was already applied; drop cannot undo applied changes"
        );
        assert_eq!(applied.state, OverlayState::Applied);

        let dropped_root = tempdir().unwrap();
        let dropped_upper = dropped_root.path().join("upper");
        fs::create_dir_all(&dropped_upper).unwrap();
        fs::write(dropped_upper.join("value"), b"discarded").unwrap();
        let mut dropped = OverlayRecord {
            id: "dropped-run".into(),
            generation: 0,
            target: dropped_root.path().join("target"),
            baseline_lower: None,
            upper: OverlayUpper {
                upper_dir: dropped_upper,
                work_dir: dropped_root.path().join("work"),
            },
            merged_dir: dropped_root.path().join("merged"),
            stage_dir: dropped_root.path().to_path_buf(),
            excluded_paths: Vec::new(),
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        discard_overlay(&mut dropped).unwrap();
        discard_overlay(&mut dropped).unwrap();
        let error = apply_overlay(&mut dropped).unwrap_err();
        assert_eq!(
            error.to_string(),
            "overlay dropped-run was already dropped; apply cannot recover discarded changes"
        );
        assert_eq!(dropped.state, OverlayState::Discarded);
    }
}
