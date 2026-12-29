use super::{
    ApplySummary, ServiceContext, SessionSelection, SessionService, check_selected_record,
};
use crate::RunBundle;
use crate::runtime::RunRecord;
use anyhow::Context;
use pvisor_core::overlay::{ApplyRecordState, ChangeEntry, ChangeKind, OverlayState};

/// Read-only writeback evidence. Paths are relative to the recorded overlay
/// target, not necessarily the project. No target files are read or replayed.
#[derive(serde::Serialize)]
pub struct ApplyHistory {
    /// History format version, independent of the status schema.
    pub schema_version: u16,
    /// Run whose current stage was inspected.
    pub session_id: String,
    /// Selected execution when recorded.
    pub execution_id: Option<String>,
    /// Recorded overlay root for interpreting paths.
    pub target: std::path::PathBuf,
    /// Current disposition, including a terminal discard.
    pub stage_state: OverlayState,
    /// Aggregate phase counts.
    pub summary: ApplySummary,
    /// Oldest to newest. A prepared batch does not prove any path was written.
    pub batches: Vec<ApplyBatch>,
}

/// Historical batch projection without private preimages.
#[derive(serde::Serialize)]
pub struct ApplyBatch {
    /// Stable ledger identifier.
    pub apply_id: String,
    /// Stage generation at admission.
    pub generation: u64,
    /// Last durable phase, not proof that files still match today.
    pub phase: ApplyRecordState,
    /// Recorded changes, including paths needed by the selection.
    pub changes: Vec<ChangeEntry>,
}

pub struct ReviewRequest {
    pub session: SessionSelection,
    pub checkpoint: Option<String>,
}
#[derive(Debug, serde::Serialize)]
pub struct ReviewContext {
    pub session_id: String,
    pub execution_id: Option<String>,
    pub checkpoint_id: Option<String>,
    pub workspace_generation: Option<u64>,
    /// Content-bound apply plan for this stopped workspace, absent for
    /// checkpoints, terminal stages or an inventory that cannot be confirmed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_id: Option<String>,
    /// Reason this view cannot supply a review ID; never a new authorization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<&'static str>,
    /// Current ledger summary, omitted for historical views and unreadable evidence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apply_summary: Option<ApplySummary>,
    pub file_view: &'static str,
    pub execution_evidence: &'static str,
}
/// A retained Execution has no committed completion, so review cannot claim a result.
/// Read-only status can reconcile an existing receipt; it cannot invent a missing one.
#[derive(Debug, serde::Serialize, thiserror::Error)]
#[error("Session {session_id} review is UNKNOWN: {reason}")]
pub struct ReviewUnavailable {
    /// Selected Session identity, checked against the locked current record.
    pub session_id: String,
    /// Selected Execution identity, when the record carries one.
    pub execution_id: Option<String>,
    /// Retained stage; no cleanup or workspace mutation is authorized by this error.
    pub stage: std::path::PathBuf,
    /// Why execution evidence cannot currently be reviewed.
    pub reason: &'static str,
}

pub struct ReviewResponse {
    pub record: RunRecord,
    pub bundle: RunBundle,
    pub context: ReviewContext,
    // Keep the chosen file view stable through frontend diff rendering.
    _lease: crate::runtime::registry::RunLease,
}
impl ReviewResponse {
    /// Borrow review data while this response retains the selected file-view lease.
    pub fn view(&self) -> (&RunRecord, &RunBundle, &ReviewContext) {
        (&self.record, &self.bundle, &self.context)
    }
}
impl SessionService {
    /// Inspect a stopped stage under its execution lease, independently of
    /// Bundle availability. Missing authority or invalid ledger data is an
    /// error, never an empty history. This does not recover a pending batch.
    pub fn apply_history(
        context: &ServiceContext<'_>,
        session: &SessionSelection,
    ) -> anyhow::Result<ApplyHistory> {
        let selected = Self::resolve(context, session)?;
        let (record, _lease) = selected.observe_current()?;
        check_selected_record(&selected, &record)?;
        context.check(&record)?;
        record.require_stopped()?;
        let overlay = record.overlay.as_ref().context("no retained stage")?;
        let ledger = crate::runtime::load_apply_records(&overlay.stage_dir)
            .context("writeback history unavailable; preserve the stage, ledger and target; do not retry or discard")?;
        anyhow::ensure!(
            ledger
                .iter()
                .all(|r| r.overlay_id == overlay.id && r.target == overlay.target),
            "writeback history does not match the selected overlay; preserve the stage and target"
        );
        Ok(ApplyHistory {
            schema_version: 1,
            session_id: record.run_id,
            execution_id: record.execution_id,
            target: overlay.target.clone(),
            stage_state: overlay.state,
            summary: ApplySummary::from_ledger(&ledger),
            batches: ledger
                .into_iter()
                .map(|r| ApplyBatch {
                    apply_id: r.apply_id,
                    generation: r.overlay_generation,
                    phase: r.state,
                    changes: r.changes,
                })
                .collect(),
        })
    }

    pub fn review(
        context: &ServiceContext<'_>,
        request: ReviewRequest,
    ) -> anyhow::Result<ReviewResponse> {
        let selected = Self::resolve(context, &request.session)?;
        let (mut record, _lease) = selected.lock_current()?;
        check_selected_record(&selected, &record)?;
        context.check(&record)?;
        if record.state == crate::RunRecordState::Unknown {
            return Err(ReviewUnavailable {
                session_id: record.run_id.clone(),
                execution_id: record.execution_id.clone(),
                stage: record.stage_dir(),
                reason: "Execution completion is not committed; execution outcome is unknown",
            }
            .into());
        }
        let bundle_stage = record.stage_dir();
        let checkpoint_id = if let Some(id) = &request.checkpoint {
            let checkpoint = crate::runtime::checkpoint::resolve_checkpoint(&record, id)?;
            record = crate::runtime::checkpoint::workspace_view(&record, &checkpoint)?;
            Some(checkpoint.checkpoint_id)
        } else {
            record.require_stopped()?;
            None
        };
        let mut bundle = RunBundle::read(&bundle_stage).with_context(|| {
            format!(
                "Session {} has no readable Run Bundle; re-run it with this pVisor version",
                record.run_id
            )
        })?;
        // Refresh files after apply/drop while retaining the Bundle's execution evidence.
        let mut review_id = None;
        let mut unavailable_reason = Some("no_retained_stage");
        let mut apply_summary = None;
        let mut file_view = "staged_upper_with_external_lowers";
        if let Some(overlay) = &record.overlay {
            let filesystem = bundle
                .filesystem
                .as_mut()
                .context("Session Bundle has no workspace evidence")?;
            filesystem.state = overlay.state;
            filesystem.target = overlay.target.clone();
            filesystem.upper = overlay.upper.path().to_path_buf();
            let lowers = super::apply_command::inventory_lowers(&record, overlay);
            // Without the baseline, an existing modification can look like a new file.
            let unavailable = overlay.state == OverlayState::Staged
                && super::apply_command::check_comparison_roots(&record, overlay).is_err();
            let ledger = crate::runtime::load_apply_records(&overlay.stage_dir);
            if !unavailable {
                filesystem.changes = if ledger.is_err() && overlay.state == OverlayState::Staged {
                    // A physical inventory can include accepted paths. Never issue a review ID.
                    file_view = "unconfirmed_upper";
                    pvisor_overlay_core::apply::observed_upper_changes(overlay, lowers)?
                } else {
                    crate::runtime::overlay_changes(overlay, lowers)?
                };
                filesystem.whiteouts = filesystem
                    .changes
                    .iter()
                    .filter(|entry| matches!(entry.kind, ChangeKind::Deleted | ChangeKind::Opaque))
                    .count();
                filesystem.changed_files = filesystem.changes.len() - filesystem.whiteouts;
                filesystem.sample_paths = filesystem
                    .changes
                    .iter()
                    .take(32)
                    .map(|entry| entry.path.clone())
                    .collect();
            }
            unavailable_reason = if checkpoint_id.is_some() {
                Some("checkpoint")
            } else {
                match ledger {
                    Err(_) => Some("ledger_unreadable"),
                    Ok(ledger) => {
                        let summary = ApplySummary::from_ledger(&ledger);
                        let pending = summary.pending > 0;
                        apply_summary = Some(summary);
                        if pending {
                            Some("pending_apply")
                        } else if unavailable {
                            Some("target_unavailable")
                        } else if overlay.state != OverlayState::Staged {
                            Some("stage_not_staged")
                        } else {
                            review_id = super::apply_command::review_plan_with_ledger(
                                &record,
                                overlay,
                                &filesystem.changes,
                                &ledger,
                            )
                            .ok();
                            review_id.is_none().then_some("inventory_unconfirmed")
                        }
                    }
                }
            };
            if unavailable {
                file_view = "target_unavailable";
                bundle.filesystem = None;
            }
        }
        let review_context = ReviewContext {
            review_id,
            unavailable_reason,
            apply_summary,
            session_id: record.run_id.clone(),
            execution_id: record.execution_id.clone(),
            checkpoint_id,
            workspace_generation: record.overlay.as_ref().map(|overlay| overlay.generation),
            file_view,
            execution_evidence: "historical_bundle",
        };
        Ok(ReviewResponse {
            record,
            bundle,
            context: review_context,
            _lease,
        })
    }
}
