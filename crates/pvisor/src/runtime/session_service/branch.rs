//! Workspace continuation retains files, not a live machine or its credentials.
use super::{ServiceContext, SessionService, StageAccess, lock_selected_session, paths, policy};
use crate::runtime::{ExecutionRecord, SessionLineage, checkpoint};
use crate::{LogicalCheckpoint, OverlayFsSettings, SessionConfig};
use anyhow::{Context, ensure};
use pvisor_journal::api::{DurableFiles, Persistence};
use std::path::{Path, PathBuf};

/// A retained file branch. Source leases are released before launching a child.
pub struct WorkspaceBranch {
    /// Inherited controls and independent staged overlay, without a command override.
    pub config: SessionConfig,
    /// Durable checkpoint pinned by the child's stage.
    pub lineage: SessionLineage,
    /// Boundary the child executor must preserve.
    pub parent_isolation: pvisor_core::IsolationKind,
}

impl SessionService {
    /// Branch a stopped task. The caller owns the source directory lock.
    /// `admit` runs under source leases, before new checkpoint or child writes;
    /// it may reject unsupported controls and reserve a child name, not launch it.
    /// The returned reservation is held through publication by the caller.
    /// A failed copy can leave a pinned partial stage; inspect it before removal.
    pub fn branch_workspace<T>(
        context: &ServiceContext<'_>,
        selected: &ExecutionRecord,
        checkpoint_id: Option<&str>,
        destination: Option<&Path>,
        session_id: &str,
        admit: impl FnOnce(
            &ExecutionRecord,
            &SessionConfig,
            &pvisor_core::FileAccessPolicy,
        ) -> anyhow::Result<T>,
    ) -> anyhow::Result<(WorkspaceBranch, T)> {
        let session = lock_selected_session(context, selected)?;
        ensure!(
            session.as_ref().is_none_or(|(s, _)| s
                .config()
                .overlayfs
                .as_ref()
                .is_none_or(|o| o.prepared_workspace.is_none())),
            "CAPABILITY_UNSUPPORTED: prepared workspace checkpoint fork is not supported; start a fresh Session with the selector"
        );
        let (source, _lease) = context.lock_stopped(selected, StageAccess::Mutate)?;
        let (mut config, required) = policy::workspace_config(&source)?;
        if required {
            config.task.profile = pvisor_core::ExecutionProfile::Safe;
        }
        let parent_isolation = source
            .executor
            .as_ref()
            .context("workspace fork lacks parent executor boundary evidence")?
            .isolation;
        let saved = checkpoint_id
            .map(|id| checkpoint::resolve_checkpoint(&source, id))
            .transpose()?;
        let access = saved
            .as_ref()
            .map(|c| &c.access_policy)
            .or_else(|| source.overlay.as_ref().map(|o| &o.access_policy))
            .context("source has no staged workspace")?;
        let reservation = admit(&source, &config, access)?;
        let cp = match saved {
            Some(saved) => saved,
            None => checkpoint::create_checkpoint(&source, None)?,
        };
        ensure!(
            cp.session_id == source.session_id,
            "foreign workspace checkpoint"
        );
        config.task.workspace = Some(directory(
            source.workspace.as_deref().unwrap_or(&cp.target),
        )?);
        let lowers = cp
            .lower_dirs
            .iter()
            .map(|p| directory(p))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let stage = match destination {
            Some(path) => paths::fork_stage_candidate(path)?,
            None => paths::fork_stage_candidate(&paths::default_storage(&lowers, session_id)?)?,
        };
        ensure!(
            !paths::paths_overlap(&stage, &source.stage_dir())
                && cp
                    .lower_dirs
                    .iter()
                    .chain(&lowers)
                    .all(|lower| !lower.starts_with(&stage)),
            "child stage must not overlap the source Session or contain its filesystem layers"
        );
        config.overlayfs = Some(OverlayFsSettings {
            durability: pvisor_overlay_core::stage::policy(&cp.preimages_snapshot)?,
            recording: pvisor_overlay_core::stage::recording(&cp.preimages_snapshot)?,
            access_policy: cp.access_policy.clone(),
            base: Some(cp.target.clone()),
            compose: cp
                .lower_dirs
                .iter()
                .filter(|p| *p != &cp.target)
                .cloned()
                .collect(),
            stage: Some(stage.clone()),
            commit: crate::OverlayFsCommit::Manual,
            ..Default::default()
        });
        let lineage = materialize(cp, &stage)?;
        Ok((
            WorkspaceBranch {
                config,
                lineage,
                parent_isolation,
            },
            reservation,
        ))
    }

    /// Seed a fresh VM with only the stopped project's files and preimages.
    /// The caller selects a fresh offline VM policy, not the parent's credentials.
    /// A failed copy can leave a pinned partial stage; inspect it before removal.
    pub fn seed_project(
        parent: &Path,
        project: &Path,
        stage: &Path,
    ) -> anyhow::Result<SessionLineage> {
        let parent = directory(parent)?;
        let project = directory(project)?;
        let stage = directory(stage)?;
        ensure!(
            !paths::paths_overlap(&stage, &parent)
                && !paths::paths_overlap(&stage, &project)
                && std::fs::read_dir(&stage)?.next().is_none(),
            "continuation requires an empty stage outside the source and project"
        );
        let selected = crate::resolve_session(Some(&parent), &parent)?;
        let (source, _leases) = ServiceContext::default().lock_checkpoint(&selected)?;
        let overlay = source
            .overlay
            .as_ref()
            .context("source has no staged workspace")?;
        ensure!(
            source.stage_dir() == parent
                && overlay.stage_dir == parent
                && overlay.target == project
                && overlay.upper.path() == parent.join("upper")
                && source
                    .executor
                    .as_ref()
                    .is_some_and(|e| e.isolation == pvisor_core::IsolationKind::VirtualMachine)
                && source.overlay_lowers.iter().all(|lower| lower == &project)
                && !overlay.protect_target
                && overlay.baseline_lower.is_none()
                && pvisor_overlay_core::apply::load_apply_records(&parent)?.is_empty(),
            "expected an unapplied VM proposal for this project"
        );
        materialize(checkpoint::create_checkpoint(&source, None)?, &stage)
    }
}

fn directory(path: &Path) -> anyhow::Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("resolve pVisor workspace {}", path.display()))?;
    ensure!(
        path.is_dir(),
        "pVisor workspace must be a directory: {}",
        path.display()
    );
    Ok(path)
}

fn materialize(cp: LogicalCheckpoint, stage: &Path) -> anyhow::Result<SessionLineage> {
    ensure!(
        !stage.try_exists()? || std::fs::read_dir(stage)?.next().is_none(),
        "child stage must be empty or absent: {}",
        stage.display()
    );
    Persistence::create_dir_all_durable(stage)?;
    // The pin arbitrates competing copies, not ownership of the destination directory.
    checkpoint::pin_checkpoint(&cp, stage)?;
    checkpoint::restore_logical_checkpoint(&cp, &stage.join("upper"), &stage.join("preimages"))
        .with_context(|| {
            format!(
                "workspace copy failed; inspect pinned stage {}",
                stage.display()
            )
        })?;
    Ok(SessionLineage {
        parent_session_id: cp.session_id,
        checkpoint_id: cp.checkpoint_id,
    })
}
