//! CLI review presentation and bounded filesystem diff rendering.

use anyhow::Context;
use clap::Args;
use pvisor::ExecutionRecord;
use pvisor::{ChangeEntryType, ChangeKind, ExecutionBundle};
use pvisor_core::overlay::{ChangeEntry, OverlayState};
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

const DEFAULT_DIFF_BYTES: usize = 256 * 1024;
const DEFAULT_DIFF_FILE_BYTES: u64 = 1024 * 1024;
const REVIEW_PATH_LIMIT: usize = 200;
const SUMMARY_PATH_LIMIT: usize = 8;

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub(crate) struct HistoryArgs {
    #[command(subcommand)]
    pub action: Option<HistoryAction>,
    /// List only versions retained by host pins.
    #[arg(long, conflicts_with = "applied")]
    pinned: bool,
    /// Show writeback batches instead of saved file versions.
    #[arg(long)]
    applied: bool,
    /// Container name/ID, task ID, stage path or last.
    #[arg(required = true)]
    selector: Option<PathBuf>,
    /// Select the staged bind at this guest path.
    #[arg(long)]
    mount: Option<PathBuf>,
    #[arg(long = "store", short = 'o', default_value_os_t = pvisor::default_session_home(), hide_default_value = true)]
    output_dir: PathBuf,
    /// Emit the ordered version list and retention policy as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, clap::Subcommand)]
pub(crate) enum HistoryAction {
    /// Retain SOURCE@VERSION through apply and drop. Bare SOURCE publishes first if running.
    ///
    /// Pause writers until return. @latest selects the last publication without syncing.
    Pin {
        /// Task name, ID or stage path, optionally followed by @VERSION.
        source: PathBuf,
        /// Host name for the retained view (guest- is reserved).
        name: String,
    },
    /// Release a host pin by SOURCE@NAME. The last pin releases the retained archive.
    Unpin {
        /// Task name, ID or stage path followed by @NAME.
        source: PathBuf,
    },
}

impl From<HistoryArgs> for ReviewArgs {
    fn from(args: HistoryArgs) -> Self {
        Self {
            selector: args.selector,
            pinned: args.pinned,
            mount: args.mount,
            output_dir: args.output_dir,
            json: args.json,
            versions: !args.applied,
            history: args.applied,
            ..Default::default()
        }
    }
}

#[derive(Debug, Default, Clone, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewArgs {
    #[arg(long, hide = true)]
    #[serde(default)]
    pub(crate) no_hints: bool,
    #[arg(skip)]
    #[serde(skip)]
    pub container: Option<super::stage_source::ContainerHint>,
    /// Container name/ID, task ID, project workspace, run.json or path inside the staged filesystem.
    pub selector: Option<PathBuf>,
    /// Select a staged bind by its exact path inside the container.
    #[arg(
        long,
        value_name = "GUEST_PATH",
        requires = "selector",
        conflicts_with = "checkpoint"
    )]
    #[serde(default)]
    pub mount: Option<PathBuf>,
    #[arg(long = "store", short = 'o', value_name = "DIR", default_value_os_t = pvisor::default_session_home(), hide_default_value = true)]
    pub output_dir: PathBuf,
    /// Review the staged files saved in this workspace checkpoint.
    #[arg(long)]
    pub checkpoint: Option<String>,
    #[arg(skip)]
    #[serde(default)]
    pub versions: bool,
    #[arg(skip)]
    #[serde(default)]
    pub pinned: bool,
    /// Compare a saved workspace version with the original project, including inherited edits.
    #[arg(long, conflicts_with_all = ["from", "to", "history", "checkpoint", "details"])]
    pub at: Option<String>,
    /// Compare two saved versions, starting here.
    #[arg(long, requires = "to", conflicts_with_all = ["history", "checkpoint", "details"])]
    pub from: Option<String>,
    /// End the comparison at this saved version.
    #[arg(long, requires = "from")]
    pub to: Option<String>,
    /// Inspect recorded writeback batches (same as pvisor history SOURCE --applied).
    #[arg(long, conflicts_with_all = ["checkpoint", "diff"])]
    #[serde(default)]
    pub history: bool,
    /// List all paths (including outside the project), execution evidence and handoff examples.
    #[arg(long, conflicts_with_all = ["json", "history"])]
    #[serde(default)]
    pub details: bool,
    /// List every remaining path by scope, without execution logs or file contents.
    #[arg(long, conflicts_with_all = ["json", "details", "history", "diff"])]
    #[serde(default)]
    pub files: bool,
    /// Emit the versioned Run Bundle, or the writeback report with --history.
    #[arg(long)]
    pub json: bool,
    /// Show bounded project-only unified diffs; --json retains all environment changes.
    #[arg(long, conflicts_with = "json")]
    pub diff: bool,
    /// Maximum total bytes emitted by --diff.
    #[arg(long, default_value_t = DEFAULT_DIFF_BYTES, requires = "diff")]
    pub max_diff_bytes: usize,
    /// Skip content diff for any file larger than this many bytes.
    #[arg(long, default_value_t = DEFAULT_DIFF_FILE_BYTES, requires = "diff")]
    pub max_diff_file_bytes: u64,
}

pub(crate) fn review(
    context: &pvisor::session_service::ServiceContext<'_>,
    args: ReviewArgs,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        args.mount.is_none(),
        "review source must be pinned before dispatch"
    );
    if args.versions || args.at.is_some() || args.from.is_some() || args.to.is_some() {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return versions(context, args);
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        anyhow::bail!("workspace versions require Linux x86-64 RNGK");
    }
    let session = pvisor::session_service::SessionSelection {
        selector: args.selector,
        storage: args.output_dir,
    };
    if args.history {
        use pvisor_core::overlay::ApplyRecordState;
        let history = pvisor::session_service::SessionService::apply_history(context, &session)?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&history)?);
            return Ok(());
        }
        println!(
            "Writeback history for {} (paths relative to {:?})",
            args.container
                .as_ref()
                .map_or(history.session_id.as_str(), |c| &c.argument),
            history.target
        );
        println!(
            "Stage: {:?}; {} committed, {} pending",
            history.stage_state, history.summary.committed, history.summary.pending
        );
        for batch in history.batches {
            let meaning = match batch.phase {
                ApplyRecordState::Prepared => "unconfirmed: some files may have been written",
                ApplyRecordState::TargetApplied => "target writes recorded; finalization pending",
                ApplyRecordState::Committed => "committed; verify current files separately",
            };
            let version = batch
                .workspace_version
                .as_deref()
                .map_or(String::new(), |v| format!(" from {v}"));
            println!("Batch {:?}{version}: {meaning}", batch.apply_id);
            for change in batch.changes {
                println!("  {:?} {:?}", change.kind, change.relative_path());
            }
        }
        if history.summary.pending > 0 {
            println!(
                "RECOVERY REQUIRED: stop writers. Preserve the stage, ledger and target. Compare the listed paths with the original baseline and proposed results; escalate with the batch ID. Do not edit the ledger, retry, drop or remove."
            );
        }
        return Ok(());
    }
    let response = pvisor::session_service::SessionService::review(
        context,
        pvisor::session_service::ReviewRequest {
            session,
            checkpoint: args.checkpoint,
        },
    );
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            let Some(unknown) = error.downcast_ref::<pvisor::session_service::ReviewUnavailable>()
            else {
                return Err(error);
            };
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "state": "unknown",
                        "code": "COMPLETION_UNCOMMITTED",
                        "session_id": unknown.session_id,
                        "execution_id": unknown.execution_id,
                        "reason": unknown.reason,
                        "stage": unknown.stage,
                        "stage_retained": true,
                        "workspace_mutation_allowed": false,
                        "recovery": {"command": "status", "selector": unknown.stage, "json": true}
                    }))?
                );
            } else {
                println!("pVisor review — {}", unknown.session_id);
                println!("outcome: UNKNOWN");
                println!("reason: {}", unknown.reason);
                println!("stage retained: {}", unknown.stage.display());
                println!(
                    "recovery: run `pvisor status {} --json` to reconcile available receipts",
                    crate::terminal::shell::quote_path(&unknown.stage)
                );
                println!(
                    "A missing receipt cannot establish success. Workspace mutation remains blocked."
                );
            }
            return Ok(());
        }
    };
    let (record, bundle, context) = response.view();
    let reviewed = context.review_id.as_deref();
    let handoff = Handoff::new(record, bundle, &context.satisfied);
    if args.json {
        let mut result = serde_json::to_value(bundle)?;
        result["handoff"] = serde_json::to_value(&handoff)?;
        result["review_context"] = serde_json::to_value(context)?;
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }

    let named = args.container.as_ref().filter(|_| {
        !args.details && std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
    });
    let source = args
        .container
        .as_ref()
        .map(|c| c.argument.clone())
        .unwrap_or_else(|| crate::terminal::shell::quote_path(&record.stage_dir()));
    if !args.no_hints {
        println!(
            "pVisor review — {}",
            args.container
                .as_ref()
                .map_or(bundle.execution.session_id.as_str(), |hint| hint
                    .argument
                    .as_str())
        );
    }
    if context.file_view == "target_unavailable" {
        println!(
            "REVIEW INCOMPLETE: original target or comparison layer unavailable or replaced. No reliable diff. Preserve the stage and verify the original workspace before proceeding.\nCheck history: pvisor review {} --history",
            source
        );
    }
    if matches!(
        context.unavailable_reason,
        Some("pending_apply" | "ledger_unreadable")
    ) {
        println!(
            "WRITEBACK BLOCKED: {}. This inventory is not approval to apply or discard. Preserve the stage, ledger and target.",
            if context.unavailable_reason == Some("pending_apply") {
                "pending apply"
            } else {
                "unreadable ledger"
            }
        );
        println!("Check history: pvisor review {source} --history");
    }
    println!(
        "outcome: {:?} (exit {})",
        bundle.execution.state,
        bundle
            .execution
            .exit_code
            .map_or_else(|| "unknown".to_owned(), |code| code.to_string())
    );
    if handoff.partial_results {
        println!(
            "warning: partial results may remain; failure/cancellation does not establish task completion."
        );
    }
    if context.file_view == "target_unavailable" {
        println!("file view: unavailable (not an empty project)");
    } else if let Some(checkpoint) = &context.checkpoint_id {
        println!("file view: checkpoint {checkpoint} (not the current stage)");
    } else if let Some(overlay) = &record.overlay {
        if args.details {
            println!(
                "file view: {:?}, generation {}",
                overlay.state, overlay.generation
            );
        } else {
            println!("file view: {:?}", overlay.state);
        }
        if !args.no_hints
            && let Some(storage) = &context.storage
        {
            print_storage(storage, &source);
        }
        if args.details && overlay.state == OverlayState::Staged {
            println!(
                "Pending changes below reflect the current stage, not the original execution."
            );
        }
    } else {
        println!("file view: historical execution evidence only");
    }
    if let Some(failure) = &bundle.execution.failure {
        println!("Failure: {:?}: {}", failure.kind, failure.message);
    }
    if !args.details {
        for warning in &bundle.safety.warnings {
            println!("warning: {warning}");
        }
        if record
            .overlay
            .as_ref()
            .is_some_and(|o| o.state == OverlayState::Staged)
            && reviewed.is_none()
            && context.checkpoint_id.is_none()
        {
            println!(
                "Review ID unavailable. Do not apply or discard. Preserve the stage and apply-ledger.json."
            );
        }
        if vm_without_nic(bundle) {
            println!("network: offline VM (no guest NIC)");
        } else if !bundle.safety.network_non_bypassable {
            println!(
                "warning: network restrictions are not confirmed as enforced; check --details."
            );
        }
    }
    if args.files {
        print_inventory(&handoff);
        return Ok(());
    }
    if !args.no_hints || !args.diff || !handoff.environment_changes.is_empty() {
        print_project_results(&handoff, args.details);
    }
    if args.diff {
        print_diffs(
            record,
            bundle,
            &handoff.project_changes,
            args.max_diff_bytes,
            args.max_diff_file_bytes,
        )?;
    }
    if args.no_hints && !args.details && handoff.environment_changes.is_empty() {
        return Ok(());
    }
    if args.details {
        print_environment_changes(&handoff);
        print_details(record, bundle, &handoff)?;
    } else {
        if args.diff || !handoff.environment_changes.is_empty() {
            println!("\nExperimental environment changes: not included in project diff.");
        }
        println!(
            "Safety boundary: staging is not a safety certification. Reads may expose credentials; drop cannot undo external effects."
        );
        println!(
            "Use --files for all paths, --details for evidence and pinned commands, --json for automation."
        );
    }
    if args.no_hints {
        return Ok(());
    }
    print_next(
        record,
        bundle,
        &handoff,
        context.checkpoint_id.is_some(),
        reviewed,
        args.details,
        named,
    );
    Ok(())
}

fn vm_without_nic(bundle: &ExecutionBundle) -> bool {
    bundle
        .execution
        .executor
        .as_ref()
        .is_some_and(|executor| executor.isolation == pvisor_core::IsolationKind::VirtualMachine)
        && bundle.executor_observations.origin == pvisor_core::Origin::Backend
        && !bundle.safety.network_non_bypassable
        && bundle.network.interception.is_none()
        && bundle
            .executor_observations
            .enforcement
            .evidence(pvisor_core::CapabilityDimension::Network)
            .is_some_and(|e| e.mechanisms.iter().any(|m| m == "vm-no-guest-nic"))
}

fn print_details(
    record: &ExecutionRecord,
    bundle: &ExecutionBundle,
    handoff: &Handoff<'_>,
) -> anyhow::Result<()> {
    println!("agent: {}", bundle.execution.agent);
    println!("duration: {} ms", bundle.execution.duration_ms);
    if bundle.execution.parent_session_id.is_some() || bundle.execution.task_id.is_some() {
        println!(
            "orchestration: parent={} task={}",
            bundle.execution.parent_session_id.as_deref().unwrap_or("-"),
            bundle.execution.task_id.as_deref().unwrap_or("-")
        );
    }
    for (key, value) in &bundle.orchestration {
        if key == "pvisor.orchestration.requested_overlaynet" {
            println!("  requested network mode: {value}");
        } else {
            println!("  {key}: {value}");
        }
    }
    if let Some(lineage) = &bundle.lineage {
        println!(
            "lineage: {} @ {}",
            lineage.parent_session_id, lineage.checkpoint_id
        );
    }

    println!("\nSafety boundary and observations");
    for limitation in &handoff.limitations {
        println!("  limitation: {limitation}");
    }
    println!(
        "  Classification is advisory, not a safety certification; project caches, generated files and build outputs remain project changes."
    );
    println!(
        "  Missing observations do not prove absence. Reads may expose host files/credentials; external API/database/message effects are not undone by drop."
    );
    println!(
        "  filesystem: {}",
        if bundle.safety.filesystem_non_bypassable {
            "kernel-enforced read/write roots with staged workspace"
        } else if bundle.safety.filesystem_write_non_bypassable {
            "kernel-enforced staged writes; reads remain ambient"
        } else if bundle.safety.filesystem_changes_staged {
            "changes staged for review"
        } else {
            "no staged change set"
        }
    );
    println!(
        "  network: {}",
        if vm_without_nic(bundle) {
            "offline VM (no guest NIC). Network policy enforcement not verified"
        } else if bundle.safety.network_non_bypassable {
            "non-bypassable enforcement"
        } else if let Some(profile) = &bundle.network.interception {
            match profile.driver {
                pvisor_overlaynet::api::InterceptionDriver::ExplicitProxy => {
                    "cooperative proxy coverage"
                }
                _ => "network driver configured, enforcement not verified",
            }
        } else if bundle.execution.executor.as_ref().is_some_and(|executor| {
            executor.isolation == pvisor_core::IsolationKind::HostProcess
        }) {
            "host network"
        } else {
            "unknown (no recorded network device or enforcement evidence)"
        }
    );
    println!(
        "  process: {}",
        match bundle
            .execution
            .executor
            .as_ref()
            .map(|executor| executor.isolation)
        {
            Some(pvisor_core::IsolationKind::RootlessProcess)
                if bundle.safety.filesystem_non_bypassable =>
                "rootless user namespace + Landlock",
            Some(pvisor_core::IsolationKind::RootlessProcess) => {
                "rootless user namespace + network namespace"
            }
            Some(pvisor_core::IsolationKind::SandboxedProcess)
                if bundle.safety.filesystem_write_non_bypassable =>
                "macOS Seatbelt filesystem policy",
            Some(pvisor_core::IsolationKind::SandboxedProcess) => {
                "macOS Seatbelt network policy"
            }
            Some(pvisor_core::IsolationKind::Container) => {
                "native OCI container (shared host kernel)"
            }
            Some(pvisor_core::IsolationKind::VirtualMachine) => {
                "pvisor-vm guest (KVM on Linux, HVF on macOS) over the pVisor root OverlayFS"
            }
            _ => "host process (not a host-isolation boundary)",
        }
    );
    for warning in &bundle.safety.warnings {
        println!("  warning: {warning}");
    }
    if let Some(metrics) = &bundle.network.intercepted {
        println!(
            "  observed: {} proxy requests; {} allowed, {} denied, {} failures; {} VM TCP flows",
            metrics.requests_seen,
            metrics.policy_allowed,
            metrics.policy_denied + metrics.tcp_flows_denied,
            metrics.failures + metrics.tcp_connect_failures,
            metrics.tcp_flows_opened
        );
        println!("\nNetwork access observations (only traffic reaching OverlayNet)");
        let mut targets = metrics.targets.iter().collect::<Vec<_>>();
        targets.sort_by(|left, right| {
            (right.1.denied, right.1.failed, right.1.allowed)
                .cmp(&(left.1.denied, left.1.failed, left.1.allowed))
                .then_with(|| left.0.cmp(right.0))
        });
        for (target, counts) in targets.iter().take(REVIEW_PATH_LIMIT) {
            println!(
                "  {target}: policy-allowed={} denied={} failed={}",
                counts.allowed, counts.denied, counts.failed
            );
        }
        if metrics.target_overflow > 0 || targets.len() > REVIEW_PATH_LIMIT {
            println!(
                "  {} destinations hidden by display limit; {} events omitted by capture limit; use --json for retained details",
                targets.len().saturating_sub(REVIEW_PATH_LIMIT),
                metrics.target_overflow
            );
        }
    }

    if let Some(observed) = bundle
        .execution_observation
        .as_ref()
        .and_then(|observation| observation.filesystem.as_ref())
    {
        println!("\nFile access observations (only operations reaching OverlayFS)");
        let mut paths = observed.paths.iter().collect::<Vec<_>>();
        paths.sort_by(|left, right| {
            let priority =
                |operations: &BTreeMap<_, pvisor_core::operation::PathOperationCounters>| {
                    operations.values().fold((0u64, 0u64, 0u64), |sum, counts| {
                        (
                            sum.0 + counts.denied,
                            sum.1 + counts.effects,
                            sum.2 + counts.hits,
                        )
                    })
                };
            priority(right.1)
                .cmp(&priority(left.1))
                .then_with(|| left.0.cmp(right.0))
        });
        for (path, operations) in paths.iter().take(REVIEW_PATH_LIMIT) {
            for (operation, counts) in operations.iter() {
                println!(
                    "  {} {}: hits={} succeeded={} denied={} failed={} effects={} uncertain_effects={}",
                    path,
                    operation,
                    counts.hits,
                    counts.succeeded,
                    counts.denied,
                    counts.failed,
                    counts.effects,
                    counts.uncertain_effects
                );
            }
        }
        if observed.paths.len() > REVIEW_PATH_LIMIT || observed.overflow_hits > 0 {
            println!(
                "  {} more paths; {} observations omitted by the path limit; use --json for details",
                observed.paths.len().saturating_sub(REVIEW_PATH_LIMIT),
                observed.overflow_hits
            );
        }
    }

    if let Some(filesystem) = &bundle.filesystem {
        println!(
            "\nRetained filesystem: {:?}; target: {}",
            filesystem.state,
            filesystem.target.display()
        );
    }

    println!("\nObserved Agent state");
    println!("\nEnvironment and resources");
    println!(
        "  host environment inherited: {}",
        bundle.environment.inherits_host
    );
    println!(
        "  projected env keys: {}",
        if bundle.environment.projected_keys.is_empty() {
            "-".into()
        } else {
            bundle.environment.projected_keys.join(", ")
        }
    );
    println!(
        "  runtime-injected env keys: {}",
        if bundle.environment.runtime_injected_keys.is_empty() {
            "-".into()
        } else {
            bundle.environment.runtime_injected_keys.join(", ")
        }
    );
    println!(
        "  requested limits: {}",
        serde_json::to_string(&bundle.resources.requested)?
    );
    println!(
        "  effective limits: {}",
        serde_json::to_string(&bundle.resources.effective)?
    );
    if !bundle.resources.mechanisms.is_empty() {
        println!("  mechanisms: {}", bundle.resources.mechanisms.join(", "));
    }
    for limitation in &bundle.resources.limitations {
        println!("  limitation: {limitation}");
    }
    println!(
        "\nBundle: {}",
        ExecutionBundle::path(&record.stage_dir()).display()
    );
    Ok(())
}

pub(super) fn stage_is_empty(filesystem: &pvisor::FilesystemSummary) -> bool {
    filesystem.changes.is_empty() && filesystem.changed_files == 0 && filesystem.whiteouts == 0
}

fn print_next(
    record: &ExecutionRecord,
    bundle: &ExecutionBundle,
    handoff: &Handoff<'_>,
    checkpoint: bool,
    reviewed: Option<&str>,
    details: bool,
    named: Option<&super::stage_source::ContainerHint>,
) {
    if let Some(filesystem) = &bundle.filesystem {
        let stage_argument = crate::terminal::shell::quote_path(&record.stage_dir());
        println!("Next:");
        if checkpoint {
            println!(
                "  Review the current stage separately: pvisor review {stage_argument} --diff"
            );
            return;
        }
        let Some(overlay) = &record.overlay else {
            println!("  Historical evidence only. No retained stage for acceptance or discard.");
            return;
        };
        match overlay.state {
            OverlayState::Applied => {
                println!(
                    "  Already applied. Validate the target; drop cannot undo accepted changes."
                );
                return;
            }
            OverlayState::Discarded => {
                println!(
                    "  Remaining changes already dropped. Previously accepted files are unchanged."
                );
                return;
            }
            OverlayState::Active => {
                println!("  Wait for confirmed completion before deciding what to keep.");
                return;
            }
            OverlayState::Staged => {}
        }
        let Some(id) = reviewed else {
            if details {
                println!(
                    "  Review ID unavailable. Do not apply without the check or discard the stage."
                );
            }
            println!(
                "  Preserve the stage and apply-ledger.json. Check for pending or unreadable evidence and reconcile before retrying."
            );
            return;
        };
        if stage_is_empty(filesystem) {
            println!("  No pending changes in this stage.");
            return;
        }
        let terminal =
            !details && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        let source = named.map_or(stage_argument.as_str(), |hint| hint.argument.as_str());
        if details {
            println!("  pvisor inspect --files {stage_argument}");
        }
        let example = handoff.project_changes.iter().find_map(|change| {
            let path = change.relative_path();
            let path = path.strip_prefix(handoff.project_prefix.as_deref()?).ok()?;
            let text = path.to_str()?;
            if text.is_empty() || text.chars().any(char::is_control) {
                return None;
            }
            Some(crate::terminal::shell::quote_path(path))
        });
        let can_apply = handoff.counts.project != Some(0)
            && (handoff.project_prefix.as_deref() == Some(Path::new(""))
                || (cfg!(target_os = "linux")
                    && filesystem.target == Path::new("/")
                    && record.project_apply_scope.is_some()));
        if named.is_some_and(|hint| hint.mounted) {
            println!("  Export does not accept --mount. Use --details for the pinned stage path.");
        } else if handoff.non_root_export_available
            && let Some(path) = &example
        {
            println!("  pvisor export {source} --output NEWDIR --path={path}");
            if details {
                println!(
                    "  Choose NEWDIR outside the project and stage. Export copies artifacts without accepting changes or consuming the stage. Check manifest.json for deletions; export revalidates eligibility."
                );
            }
        } else if !can_apply {
            println!("  Project handoff unavailable via export; see --details.");
        } else if details {
            println!("  Export unavailable. Use the project picker to apply selected files.");
        }
        if can_apply {
            if details && let Some(path) = example {
                println!(
                    "  pvisor apply {stage_argument} --reviewed {id} --path={path} --dry-run --diff  # example preview; verify selected and required paths"
                );
            }
            if named.is_some() {
                println!("  pvisor apply {source} --interactive");
                println!(
                    "  Stop other writers. Check the current target and preview before confirming. Unselected changes stay staged."
                );
            } else {
                println!(
                    "  pvisor apply {stage_argument} --interactive --reviewed {id}  # interactive project picker"
                );
                println!(
                    "  Stop concurrent writers. Unselected paths and environment changes stay staged. Review again after each batch for a fresh ID."
                );
            }
        }
        if !details
            && (handoff.project_changes.len() > SUMMARY_PATH_LIMIT
                || !handoff.environment_changes.is_empty()
                || !handoff.unclassified_changes.is_empty())
        {
            println!(
                "  Before discarding, check all paths including environment changes (--json for automation):"
            );
            println!("  pvisor review {source} --files");
            println!(
                "  Use drop -i to list and confirm, or review --details for a guarded script command."
            );
            return;
        }
        if terminal {
            println!("  To review and discard ALL remaining changes (applied files stay):");
            println!("  pvisor drop -i {source}");
            return;
        }
        println!(
            "  Only to discard ALL remaining changes in this stage, including environment changes (accepted files stay on the host):"
        );
        println!("  pvisor drop {stage_argument} --reviewed {id}");
    }
}

// This is a presentation-only partition of the existing manifest. It must not
// resolve symlinks (in particular, workspace aliases into an upper directory).
#[derive(serde::Serialize)]
struct Handoff<'a> {
    schema_version: u32,
    project_root: Option<PathBuf>,
    project_prefix: Option<PathBuf>,
    classification_available: bool,
    project_changes: Vec<&'a ChangeEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    satisfied_project_changes: Vec<&'a ChangeEntry>,
    environment_changes: Vec<&'a ChangeEntry>,
    unclassified_changes: Vec<&'a ChangeEntry>,
    unsupported_project_changes: Vec<&'a ChangeEntry>,
    counts: HandoffCounts,
    non_root_export_available: bool,
    partial_results: bool,
    limitations: Vec<&'static str>,
}

#[derive(serde::Serialize)]
struct HandoffCounts {
    // None means unavailable, not an empty changeset.
    project: Option<usize>,
    environment: Option<usize>,
    unsupported_project: Option<usize>,
    unclassified: usize,
}

fn lexical_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path.components().all(|component| {
            matches!(
                component,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
}

impl<'a> Handoff<'a> {
    fn new(
        record: &ExecutionRecord,
        bundle: &'a ExecutionBundle,
        satisfied: &std::collections::BTreeSet<PathBuf>,
    ) -> Self {
        let mut result = Self {
            schema_version: 1,
            project_root: record.workspace.clone(),
            project_prefix: None,
            classification_available: false,
            project_changes: Vec::new(),
            satisfied_project_changes: Vec::new(),
            environment_changes: Vec::new(),
            unclassified_changes: Vec::new(),
            unsupported_project_changes: Vec::new(),
            counts: HandoffCounts {
                project: None,
                environment: None,
                unsupported_project: None,
                unclassified: 0,
            },
            non_root_export_available: false,
            partial_results: matches!(
                bundle.execution.state,
                pvisor_core::ExecutionState::Failed | pvisor_core::ExecutionState::Cancelled
            ) || bundle.execution.exit_code.is_some_and(|code| code != 0),
            limitations: vec![
                "Advisory lexical classification only, not a safety certification or export authorization. Project caches, generated files and build outputs remain project changes.",
                "Change paths remain relative to filesystem.target; remove project_prefix for project-relative export selections. No paths are canonicalized by this summary.",
                "Export revalidates platform, stage lifecycle, source paths, metadata and selection dependencies; availability here is provisional, not a promise that export will succeed.",
                "Export is an artifact inventory, not a merged snapshot or apply: deletions/directories are manifest-only; metadata and unselected dependencies are not reproduced.",
                "Selective acceptance may conflict with concurrent project edits or omit dependencies. External API/database/message effects are not undone by drop; missing observations do not prove absence.",
            ],
        };
        let Some(filesystem) = &bundle.filesystem else {
            result.limitations.push("No retained filesystem changeset; project changes are unavailable, not known empty.");
            return result;
        };
        let project = record
            .workspace
            .as_deref()
            .filter(|path| lexical_absolute(path) && *path != Path::new("/"));
        let controls = [record.stage_dir(), filesystem.upper.clone()];
        let project =
            project.filter(|path| !controls.iter().any(|control| path.starts_with(control)));
        if let Some(project) = project {
            if filesystem.target == Path::new("/") {
                result.project_prefix = project.strip_prefix("/").ok().map(Path::to_path_buf);
            } else if filesystem.target == project {
                result.project_prefix = Some(PathBuf::new());
            }
        }
        let manifest_available = !(filesystem.changes.is_empty()
            && (filesystem.changed_files > 0 || filesystem.whiteouts > 0));
        result.classification_available = result.project_prefix.is_some() && manifest_available;
        if !result.classification_available {
            result.limitations.push("Project classification unavailable: requires a recorded non-root lexical absolute workspace matching the stage target or a root-stage prefix, and a complete manifest. Counts are unknown, not zero.");
            result.unclassified_changes.extend(&filesystem.changes);
        } else if let Some(prefix) = result.project_prefix.as_deref() {
            for change in &filesystem.changes {
                let path = change.relative_path();
                if path.as_os_str().is_empty() || safe_change_path(&path).is_err() {
                    result.unclassified_changes.push(change);
                    continue;
                }
                let absolute = filesystem.target.join(&path);
                if path.starts_with(prefix)
                    && !controls.iter().any(|control| absolute.starts_with(control))
                {
                    if satisfied.contains(&path) {
                        result.satisfied_project_changes.push(change);
                    } else {
                        result.project_changes.push(change);
                    }
                } else {
                    result.environment_changes.push(change);
                }
            }
            let opaque_ancestor = filesystem.changes.iter().any(|change| {
                change.kind == ChangeKind::Opaque && prefix.starts_with(change.relative_path())
            });
            for change in &result.project_changes {
                let unsupported = opaque_ancestor
                    || matches!(change.kind, ChangeKind::Opaque | ChangeKind::TypeChanged)
                    || matches!(
                        change.old_type,
                        Some(ChangeEntryType::Symlink | ChangeEntryType::Other)
                    )
                    || matches!(
                        change.new_type,
                        Some(ChangeEntryType::Symlink | ChangeEntryType::Other)
                    )
                    || change.relative_path().to_str().is_none()
                    || (change.kind != ChangeKind::Deleted && change.new_type.is_none());
                if unsupported {
                    result.unsupported_project_changes.push(*change);
                }
            }
            if opaque_ancestor {
                result.limitations.push("Project scope has an opaque ancestor; project export is currently unsupported.");
            }
            result.counts.project = Some(result.project_changes.len());
            result.counts.environment = Some(result.environment_changes.len());
            result.counts.unsupported_project = Some(result.unsupported_project_changes.len());
            result.non_root_export_available = cfg!(target_os = "linux")
                && !result.project_changes.is_empty()
                && filesystem.state == OverlayState::Staged
                && record.overlay.is_some()
                && !opaque_ancestor;
        }
        result.counts.unclassified = result.unclassified_changes.len();
        if !result.non_root_export_available {
            result.limitations.push("Non-root project export unavailable for this scope, platform or stage state; retain evidence for inspection.");
        }
        result
    }
}

fn high_impact(change: &ChangeEntry) -> bool {
    matches!(
        change.kind,
        ChangeKind::Deleted | ChangeKind::TypeChanged | ChangeKind::Opaque
    )
}

fn display_path(path: &Path) -> String {
    match path.to_str() {
        Some(s) if !s.chars().any(char::is_control) => s.to_owned(),
        _ => format!("{path:?}"),
    }
}

fn print_project_results(handoff: &Handoff<'_>, details: bool) {
    println!("Project results");
    if let (true, Some(root), Some(prefix)) = (
        handoff.classification_available,
        handoff.project_root.as_deref(),
        handoff.project_prefix.as_deref(),
    ) {
        println!("  project root: {}", display_path(root));
        let count = handoff.project_changes.len();
        if !handoff.satisfied_project_changes.is_empty() {
            println!(
                "  {count} pending; {} already satisfied on host (previous writeback)",
                handoff.satisfied_project_changes.len()
            );
            for change in handoff.satisfied_project_changes.iter().take(if details {
                usize::MAX
            } else {
                SUMMARY_PATH_LIMIT
            }) {
                println!("  Satisfied {}", display_path(&change.relative_path()));
            }
        }
        println!(
            "  {count} project {}; {} environment; {} unclassified",
            if count == 1 { "change" } else { "changes" },
            handoff.environment_changes.len(),
            handoff.unclassified_changes.len()
        );
        if !handoff.unsupported_project_changes.is_empty() {
            println!(
                "  {} currently unsupported for export",
                handoff.unsupported_project_changes.len()
            );
        }
        let mut deleted = 0;
        let mut replaced = 0;
        let mut opaque = 0;
        for change in handoff
            .project_changes
            .iter()
            .chain(&handoff.environment_changes)
            .chain(&handoff.unclassified_changes)
        {
            match change.kind {
                ChangeKind::Deleted => deleted += 1,
                ChangeKind::TypeChanged => replaced += 1,
                ChangeKind::Opaque => opaque += 1,
                _ => {}
            }
        }
        if deleted + replaced + opaque > 0 {
            println!(
                "  Attention (all scopes): deletions: {deleted}, type changes: {replaced}, opaque directories: {opaque}"
            );
        }
        let limit = if details {
            usize::MAX
        } else {
            SUMMARY_PATH_LIMIT
        };
        let paths = &handoff.project_changes;
        let prioritized = paths
            .iter()
            .filter(|c| high_impact(c))
            .chain(paths.iter().filter(|c| !high_impact(c)));
        for change in prioritized.take(limit) {
            let relative = change.relative_path();
            let path = relative.strip_prefix(prefix).unwrap_or(&relative);
            let unsupported = handoff.unsupported_project_changes.contains(change);
            println!(
                "  {:?} {}{}",
                change.kind,
                display_path(path),
                if unsupported {
                    " [export unsupported]"
                } else {
                    ""
                }
            );
        }
        if handoff.project_changes.len() > limit {
            println!(
                "  … {} more project paths; use --files for all paths or --json for the complete manifest",
                paths.len() - limit
            );
        }
    } else {
        println!("  unavailable (not known empty); check --details or --json before deciding");
    }
}

fn print_inventory(handoff: &Handoff<'_>) {
    print_project_results(handoff, true);
    print_outside_paths(handoff);
}

/// Display only the inventory bound to the returned ID. Release the review
/// lease before the caller waits for input.
pub(crate) fn discard_preview(
    context: &pvisor::session_service::ServiceContext<'_>,
    args: &super::status::SelectArgs,
) -> anyhow::Result<String> {
    use pvisor::session_service::{ReviewRequest, SessionSelection, SessionService};
    let response = SessionService::review(
        context,
        ReviewRequest {
            session: SessionSelection {
                selector: Some(args.selector.clone()),
                storage: args.output_dir.clone(),
            },
            checkpoint: None,
        },
    )?;
    let (record, bundle, view) = response.view();
    let stage = crate::terminal::shell::quote_path(&record.stage_dir());
    let id = view.review_id.as_ref().with_context(|| format!(
        "Cannot confirm discard ({}). Nothing discarded. Inspect: pvisor review {stage} --details",
        view.unavailable_reason.unwrap_or("review unavailable")
    ))?;
    let handoff = Handoff::new(record, bundle, &view.satisfied);
    anyhow::ensure!(
        handoff.classification_available && handoff.unclassified_changes.is_empty(),
        "Cannot confirm the full discard scope. Nothing discarded. Inspect: pvisor review {stage} --details"
    );
    anyhow::ensure!(
        !handoff.project_changes.is_empty()
            || !handoff.satisfied_project_changes.is_empty()
            || !handoff.environment_changes.is_empty(),
        "No remaining changes to discard. Check pvisor ps -a before removing a stopped container."
    );
    println!(
        "Discard preview — {} ({:?})",
        args.container
            .as_ref()
            .map_or(record.session_id.as_str(), |c| c.argument.as_str()),
        bundle.execution.state
    );
    if !view.pins.is_empty() {
        println!("Drop preserves host pins: {}", view.pins.join(", "));
    }
    if handoff.partial_results {
        println!("Warning: this task may have left partial results.");
    }
    println!("These are proposals, not operations on the host:");
    print_inventory(&handoff);
    if !handoff.environment_changes.is_empty() {
        println!("This also discards changes OUTSIDE the project.");
    }
    println!(
        "Discard removes the proposals, not host files. Applied files and exports stay as they are."
    );
    Ok(id.clone())
}

fn print_outside_paths(handoff: &Handoff<'_>) {
    for (scope, changes) in [
        ("environment", &handoff.environment_changes),
        ("unclassified", &handoff.unclassified_changes),
    ] {
        for change in changes {
            println!(
                "  {scope} {:?} {}",
                change.kind,
                display_path(&change.relative_path())
            );
        }
    }
}

fn print_environment_changes(handoff: &Handoff<'_>) {
    println!("\nExperimental environment changes");
    if handoff.classification_available {
        println!(
            "  {} paths outside the recorded project scope; not included in project diff",
            handoff.environment_changes.len()
        );
    } else {
        println!(
            "  classification unavailable; {} retained manifest entries unclassified",
            handoff.unclassified_changes.len()
        );
    }
    print_outside_paths(handoff);
    println!(
        "  non-root project export available (provisional): {}",
        handoff.non_root_export_available
    );
}

pub(super) fn print_storage(storage: &pvisor::session_service::WorkspaceStorage, source: &str) {
    if let Some(reason) = &storage.reason {
        println!("Workspace: Native; no saved versions ({reason})");
    } else {
        println!("Workspace: saved versions {}", storage.retention);
        if storage.available {
            println!("  pvisor history {source}");
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) fn print_version_exec(record: &ExecutionRecord, source: &str, version: &str) {
    if !record
        .orchestration
        .contains_key("pvisor.docker_staged_bind")
    {
        println!("Historical exec unavailable: no pinned OCI image binding");
        return;
    }
    match pvisor::docker::Store::discover().and_then(|store| store.version_parent(record)) {
        Ok(_) => {
            println!(
                "Historical exec: fresh offline VM; workspace only, not rootfs edits or processes"
            );
            println!("  pvisor exec -it {source}@{version} /bin/sh");
        }
        Err(error) => println!("Historical exec unavailable: {error}"),
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub(crate) fn change_pin(_: HistoryAction) -> anyhow::Result<()> {
    anyhow::bail!("workspace pins require Linux x86-64 RNGK")
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) fn change_pin(action: HistoryAction) -> anyhow::Result<()> {
    use super::stage_source::{self, MountHint};
    use pvisor::session_service::{
        ServiceContext, SessionSelection, SessionService, WorkspaceStorage,
    };
    let storage = pvisor::default_session_home();
    let (source, name) = match action {
        HistoryAction::Pin { source, name } => (source, Some(name)),
        HistoryAction::Unpin { source } => (source, None),
    };
    let (source, version) = match stage_source::split_version(&source)? {
        Some((path, id)) => (path, Some(id)),
        None => (source, None),
    };
    let label = crate::terminal::shell::quote_path(&source);
    let release = name.is_none();
    let name = name
        .as_deref()
        .or(version.as_deref())
        .context("use history unpin SOURCE@NAME")?;
    anyhow::ensure!(
        WorkspaceStorage::valid_name(name) && !name.starts_with("guest-"),
        "use a non-reserved host name starting with a letter, up to 64 ASCII letters, digits, '-' or '_'"
    );
    if let Some(instance) = stage_source::image(&source, &storage)?
        && instance.state == "running"
    {
        pvisor::docker::Store::discover()?.change_live_pin(
            &instance,
            version.as_deref(),
            name,
            release,
        )?;
    } else {
        let selected = stage_source::resolve(
            Some(&source),
            &storage,
            None,
            MountHint::Unsupported("history pin"),
        )?;
        let target = (&selected.record).into();
        let history = SessionService::workspace_versions(
            &ServiceContext {
                expected_target: Some(&target),
                ..Default::default()
            },
            &SessionSelection {
                selector: Some(selected.record.stage_dir()),
                storage,
            },
        )?;
        history.change_pin(
            (!release).then_some(version.as_deref().unwrap_or("latest")),
            name,
        )?;
    }
    println!(
        "{} {label}@{name}",
        if release { "Unpinned" } else { "Pinned" }
    );
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) fn live_versions(args: &ReviewArgs) -> anyhow::Result<bool> {
    if !args.versions && args.at.is_none() && args.from.is_none() {
        return Ok(false);
    }
    let Some(selector) = &args.selector else {
        return Ok(false);
    };
    let Some(instance) = super::stage_source::image(selector, &args.output_dir)? else {
        return Ok(false);
    };
    if instance.state != "running" {
        return Ok(false);
    }
    anyhow::ensure!(
        args.mount.as_ref().is_none_or(|path| instance
            .config
            .mounts
            .iter()
            .any(|m| m.staged && m.target == *path)),
        "unknown workspace mount"
    );
    let history = pvisor::docker::Store::discover()?.live_versions(&instance)?;
    render_versions(args, &history, crate::terminal::shell::quote_path(selector))?;
    Ok(true)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn versions(
    context: &pvisor::session_service::ServiceContext<'_>,
    args: ReviewArgs,
) -> anyhow::Result<()> {
    use pvisor::session_service::{SessionSelection, SessionService};
    let history = SessionService::workspace_versions(
        context,
        &SessionSelection {
            selector: args.selector.clone(),
            storage: args.output_dir.clone(),
        },
    )?;
    let source = args
        .container
        .as_ref()
        .map(|c| c.argument.clone())
        .unwrap_or_else(|| crate::terminal::shell::quote_path(&history.record().stage_dir()));
    render_versions(&args, &history, source)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn render_versions(
    args: &ReviewArgs,
    history: &pvisor::session_service::WorkspaceVersions,
    source: String,
) -> anyhow::Result<()> {
    let record = history.record();
    let mut response = serde_json::json!({
        "schema_version": 1, "session_id":record.session_id, "execution_id":record.execution_id,
        "storage": history.storage(), "live": history.is_live(),
    });
    if let Some(origin) = record.orchestration.get("pvisor.workspace_origin") {
        response["origin"] = origin.clone();
    }
    if args.versions {
        let entries: Vec<_> = history
            .entries()
            .iter()
            .filter(|e| !args.pinned || !e.pins.is_empty())
            .collect();
        if args.json {
            response["versions"] = serde_json::to_value(&entries)?;
            println!("{}", serde_json::to_string_pretty(&response)?);
            return Ok(());
        }
        println!("Workspace versions for {source}");
        if let Some(origin) = response.get("origin") {
            println!(
                "Started from {}@{}",
                origin["name"]
                    .as_str()
                    .or_else(|| origin["container"].as_str())
                    .unwrap_or("?"),
                origin["version"]
                    .as_str()
                    .unwrap_or("?")
                    .trim_start_matches('v')
            );
        }
        if let Some(reason) = &history.storage().reason {
            println!("Native: {reason}. No saved versions.");
            return Ok(());
        }
        println!(
            "{} versions: {}; {}",
            if args.pinned { "Pinned" } else { "Saved" },
            entries.len(),
            history.storage().retention
        );
        if entries.is_empty() {
            return Ok(());
        }
        println!(
            "VERSION             NAME                  SAVED (UTC)               CHANGED PATHS  RETENTION"
        );
        for entry in entries.iter().rev() {
            let label = match (
                entry.id == "v1",
                !history.is_live()
                    && !history.retained_only()
                    && history.entries().last().is_some_and(|v| v.id == entry.id),
            ) {
                (true, true) => "initial / final",
                (true, false) => "initial",
                (false, true) => "final",
                _ => "saved",
            };
            let time = entry
                .committed_at_unix_ms
                .and_then(|ms| i64::try_from(ms).ok())
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map_or_else(|| "-".into(), |t| t.format("%F %T%.3f").to_string());
            let version = format!("{source}@{}", &entry.id[1..]);
            let names = if args.pinned {
                &entry.pins
            } else {
                &entry.names
            }
            .join(", ");
            let retention = if !entry.pins.is_empty() {
                "Pinned"
            } else if history.retained_only() {
                "Baseline"
            } else {
                "Temporary"
            };
            println!(
                "{version:<19} {names:<21} {time:<25} {:<6} {label:<15} {retention}",
                entry.changed_paths
            );
        }
        let version = if args.pinned {
            let mut pins = entries.iter().flat_map(|e| &e.pins);
            let pin = pins.next().context("missing pin")?;
            if pins.next().is_some() {
                println!("Choose a pinned version to review:");
                for name in entries.iter().flat_map(|e| &e.pins) {
                    println!("  pvisor review {source}@{name} --diff");
                }
                return Ok(());
            }
            pin.as_str()
        } else {
            "latest"
        };
        println!("Saved states, not every write. To compare with the original project:");
        println!("  pvisor review {source}@{version} --diff");
        if !history.is_live() {
            println!("  pvisor inspect --files {source}@{version} -- ls");
            println!("  pvisor export {source}@{version} --path FILE -o NEWDIR");
        }
        print_version_exec(record, &source, version);
        return Ok(());
    }
    let from = args
        .from
        .as_deref()
        .map(|id| history.resolve(id).map(|v| v.id.as_str()))
        .transpose()?;
    let to = args
        .at
        .as_deref()
        .or(args.to.as_deref())
        .context("missing destination version")?;
    let to = history.resolve(to)?.id.as_str();
    let changes = match from {
        Some(id) => history.changes(Some(id), to)?,
        None => history.proposal(to)?,
    };
    if args.json {
        response["from"] = from.unwrap_or("original_project").into();
        response["to"] = to.into();
        response["changes"] = serde_json::to_value(changes)?;
        println!("{}", serde_json::to_string_pretty(&response)?);
        return Ok(());
    }
    println!(
        "Saved workspace {} → {to} (read-only, not current stage): {} changes",
        from.unwrap_or("original project"),
        changes.len()
    );
    let mut remaining = args.max_diff_bytes;
    for change in changes {
        println!("  {:?} {:?}", change.kind, change.path);
        if !args.diff {
            continue;
        }
        let read = |id, kind| match kind {
            None => Ok(Some(Vec::new())),
            Some(ChangeEntryType::File) => match id {
                Some(version) => {
                    history.read(version, Path::new(&change.path), args.max_diff_file_bytes)
                }
                None => history.read_original(Path::new(&change.path), args.max_diff_file_bytes),
            },
            _ => Ok(None),
        };
        let (Some(old), Some(new)) = (
            read(from, change.old_type)?,
            read(Some(to), change.new_type)?,
        ) else {
            println!("  large or non-regular file; content diff skipped");
            continue;
        };
        if !crate::terminal::diff::is_text(&old) || !crate::terminal::diff::is_text(&new) {
            println!("  binary file; content diff skipped");
            continue;
        }
        let output = crate::terminal::diff::unified(&old, &new, &change.path)?;
        if crate::terminal::diff::print_bounded_diff(&output, &mut remaining) {
            println!("  … diff output truncated at {} bytes", args.max_diff_bytes);
            break;
        }
    }
    Ok(())
}

fn print_diffs(
    record: &ExecutionRecord,
    bundle: &ExecutionBundle,
    changes: &[&ChangeEntry],
    max_total_bytes: usize,
    max_file_bytes: u64,
) -> anyhow::Result<()> {
    if bundle.filesystem.is_none() || changes.is_empty() {
        return Ok(());
    }
    let overlay = record
        .overlay
        .as_ref()
        .context("Run Bundle has a changeset but Run overlay metadata is missing")?;
    let lowers = if record.overlay_lowers.is_empty() {
        vec![overlay.target.clone()]
    } else {
        record.overlay_lowers.clone()
    };
    let mut remaining = max_total_bytes;
    println!("\nProject diff (environment changes: use review --json)");
    for change in changes {
        if remaining == 0 {
            println!("  … diff output truncated at {max_total_bytes} bytes");
            break;
        }
        let relative = safe_change_path(&change.relative_path())?;
        if change.kind == ChangeKind::Opaque {
            println!("opaque directory: {}", change.path);
            continue;
        }
        if change.old_type == Some(ChangeEntryType::Symlink)
            || change.new_type == Some(ChangeEntryType::Symlink)
        {
            println!("symlink {:?}: content diff skipped", change.path);
            continue;
        }
        let old = (|| {
            for lower in &lowers {
                match crate::terminal::diff::read_regular(lower, &relative, max_file_bytes) {
                    Ok(bytes) => return Ok(bytes),
                    Err(error)
                        if error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
                    {
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            Ok(Vec::new())
        })();
        let new = if change.new_type == Some(ChangeEntryType::File) {
            crate::terminal::diff::read_regular(overlay.upper.path(), &relative, max_file_bytes)
        } else if change.kind == ChangeKind::Deleted {
            Ok(Vec::new())
        } else {
            continue;
        };
        let (Ok(old), Ok(new)) = (old, new) else {
            println!(
                "{:?}: content diff skipped (unsafe, unreadable, special or large file)",
                change.path
            );
            continue;
        };
        if !crate::terminal::diff::is_text(&old) || !crate::terminal::diff::is_text(&new) {
            println!("{:?}: binary (text diff unavailable)", change.path);
            continue;
        }
        let output = crate::terminal::diff::unified(&old, &new, &change.path)?;
        if crate::terminal::diff::print_bounded_diff(&output, &mut remaining) {
            println!("  … diff output truncated at {max_total_bytes} bytes");
            break;
        }
    }
    Ok(())
}

fn safe_change_path(path: &Path) -> anyhow::Result<PathBuf> {
    use std::path::Component;
    anyhow::ensure!(
        path.components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir)),
        "unsafe change path in Run Bundle: {}",
        path.display()
    );
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_paths_cannot_escape_the_overlay_roots() {
        assert!(safe_change_path(Path::new("src/lib.rs")).is_ok());
        assert!(safe_change_path(Path::new("../host-secret")).is_err());
        assert!(safe_change_path(Path::new("/etc/passwd")).is_err());
    }
}
