//! One stopped upper, its proposal and the observations required to fork it.
use super::Workspace;
use super::{
    ApplyLedger, ApplyRecordState, ChangeSet, OverlayError, OverlayRecord, OverlayState,
    changeset::Projection, checked_snapshot_source, load_apply_ledger, remove_path,
    snapshot_destination, upper_inventory,
};
use crate::{PathPreimage, stage};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    path::{Path, PathBuf},
};

/// A generation viewed under its owner's stage lease. The physical upper may
/// retain accepted paths. Only the selected manifest defines the exported tree.
pub struct ImmutableWorkspace<'a> {
    upper: &'a Path,
    changes: ChangeSet,
    journal: PathBuf,
    baseline: Workspace,
}

fn invalid(message: &str) -> OverlayError {
    OverlayError::InvalidState(message.into())
}

pub(crate) fn require_unbound(journal: &Path) -> std::io::Result<()> {
    let directory = journal
        .parent()
        .ok_or_else(|| std::io::Error::other("missing workspace parent"))?;
    let ledger = load_apply_ledger(directory).map_err(std::io::Error::other)?;
    if ledger.source.is_some() || ledger.has_pending() {
        return Err(std::io::Error::other("resume workspace before resealing"));
    }
    Ok(())
}

pub(crate) fn project_baseline(
    journal: &Path,
    observations: &mut Vec<PathPreimage>,
) -> Result<(), OverlayError> {
    if let Some(directory) = journal.parent()
        && super::apply_ledger_path(directory).try_exists()?
        && let Some(set) = stage::read_changeset(journal)?
    {
        load_apply_ledger(directory)?.project(&set, observations);
    }
    Ok(())
}

impl ApplyLedger {
    // Only committed batches release first observations. A retained child
    // still needs the published identity of each of its ancestors.
    pub(super) fn project(&self, set: &ChangeSet, observations: &mut Vec<PathPreimage>) {
        let Some(source) = self.source.as_ref().filter(|s| s.id == set.id) else {
            return;
        };
        let committed = || {
            self.records[source.start..]
                .iter()
                .filter(|a| a.state == ApplyRecordState::Committed)
        };
        let accepted: BTreeSet<_> = committed()
            .flat_map(|a| a.planned_paths.iter().map(PathBuf::as_path))
            .collect();
        let replaced: BTreeSet<_> = committed()
            .flat_map(|a| &a.changes)
            .filter(|c| super::replaces_directory(c))
            .map(|c| c.relative_path())
            .collect();
        let mut parents = BTreeSet::new();
        for path in set
            .changes
            .iter()
            .map(|c| c.relative_path())
            .filter(|p| !accepted.contains(p.as_path()))
        {
            parents.extend(path.ancestors().skip(1).map(Path::to_owned));
        }
        observations.retain_mut(|item| {
            let path = item.relative_path();
            if !parents.contains(&path)
                && (accepted.contains(path.as_path())
                    || path.ancestors().any(|p| replaced.contains(p)))
            {
                return false;
            }
            if !source.directories.is_empty()
                && let Some(state) = source.directories.get(&super::path_digest(&path))
            {
                item.state.clone_from(state);
            }
            true
        });
    }
}

impl<'a> ImmutableWorkspace<'a> {
    /// Freeze the logical view of a stopped or quiesced stage. Hold its lease
    /// and exclude writers until the view is dropped. An active stage stays open
    /// and pins its complete metadata index before exporting the first view.
    pub fn capture(record: &'a OverlayRecord) -> Result<Self, OverlayError> {
        let ledger = load_apply_ledger(&record.stage_dir)?;
        if ledger.has_pending() {
            return Err(invalid("pending apply must be recovered before checkpoint"));
        }
        let upper = record.upper.path();
        let journal = record.stage_dir.join("preimages");
        let (changes, baseline) = match record.state {
            OverlayState::Staged => {
                let (mut set, mut baseline) = stage::check_sealed(&journal, None)?;
                baseline.check_record(record)?;
                ledger.check_source(&set, record)?;
                let entries = upper_inventory(upper)?;
                set.validate_layout(&entries)?;
                baseline.project(&ledger, &set);
                set.select(&ledger)?;
                set.verify(upper, &set.changes, &entries)?;
                (set, baseline)
            }
            OverlayState::Active => {
                stage::require_persistent(&journal)?;
                let mut baseline = stage::drain(&journal)?;
                baseline.check_record(record)?;
                let set = ChangeSet::capture(upper, &mut baseline)?;
                baseline.save_active(&journal, &set)?;
                (set, baseline)
            }
            _ => return Err(invalid("terminal workspace cannot be checkpointed")),
        };
        Ok(Self {
            upper,
            changes,
            journal,
            baseline,
        })
    }

    pub(super) fn export(&self, destination: &Path) -> Result<(), OverlayError> {
        checked_snapshot_source(self.upper, destination)?;
        checked_snapshot_source(&self.journal, destination)?;
        remove_path(destination)?;
        self.materialize(destination)
    }

    fn materialize(&self, destination: &Path) -> Result<(), OverlayError> {
        let parent = super::apply_parent(destination)?;
        fs::create_dir_all(parent)?;
        fs::create_dir(destination)?;
        self.changes.materialize(self.upper, destination)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }

    /// Write the remaining upper and baseline into a fresh, unpublished directory.
    /// Publish the containing directory on success and discard it on failure.
    pub fn checkpoint(self, destination: &Path) -> Result<(), OverlayError> {
        self.write(&destination.join("upper"), &destination.join("preimages"))
    }

    /// Create a private branch from a pinned checkpoint. Source and destination
    /// trees must be disjoint and stable. The child owns every writable inode.
    /// On failure discard the unpublished child before retrying.
    pub fn branch(
        upper: &'a Path,
        journal: &Path,
        child_upper: &Path,
        child_journal: &Path,
    ) -> Result<(), OverlayError> {
        let (changes, baseline) = stage::check_sealed(journal, None)?;
        let entries = upper_inventory(upper)?;
        changes.validate_layout(&entries)?;
        changes.verify(upper, &changes.changes, &entries)?;
        Self {
            upper,
            changes,
            journal: journal.to_owned(),
            baseline,
        }
        .write(child_upper, child_journal)
    }

    fn write(self, upper: &Path, child: &Path) -> Result<(), OverlayError> {
        for source in [self.upper, &self.journal] {
            checked_snapshot_source(source, upper)?;
            checked_snapshot_source(source, child)?;
        }
        let (a, b) = (snapshot_destination(upper)?, snapshot_destination(child)?);
        if a.starts_with(&b) || b.starts_with(&a) {
            return Err(invalid("overlapping workspace destinations"));
        }
        let policy = stage::policy(&self.journal)?;
        if upper.try_exists()? || child.try_exists()? {
            return Err(invalid("workspace destination must be fresh"));
        }
        self.materialize(upper)?;
        let parent = super::apply_parent(child)?;
        fs::create_dir_all(parent)?;
        fs::create_dir(child)?;
        stage::seed(child, policy, self.changes, self.baseline)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Resume {
    upper: Option<Projection>,
    journal: Projection,
}

// Publish the detached seal last. It is the commit point for both directories.
pub(crate) fn prepare_writer(
    upper: &Path,
    journal: &Path,
    mut set: ChangeSet,
    mut baseline: Workspace,
) -> Result<(), OverlayError> {
    let directory = journal
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut ledger = load_apply_ledger(directory)?;
    if ledger.has_pending() {
        return Err(invalid(
            "pending apply must be recovered before workspace resume",
        ));
    }
    let Some(source) = &ledger.source else {
        return Ok(());
    };
    let detached = source.id != set.id;
    if detached && ledger.resume.is_none() {
        return Err(invalid("workspace generation changed"));
    }
    let retired = ledger
        .records
        .last()
        .is_some_and(|a| a.remaining_changes == 0)
        && !upper.try_exists()?;
    if !detached {
        if super::changeset::identity(journal)? != source.journal {
            return Err(invalid("workspace journal changed"));
        }
        baseline.project(&ledger, &set);
        if !retired {
            let original = super::changeset::identity(upper)? == source.upper;
            let entries = upper_inventory(upper)?;
            if original {
                set.validate_layout(&entries)?;
            } else if ledger.resume.is_none() {
                return Err(invalid("workspace upper changed"));
            }
            set.select(&ledger)?;
            if !original {
                set.validate_layout(&entries)?;
            }
            set.verify(upper, &set.changes, &entries)?;
            if set.changes.is_empty() {
                return Err(invalid("cannot resume a fully accepted workspace"));
            }
        } else {
            set.select(&ledger)?;
        }
        if ledger.resume.is_none() {
            ledger.resume = Some(Resume {
                upper: (!retired)
                    .then(|| Projection::reserve(upper, source.upper))
                    .transpose()?,
                journal: Projection::reserve(journal, source.journal)?,
            });
            ledger.persist_in(directory)?;
        }
    }
    let resume = ledger
        .resume
        .as_ref()
        .ok_or_else(|| invalid("missing view identity"))?;
    if let Some(view) = &resume.upper {
        view.publish(
            upper,
            |next| set.link(upper, next),
            #[cfg(test)]
            "view",
        )?;
    }
    resume.journal.publish(
        journal,
        |next| {
            if detached {
                return Err(invalid("unexpected detached workspace"));
            }
            stage::seed(next, stage::policy(journal)?, set, baseline)?;
            Ok(())
        },
        #[cfg(test)]
        "journal",
    )?;
    ledger.source = None;
    ledger.resume = None;
    ledger.persist_in(directory)
}
