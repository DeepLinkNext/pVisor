//! Optional shadow archive. Only the native completion receipt authorizes capture.
use super::completion::{Completion, read_file};
use super::session_service::{ProjectApplyScope, paths::canonical_candidate};
use super::{ExecutionRecord, OverlayHint, OverlayState};
use anyhow::{Context, Result, ensure};
use pvisor_core::{
    ExecutionState,
    overlay::{ChangeEntryType, StageDurability},
    persistence::Persistence,
};
pub use pvisor_overlay_core::stage::lsm::{
    Edit as StageEdit, Revision as StageRevision, StageMetadata, StagePack,
};
use pvisor_overlay_core::{OverlayCore, apply::ImmutableWorkspace, stage::lsm::LsmStage};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

const CATALOG: &str = "history.json";

/// Binding of an archived file proposal to its completed execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExecutionRevision {
    /// Session that owns this execution.
    pub session_id: String,
    /// Execution identity, distinct from the stable Session identity.
    pub execution_id: String,
    /// Native overlay generation at completion, before any manual writeback.
    pub generation: u64,
    /// Digest from the validated completion receipt.
    pub bundle_blake3: String,
    /// Observed execution outcome; a saved revision does not imply success.
    pub state: ExecutionState,
    /// Content revision, meaningful only within this archive.
    pub revision: StageRevision,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u32,
    project: ProjectApplyScope,
    genesis: StageRevision,
    entries: Vec<ExecutionRevision>,
}

impl Catalog {
    fn save(&self, root: &Path) -> Result<()> {
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= 64 << 20, "stage history catalog full");
        Persistence::atomic_write(&root.join(CATALOG), &bytes, 0o600)
    }
}

struct Archive {
    store: LsmStage,
    catalog: Catalog,
    uncertain: bool,
}

/// Host-only, single-project archive of staged regular files, not a copy of
/// the project. Share one owner via `Arc` across launches. Keep it outside
/// all workload-visible paths; it retains data even after manual apply/drop.
/// Calls serialize with publication and may block on disk. No pruning or
/// automatic recovery of missed captures. Drop all owners before reopening.
pub struct StageHistory {
    root: PathBuf,
    archive: Mutex<Archive>,
}

fn separate(root: &Path, path: &Path) -> Result<()> {
    let path = canonical_candidate(path)?;
    ensure!(
        !root.starts_with(&path) && !path.starts_with(root),
        "stage history overlaps workspace or execution storage"
    );
    Ok(())
}

impl StageHistory {
    /// Create a new private archive under an existing trusted parent. The
    /// project must be an existing canonical non-root directory. On failure
    /// keep any partially initialized directory unpublished.
    pub fn create(directory: &Path, project: &Path) -> Result<Self> {
        let project = ProjectApplyScope::capture(project)?;
        let root = canonical_candidate(directory)?;
        separate(&root, &project.root)?;
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        Persistence::sync_directory(root.parent().context("history parent missing")?)?;
        let store = LsmStage::create(&root)?;
        let catalog = Catalog {
            version: 1,
            project,
            genesis: store.head(),
            entries: Vec::new(),
        };
        catalog.save(&root)?;
        Ok(Self {
            root,
            archive: Mutex::new(Archive {
                store,
                catalog,
                uncertain: false,
            }),
        })
    }

    /// Reopen an exclusively owned archive. The catalog is trusted local
    /// metadata; validate every published receipt against the rebuilt store.
    /// Uncatalogued commits from interrupted captures remain invisible.
    pub fn open(directory: &Path) -> Result<Self> {
        let metadata = fs::symlink_metadata(directory)?;
        // SAFETY: geteuid takes no arguments and has no caller preconditions.
        let uid = unsafe { libc::geteuid() };
        ensure!(
            metadata.is_dir() && metadata.mode() & 0o077 == 0 && metadata.uid() == uid,
            "expected private owned stage history"
        );
        let root = directory.canonicalize()?;
        let load = || -> Result<Catalog> {
            let catalog: Catalog = serde_json::from_slice(&read_file(&root.join(CATALOG))?)?;
            ensure!(
                catalog.version == 1 && catalog.genesis.number() == 0,
                "invalid history header"
            );
            Ok(catalog)
        };
        let store = LsmStage::open(&root, load()?.genesis)?;
        // Reread under the FORMAT lock; another owner may have just exited.
        let catalog = load()?;
        {
            let mut revisions = store.history();
            ensure!(
                revisions.next() == Some(catalog.genesis),
                "foreign history catalog"
            );
            let mut ids = std::collections::BTreeSet::new();
            for entry in &catalog.entries {
                let branch = store.branch_root(entry.revision)?;
                ensure!(
                    ids.insert((&entry.session_id, &entry.execution_id))
                        && (branch == catalog.genesis
                            || store.parent(branch)? == Some(catalog.genesis))
                        && revisions.any(|r| r == entry.revision),
                    "invalid history binding"
                );
            }
        }
        Ok(Self {
            root,
            archive: Mutex::new(Archive {
                store,
                catalog,
                uncertain: false,
            }),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Archive>> {
        let archive = self
            .archive
            .lock()
            .map_err(|_| anyhow::anyhow!("stage history lock poisoned"))?;
        ensure!(
            !archive.uncertain,
            "reopen stage history after uncertain publication"
        );
        Ok(archive)
    }

    /// Return successful captures in archive publication order. Missing
    /// executions are not evidence of an empty proposal.
    pub fn entries(&self) -> Result<Vec<ExecutionRevision>> {
        Ok(self.lock()?.catalog.entries.clone())
    }

    /// Host capture timestamp in Unix milliseconds for a published proposal.
    /// Legacy proposals without a recorded commit time return `None`.
    pub fn committed_at(&self, revision: StageRevision) -> Result<Option<u64>> {
        Ok(self.checked(revision)?.store.committed_at(revision)?)
    }

    /// Resolve `session`, `session@NUMBER` or `session@RFC3339` to a published
    /// proposal, never a raw store commit. The time is the host commit time,
    /// not executor exit. This does not resolve CLI paths or container names.
    pub fn resolve(&self, selector: &str) -> Result<ExecutionRevision> {
        let archive = self.lock()?;
        Ok(archive.resolve(selector)?.clone())
    }

    /// Pin a published proposal and create a private delta under one owner
    /// lock. This does not start a process or reconstruct the project's lower.
    /// Retain the returned branch receipt to reopen it across owner restarts.
    pub fn fork(&self, selector: &str) -> Result<StageBranch<'_>> {
        let mut archive = self.lock()?;
        let parent = archive.resolve(selector)?.revision;
        let head = archive.store.fork(parent)?;
        Ok(StageBranch {
            history: self,
            head,
        })
    }

    /// Squash `(base, tip]` from one Session into a private baseline. Both
    /// selectors must resolve to published proposals on one ancestry. Keeps
    /// existing execution bindings intact and does not register an Execution.
    pub fn compact_range(&self, base: &str, tip: &str) -> Result<StageBranch<'_>> {
        let mut archive = self.lock()?;
        let base = archive.resolve(base)?;
        let tip = archive.resolve(tip)?;
        ensure!(
            base.session_id == tip.session_id,
            "cannot compact across sessions"
        );
        let (base, tip) = (base.revision, tip.revision);
        let head = archive.store.compact_range(base, tip)?;
        Ok(StageBranch {
            history: self,
            head,
        })
    }

    /// Resume a private delta by its trusted current receipt. Reject main,
    /// stale, foreign and unbound revisions. Never advance a stale writer.
    pub fn resume_branch(&self, head: StageRevision) -> Result<StageBranch<'_>> {
        let archive = self.lock()?;
        ensure!(
            archive.store.branch_head(head)? == head,
            "stale stage branch"
        );
        let mut root = archive.store.branch_root(head)?;
        loop {
            let base = archive
                .store
                .parent(root)?
                .context("not a private stage branch")?;
            if archive.catalog.entries.iter().any(|e| e.revision == base) {
                break;
            }
            root = archive.store.branch_root(base)?;
        }
        Ok(StageBranch {
            history: self,
            head,
        })
    }

    fn checked(&self, revision: StageRevision) -> Result<MutexGuard<'_, Archive>> {
        let archive = self.lock()?;
        ensure!(
            archive
                .catalog
                .entries
                .iter()
                .any(|e| e.revision == revision),
            "unknown archived execution"
        );
        Ok(archive)
    }

    /// Enumerate the staged regular-file paths in a published revision.
    pub fn paths(&self, revision: StageRevision) -> Result<Vec<PathBuf>> {
        Ok(self.checked(revision)?.store.paths(revision)?)
    }

    /// Read an archived file by canonical relative path. `None` means it
    /// was not a staged regular file, not necessarily absent from the project.
    pub fn read(&self, revision: StageRevision, path: &Path) -> Result<Option<Vec<u8>>> {
        Ok(self.checked(revision)?.store.read(revision, path)?)
    }

    /// No-follow attributes of an archived regular file, if recorded. Older
    /// content-only captures return `None`, as do absent paths.
    pub fn metadata(&self, revision: StageRevision, path: &Path) -> Result<Option<StageMetadata>> {
        Ok(self.checked(revision)?.store.metadata(revision, path)?)
    }

    /// Compare archived proposal contents only. Never reads the live target.
    pub fn diff(&self, from: StageRevision, to: StageRevision) -> Result<Vec<PathBuf>> {
        let archive = self.checked(from)?;
        ensure!(
            archive.catalog.entries.iter().any(|e| e.revision == to),
            "unknown archived execution"
        );
        Ok(archive.store.diff(from, to)?)
    }

    /// Copy a revision's staged regular files into an owned temporary tree.
    /// This is not a merged workspace or an Apply operation.
    pub fn checkout(&self, revision: StageRevision, parent: &Path) -> Result<tempfile::TempDir> {
        let archive = self.checked(revision)?;
        separate(&archive.catalog.project.root, parent)?;
        Ok(archive.store.checkout(revision, parent)?)
    }

    pub(super) fn validate(&self, hint: &OverlayHint, storage: Option<&Path>) -> Result<()> {
        let archive = self.lock()?;
        let project = &archive.catalog.project;
        project.validate()?;
        ensure!(
            hint.lower_dirs.as_slice() == std::slice::from_ref(&project.root)
                && !hint.auto_apply
                && !hint.auto_discard
                && !hint.protect_target
                && hint.execution_snapshot.is_none()
                && hint.durability != Some(StageDurability::Ephemeral),
            "stage history requires one retained manual project overlay"
        );
        let stage = hint
            .stage_dir
            .as_deref()
            .context("stage history requires explicit staging")?;
        for path in [
            Some(stage),
            storage,
            hint.upper_dir.as_deref(),
            hint.work_dir.as_deref(),
            hint.merged_dir.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            ensure!(
                path.is_absolute(),
                "stage history requires absolute storage paths"
            );
            separate(&self.root, path)?;
        }
        Ok(())
    }

    pub(super) fn record(&self, record: &ExecutionRecord) -> Result<()> {
        let (receipt, bundle) =
            Completion::load_with_bundle(record, None)?.context("missing completion")?;
        let overlay = record.overlay.as_ref().context("missing overlay")?;
        let summary = bundle.filesystem.context("missing completed filesystem")?;
        let mut archive = self.lock()?;
        let project = &archive.catalog.project;
        project.validate()?;
        ensure!(
            record.project_apply_scope.as_ref() == Some(project)
                && overlay.target == project.root
                && summary.target == overlay.target
                && summary.upper == overlay.upper.path()
                && summary.state == OverlayState::Staged
                && overlay.state == OverlayState::Staged
                && !overlay.auto_apply
                && !overlay.auto_discard,
            "stage history workspace mismatch"
        );
        let execution = receipt.result.execution_id.as_str();
        if let Some(old) = archive
            .catalog
            .entries
            .iter()
            .find(|e| e.session_id == record.session_id && e.execution_id == execution)
        {
            ensure!(
                old.generation == overlay.generation && old.bundle_blake3 == receipt.bundle_blake3,
                "conflicting execution history"
            );
            return Ok(());
        }
        ImmutableWorkspace::capture(overlay)?;
        ensure!(
            super::overlay_changes(overlay, &record.overlay_lowers)? == summary.changes,
            "sealed proposal differs from completion"
        );
        let paths: Vec<_> = summary
            .changes
            .iter()
            .filter(|c| c.new_type == Some(ChangeEntryType::File))
            .map(|c| c.relative_path())
            .collect();
        let core = OverlayCore::open_existing(
            record.overlay_lowers.clone(),
            overlay.upper.path().to_owned(),
            None,
            overlay.excluded_paths.clone(),
            None,
        )?
        .with_access_policy(&overlay.access_policy);
        let head = archive.session_head(&record.session_id)?;
        let revision = archive.store.capture_upper_on(head, &core, &paths)?;
        archive.catalog.entries.push(ExecutionRevision {
            session_id: record.session_id.clone(),
            execution_id: execution.to_owned(),
            generation: overlay.generation,
            bundle_blake3: receipt.bundle_blake3,
            state: receipt.result.state,
            revision,
        });
        archive.uncertain = true;
        archive.catalog.save(&self.root)?;
        archive.uncertain = false;
        Ok(())
    }
}

impl Archive {
    fn session_head(&mut self, session: &str) -> Result<StageRevision> {
        if let Some(entry) = self
            .catalog
            .entries
            .iter()
            .rev()
            .find(|e| e.session_id == session)
        {
            return Ok(self.store.branch_head(entry.revision)?);
        }
        let empty = self.catalog.genesis;
        if self.store.head() == empty {
            return Ok(empty);
        }
        // Each proposal is a complete upper, not a delta over another session.
        Ok(self.store.fork(empty)?)
    }

    fn resolve(&self, selector: &str) -> Result<&ExecutionRevision> {
        let (session, at) = match selector.rsplit_once('@') {
            Some((session, at)) => (session, Some(at)),
            None => (selector, None),
        };
        ensure!(
            !session.is_empty() && !session.contains('@'),
            "invalid history session"
        );
        let mut entries = self
            .catalog
            .entries
            .iter()
            .rev()
            .filter(|e| e.session_id == session);
        let Some(at) = at else {
            return entries.next().context("no published history for session");
        };
        ensure!(!at.is_empty(), "empty revision selector");
        if at.bytes().all(|b| b.is_ascii_digit()) {
            let number = at.parse::<u64>()?;
            return entries
                .find(|e| e.revision.number() == number)
                .context("revision not published for session");
        }
        let instant = chrono::DateTime::parse_from_rfc3339(at)
            .context("expected a revision or RFC 3339 time")?;
        let cutoff = u64::try_from(instant.timestamp_millis())?;
        let latest = entries.next().context("no published history for session")?;
        let head = self.store.branch_head(latest.revision)?;
        let selected = self.store.at_time(head, cutoff)?;
        std::iter::once(latest)
            .chain(entries)
            .find(|e| e.revision == selected)
            .context("no published revision at requested time")
    }
}

/// A private writable timeline over archived regular files. Dropping the
/// handle releases no history. Branch writes do not become execution records.
pub struct StageBranch<'a> {
    history: &'a StageHistory,
    head: StageRevision,
}

impl<'a> StageBranch<'a> {
    /// Last successful commit on this handle. Persist this receipt for resume.
    pub fn head(&self) -> StageRevision {
        self.head
    }

    /// Open the current cut as a read-only pack without copying file data.
    /// Only a freshly compacted root qualifies; later edits require another
    /// compact or the original root receipt. The view outlives this handle.
    pub fn pack(&self) -> Result<StagePack> {
        Ok(StagePack::open(&self.history.root, self.head)?)
    }

    /// Read through the private delta and pinned ancestry at this handle's cut.
    pub fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        Ok(self.history.lock()?.store.read(self.head, path)?)
    }

    /// Enumerate visible regular files after masking inherited deletions.
    pub fn paths(&self) -> Result<Vec<PathBuf>> {
        Ok(self.history.lock()?.store.paths(self.head)?)
    }

    /// Publish edits only if this handle still owns the current branch cut.
    /// A failed durable publication can require reopening the archive.
    pub fn commit(&mut self, edits: &[StageEdit<'_>]) -> Result<StageRevision> {
        self.head = self.history.lock()?.store.commit_on(self.head, edits)?;
        Ok(self.head)
    }

    /// Start a nested timeline at this exact revision without copying payloads.
    pub fn fork(&self) -> Result<StageBranch<'a>> {
        let head = self.history.lock()?.store.fork(self.head)?;
        Ok(StageBranch {
            history: self.history,
            head,
        })
    }

    /// Flatten the private timeline from its original parent through this
    /// handle's pinned head. The existing handle and siblings are unchanged.
    pub fn compact(&self) -> Result<StageBranch<'a>> {
        let mut archive = self.history.lock()?;
        let root = archive.store.branch_root(self.head)?;
        let base = archive
            .store
            .parent(root)?
            .context("missing private branch parent")?;
        let head = archive.store.compact_range(base, self.head)?;
        Ok(StageBranch {
            history: self.history,
            head,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use std::sync::Arc;

    #[test]
    fn stage_history_never_publishes_a_revision_without_a_catalog_entry() -> Result<()> {
        use pvisor_overlay_core::stage::lsm::Edit;
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().canonicalize()?;
        let project = root.join("project");
        fs::create_dir(&project)?;
        let archive = root.join("archive");
        let history = StageHistory::create(&archive, &project)?;
        let orphan = history
            .lock()?
            .store
            .commit(&[Edit::Put(Path::new("example"), b"unbound")])?;
        drop(history);
        let reopened = StageHistory::open(&archive)?;
        assert!(reopened.entries()?.is_empty());
        assert!(reopened.read(orphan, Path::new("example")).is_err());
        assert!(reopened.paths(orphan).is_err());
        assert!(reopened.diff(orphan, orphan).is_err());
        assert!(reopened.resume_branch(orphan).is_err());
        assert!(reopened.fork("history@1").is_err());
        Ok(())
    }

    #[rstest]
    #[case::ephemeral("ephemeral")]
    #[case::auto_apply("apply")]
    #[case::auto_drop("drop")]
    #[case::no_stage("missing")]
    #[case::other_target("target")]
    #[case::archive_as_upper("upper")]
    #[case::archive_inside_storage("storage")]
    fn stage_history_rejects_unsupported_launches(#[case] case: &str) -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().canonicalize()?;
        let project = root.join("project");
        fs::create_dir(&project)?;
        let archive = root.join("archive");
        let history = Arc::new(StageHistory::create(&archive, &project)?);
        let stage = root.join("stage");
        let mut hint = OverlayHint {
            lower_dirs: vec![project],
            stage_dir: Some(stage.clone()),
            ..Default::default()
        };
        let mut storage = stage.clone();
        match case {
            "ephemeral" => hint.durability = Some(StageDurability::Ephemeral),
            "apply" => hint.auto_apply = true,
            "drop" => hint.auto_discard = true,
            "missing" => hint.stage_dir = None,
            "target" => hint.lower_dirs = vec![root.clone()],
            "upper" => hint.upper_dir = Some(archive.join("upper")),
            "storage" => storage = root,
            _ => unreachable!(),
        }
        let runtime = crate::PVisor::builder()
            .stage_history(history.clone())
            .storage(storage)
            .overlay(hint)
            .build();
        let spec = pvisor_core::SessionSpec::process("history", "test", "true");
        assert!(runtime.session(spec).is_err());
        assert!(!stage.try_exists()?);
        assert!(history.entries()?.is_empty());
        Ok(())
    }
}
