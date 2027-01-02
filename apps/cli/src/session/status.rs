use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context;
use clap::Args;

use super::selected;
use pvisor::session_service::{ServiceContext, lock_selected_session};
use pvisor::{ReadOnlyOverlayMount, mount_overlay_record_read_only};

#[derive(Debug, Args)]
pub(crate) struct StatusCommandArgs {
    #[command(flatten)]
    pub args: StatusArgs,
    #[command(flatten)]
    pub vm: crate::session::live_vm::VmOptions,
}

#[derive(Debug, Clone, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StatusArgs {
    #[arg(skip)]
    #[serde(skip)]
    pub container: Option<super::stage_source::ContainerHint>,
    /// Container name/ID, task ID, stage directory, upper directory or workspace path.
    pub selector: Option<PathBuf>,
    #[arg(long = "store", short = 'o', value_name = "DIR", default_value_os_t = pvisor::default_session_home(), hide_default_value = true)]
    pub output_dir: PathBuf,
    #[arg(long)]
    pub json: bool,
    /// Execution only. Completed does not confirm writeback; use full status or review --history.
    #[arg(long, requires = "json", conflicts_with_all = ["review", "diff", "vm_socket"])]
    #[serde(default)]
    pub lifecycle: bool,
    /// Show the Run Bundle, safety evidence and staged changes.
    #[arg(long, hide = true, conflicts_with = "vm_socket")]
    pub review: bool,
    /// Include bounded unified diffs in the review view.
    #[arg(long, hide = true, conflicts_with_all = ["json", "vm_socket"])]
    pub diff: bool,
    #[arg(long, hide = true, default_value_t = 256 * 1024, requires = "diff")]
    pub max_diff_bytes: usize,
    #[arg(long, hide = true, default_value_t = 1024 * 1024, requires = "diff")]
    pub max_diff_file_bytes: u64,
}

#[derive(Debug, Clone, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KillArgs {
    /// Live task ID, stage directory or workspace path.
    pub selector: PathBuf,
    #[arg(long = "store", short = 'o', value_name = "DIR", default_value_os_t = pvisor::default_session_home(), hide_default_value = true)]
    pub output_dir: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InspectArgs {
    /// Task ID, stage directory, upper directory or workspace path.
    pub selector: Option<PathBuf>,
    #[arg(long = "store", short = 'o', value_name = "DIR", default_value_os_t = pvisor::default_session_home(), hide_default_value = true)]
    pub output_dir: PathBuf,
    /// Inspect the saved workspace of an immutable checkpoint.
    #[arg(long)]
    pub checkpoint: Option<String>,
    /// Select a saved workspace version.
    #[arg(long, conflicts_with = "checkpoint")]
    pub at: Option<String>,
    /// Command to run in the read-only view; defaults to $SHELL or /bin/bash.
    #[arg(last = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Clone, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SelectArgs {
    #[arg(long, hide = true)]
    #[serde(default)]
    pub(crate) no_hints: bool,
    #[arg(skip)]
    #[serde(skip)]
    pub release: Option<(String, String)>,
    #[arg(skip)]
    #[serde(skip)]
    pub container: Option<super::stage_source::ContainerHint>,
    /// Container name/ID, task ID, stage directory or workspace path.
    pub selector: PathBuf,
    /// Select a staged bind by its exact path inside the container.
    #[arg(long, value_name = "GUEST_PATH")]
    #[serde(default)]
    pub mount: Option<PathBuf>,
    /// Require the complete remaining inventory from the latest review, including changes outside the project.
    #[arg(long, value_name = "ID")]
    #[serde(default)]
    pub reviewed: Option<String>,
    /// List all remaining changes and ask before discarding. Requires a terminal.
    #[arg(short = 'i', long, conflicts_with_all = ["json", "reviewed"])]
    #[serde(default)]
    pub interactive: bool,
    /// Print a JSON receipt after a successful discard.
    #[arg(long, requires = "reviewed")]
    #[serde(default)]
    pub json: bool,
    #[arg(long = "store", short = 'o', value_name = "DIR", default_value_os_t = pvisor::default_session_home(), hide_default_value = true)]
    pub output_dir: PathBuf,
}
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) fn live_image(args: &StatusArgs) -> anyhow::Result<bool> {
    if args.lifecycle || args.review || args.diff {
        return Ok(false);
    }
    let Some(selector) = &args.selector else {
        return Ok(false);
    };
    let Some(instance) = super::stage_source::image(selector, &args.output_dir)? else {
        return Ok(false);
    };
    if !matches!(
        instance.state.as_str(),
        "running" | "starting" | "restarting"
    ) {
        return Ok(false);
    }
    let name = crate::terminal::shell::quote_path(selector);
    let store = pvisor::docker::Store::discover()?;
    let history = store.live_versions(&instance);
    let network = if instance.config.network {
        "enabled"
    } else {
        "off"
    };
    let mounts: Vec<_> = instance
        .config
        .mounts
        .iter()
        .filter(|m| m.staged)
        .map(|m| &m.target)
        .collect();
    if args.json {
        println!(
            "{}",
            serde_json::json!({
                "schema_version":1, "live":true, "state":instance.state, "name":instance.name,
                "container_id":instance.id, "network":network, "workspaces":mounts,
                "versions":history.as_ref().ok().map(|h| h.entries()),
                "versions_unavailable":history.as_ref().err().map(ToString::to_string),
            })
        );
        return Ok(true);
    }
    println!(
        "task: {name}\nstate: {}\nnetwork: {network}",
        instance.state
    );
    for path in mounts {
        println!("workspace: {}", path.display());
    }
    match history {
        Ok(history) => {
            println!(
                "Saved versions: {} (pending writes excluded)",
                history.entries().len()
            );
            for (index, entry) in history.entries().iter().enumerate() {
                if !entry.names.is_empty() {
                    println!("  {name}@{}: {}", index + 1, entry.names.join(", "));
                }
            }
            println!(
                "  pvisor history {name}\n  pvisor history pin {name} NAME\n  pvisor review {name}@latest --diff"
            );
            super::review::print_version_exec(history.record(), &name, "latest");
            println!("Apply: after confirmed exit");
        }
        Err(e) => println!("Versions unavailable: {e}"),
    }
    Ok(true)
}

pub(crate) fn status(context: &ServiceContext<'_>, args: StatusArgs) -> anyhow::Result<()> {
    if args.review || args.diff {
        return crate::session::review::review(
            context,
            crate::session::review::ReviewArgs {
                no_hints: false,
                container: None,
                selector: args.selector,
                output_dir: args.output_dir,
                json: args.json,
                diff: args.diff,
                max_diff_bytes: args.max_diff_bytes,
                max_diff_file_bytes: args.max_diff_file_bytes,
                checkpoint: None,
                mount: None,
                history: false,
                details: !args.json,
                files: false,
                ..Default::default()
            },
        );
    }
    let request = pvisor::session_service::StatusRequest {
        session: pvisor::session_service::SessionSelection {
            selector: args.selector,
            storage: args.output_dir.clone(),
        },
    };
    if args.lifecycle {
        let response = pvisor::session_service::SessionService::lifecycle_status(context, request)?;
        println!("{}", serde_json::to_string_pretty(&response)?);
        return Ok(());
    }
    let response = pvisor::session_service::SessionService::status(context, request)?;
    let record = &response.record;
    let image = args.container.as_ref().and_then(|_| {
        let store = pvisor::docker::Store::discover().ok()?;
        let instance = store.resolve(&record.owner_session_id).ok()?;
        if record.execution_id.as_deref() != Some(&instance.generation) {
            return None;
        }
        let stopped = store.requested_stop(&instance).ok()?;
        Some((instance, stopped))
    });
    if args.json {
        let mut json = status_json(&response);
        if let Some((instance, stopped)) = &image {
            json["stop_requested"] = (*stopped).into();
            json["exit_code"] = instance.exit_code.into();
        }
        println!("{}", serde_json::to_string_pretty(&json)?);
        return Ok(());
    }
    if let Some(c) = &args.container {
        println!("task: {}", c.argument);
    } else {
        println!("id: {}", record.session_id);
    }
    if let Some((instance, true)) = &image
        && let Some(code) = instance.exit_code
    {
        println!("state: stopped (exit {code}; stop requested)");
    } else {
        println!("state: {}", response.state.as_str());
    }
    if let Some(execution) = &response.live_execution {
        println!("execution: {:?}", execution.state);
    }
    println!(
        "pid: {}{}",
        record.pid,
        if response.live {
            " (live)"
        } else {
            " (offline)"
        }
    );
    if args.container.is_none() {
        println!("agent: {}", record.agent);
    }
    println!(
        "command: {}{}",
        shell_join(&record.command),
        if record.command_truncated {
            " [excerpt]"
        } else {
            ""
        }
    );
    if args.container.is_none() {
        println!("stage: {}", record.stage.display());
    }
    if let Some(storage) = record.overlay.as_ref().and_then(|o| o.storage.as_ref()) {
        let source = args
            .container
            .as_ref()
            .map(|c| c.argument.clone())
            .unwrap_or_else(|| crate::terminal::shell::quote_path(&record.stage));
        super::review::print_storage(storage, &source);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if storage.available {
            match selected(context, Some(&record.stage), &args.output_dir) {
                Ok(selected) => super::review::print_version_exec(&selected, &source, "latest"),
                Err(error) => println!("Historical exec unverified: {error}"),
            }
        }
    }
    if response.workspace_checkpoint_count > 0 {
        println!(
            "checkpoints: {} workspace",
            response.workspace_checkpoint_count
        );
    }
    if args.container.is_none()
        && let Some(blocker) = &response.execution_blocker
    {
        println!("execution checkpoint: unsupported ({blocker})");
    } else if response.execution_blocker.is_none() {
        println!("execution checkpoint: supported");
    }
    if let Some(session) = &response.execution {
        println!(
            "execution: {} ({} checkpoints)",
            session.state, session.checkpoint_count
        );
        if let Some(head) = &session.suspended_head {
            println!("suspended head: {head}");
        }
    }
    if response.apply_batch_count > 0 {
        println!("apply batches: {}", response.apply_batch_count);
        if let Some(summary) = &response.apply_summary {
            println!(
                "writeback: {} committed, {} pending",
                summary.committed, summary.pending
            );
            if summary.pending > 0 {
                let source = args
                    .container
                    .as_ref()
                    .map(|c| c.argument.clone())
                    .unwrap_or_else(|| crate::terminal::shell::quote_path(&record.stage));
                println!(
                    "RECOVERY REQUIRED: do not retry, drop or remove. Inspect: pvisor history {source} --applied"
                );
            }
        }
    }
    if let Some((instance, _)) = &image {
        println!(
            "network: {}",
            if instance.config.network {
                "enabled"
            } else {
                "off"
            }
        );
    } else {
        println!("net: {}", record.network);
        println!(
            "overlaynet: {}",
            record.overlaynet_listen.as_deref().unwrap_or("disabled")
        );
    }
    if let Some(observed) = &response.filesystem_observation {
        println!(
            "file accesses observed: {} operations, {} denied across {} paths ({} omitted)",
            observed.hits, observed.denied, observed.observed_paths, observed.overflow_hits
        );
        for sample in &observed.denied_samples {
            println!(
                "  denied {}: {}{}",
                sample.denied,
                sample.target,
                if sample.truncated { " [excerpt]" } else { "" }
            );
        }
    }
    if let Some(observed) = &response.network_observation {
        println!(
            "network accesses observed: {} policy allowed, {} denied, {} transport failures across {} destinations ({} omitted)",
            observed.policy_allowed,
            observed.denied,
            observed.transport_failures,
            observed.observed_targets,
            observed.overflow_hits
        );
        for sample in &observed.denied_samples {
            println!(
                "  denied {}: {}{}",
                sample.denied,
                sample.target,
                if sample.truncated { " [excerpt]" } else { "" }
            );
        }
    }
    if let Some(progress) = &response.execution_progress {
        println!(
            "controls: {} queued, {} in flight",
            progress.queued, progress.in_flight
        );
        if progress.outcome_unknown {
            println!("execution evidence: reconciliation required");
        }
    }
    println!(
        "gateway: {}",
        record.gateway_listen.as_deref().unwrap_or("disabled")
    );
    if let Some(overlay) = &record.overlay {
        let fs = response
            .filesystem
            .as_ref()
            .context("OverlayFS status missing")?;
        println!("fs: {:?} (read-only inspect available)", overlay.state);
        println!("target: {}", overlay.target.display());
        if args.container.is_none() {
            println!("upper: {}", overlay.upper.display());
        }
        if fs.satisfied > 0 {
            println!(
                "changes: {} pending, {} already satisfied on host",
                (fs.changed_files + fs.whiteouts).saturating_sub(fs.satisfied),
                fs.satisfied
            );
        } else {
            println!(
                "changes: {} paths, {} deletions",
                fs.changed_files, fs.whiteouts
            );
        }
    } else {
        println!("fs: host view (no OverlayFS workspace)");
    }
    Ok(())
}

fn status_json(response: &pvisor::session_service::StatusResponse) -> serde_json::Value {
    let record = &response.record;
    serde_json::json!({
        "schema_version": response.schema_version,
        "state": response.state,
        "run": record, "live": response.live, "live_execution": response.live_execution,
        "execution_progress": response.execution_progress,
        "checkpoint_capability": {"workspace": record.overlay.is_some(), "workspace_capture_requires": "confirmed_stopped", "execution": response.execution_blocker.is_none(), "execution_blocker": response.execution_blocker},
        "execution": response.execution, "workspace_checkpoint_count": response.workspace_checkpoint_count,
        "workspace_generation": record.overlay.as_ref().map(|o| o.generation),
        "apply_batch_count": response.apply_batch_count,
        "apply_summary": response.apply_summary,
        "observations": {"filesystem": response.filesystem_observation, "network": response.network_observation},
        "filesystem": response.filesystem,
    })
}

pub(crate) fn kill(context: &ServiceContext<'_>, args: KillArgs) -> anyhow::Result<()> {
    let record = selected(context, Some(&args.selector), &args.output_dir)?;
    let endpoint = record
        .live_control
        .as_ref()
        .filter(|endpoint| endpoint.is_available());
    if endpoint.is_none() {
        if pvisor::session_execution::terminate_suspended(&record)? {
            if args.json {
                println!(
                    "{}",
                    serde_json::json!({"schema_version":1,"operation":"kill","session_id":record.session_id,"state":"terminated","suspended_head_released":true})
                );
            } else {
                println!("terminated suspended Session {}", record.session_id);
            }
            return Ok(());
        }
        if record.state.is_stopped() {
            let _session = lock_selected_session(context, &record)?;
            let (current, _lease) = record.lock_current()?;
            context.check(&current)?;
            current.require_stopped()?;
            if args.json {
                println!(
                    "{}",
                    serde_json::json!({"schema_version":1,"operation":"kill",
                "session_id":current.session_id,"state":current.state,"already_stopped":true})
                );
            } else {
                println!("Session {} is already stopped", current.session_id);
            }
            return Ok(());
        }
        anyhow::bail!("Session has no valid recorded owner; only its durable state is available");
    }
    let endpoint = endpoint.context("Session has no valid recorded owner")?;
    endpoint.exchange_checked(
        &record.session_id,
        record
            .execution_id
            .as_deref()
            .context("Session has no Execution identity")?,
        pvisor::host_transport::InstanceCommand::Terminate {},
        context.check_cancelled,
    )?;
    if args.json {
        println!(
            "{}",
            serde_json::json!({"schema_version":1,"operation":"kill",
            "session_id":record.session_id,"state":"stopping","termination_requested":true,"cooperative":true})
        );
    } else {
        println!(
            "requested termination of Session {} (PID {})",
            record.session_id, record.pid
        );
    }
    Ok(())
}

pub(crate) fn inspect(context: &ServiceContext<'_>, args: InspectArgs) -> anyhow::Result<i32> {
    let selected = selected(context, args.selector.as_deref(), &args.output_dir)?;
    let endpoint = selected
        .live_control
        .as_ref()
        .filter(|endpoint| endpoint.is_available())
        .cloned();
    let mut record = selected.clone();
    // Declared before the mount so early-return cleanup retains the leases.
    let mut _leases = None;
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    let _version;
    let mount = if let Some(at) = &args.at {
        anyhow::ensure!(
            endpoint.is_none() && args.checkpoint.is_none(),
            "saved versions require a stopped task without --checkpoint"
        );
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        anyhow::bail!("workspace version {at} requires Linux x86-64 RNGK");
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let session = lock_selected_session(context, &selected)?;
            let history = pvisor::session_service::SessionService::workspace_versions(
                context,
                &pvisor::session_service::SessionSelection {
                    selector: args.selector,
                    storage: args.output_dir,
                },
            )?;
            record = history.record().clone();
            let lower = history.checkout(at)?;
            let scratch = tempfile::tempdir_in(record.stage_dir())?;
            let mut view = record.overlay.clone().context("missing workspace")?;
            view.stage_dir = scratch.path().to_owned();
            view.upper.upper_dir = scratch.path().join("upper");
            view.upper.work_dir = scratch.path().join("work");
            view.target = lower.path().to_owned();
            std::fs::create_dir(&view.upper.upper_dir)?;
            std::fs::create_dir(&view.upper.work_dir)?;
            let mount = InspectMount::local(
                &record.stage_dir(),
                &view,
                std::slice::from_ref(&view.target),
            )?;
            _version = (session, history, lower, scratch);
            mount
        }
    } else if let Some(endpoint) = endpoint {
        let execution = selected
            .execution_id
            .clone()
            .context("live Session has no Execution identity")?;
        let response = endpoint.exchange_checked(
            &selected.session_id,
            &execution,
            pvisor::host_transport::InstanceCommand::Inspect {
                checkpoint: args.checkpoint.clone(),
            },
            context.check_cancelled,
        )?;
        let cleanup = InspectCleanup(Some(InspectCleanupKind::Remote {
            endpoint,
            session: selected.session_id.clone(),
            execution,
            id: response["id"]
                .as_str()
                .context("inspect response missing id")?
                .to_owned(),
        }));
        InspectMount {
            mountpoint: serde_json::from_value(response["mountpoint"].clone())?,
            cleanup,
        }
    } else {
        let session = lock_selected_session(context, &selected)?;
        let (current, lease) = selected.lock_current()?;
        pvisor::session_service::check_selected_record(&selected, &current)?;
        record = current;
        context.check(&record)?;
        if let Some(id) = &args.checkpoint {
            let checkpoint = pvisor::checkpoint::resolve_checkpoint(&record, id)?;
            record = pvisor::checkpoint::workspace_view(&record, &checkpoint)?;
        } else {
            record.require_stopped()?;
        }
        _leases = Some((session, lease));
        let overlay = record
            .overlay
            .as_ref()
            .context("this Session has no OverlayFS workspace to inspect")?;
        let lowers = if record.overlay_lowers.is_empty() {
            vec![overlay.target.clone()]
        } else {
            record.overlay_lowers.clone()
        };
        InspectMount::local(&overlay.stage_dir, overlay, &lowers)?
    };
    let overlay = record
        .overlay
        .as_ref()
        .context("this Session has no OverlayFS workspace to inspect")?;

    let command = if args.command.is_empty() {
        vec![std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())]
    } else {
        args.command
    };
    let (program, command_args) = command.split_first().context("missing inspect command")?;
    use std::os::unix::process::ExitStatusExt;
    if let Some(check) = context.check_cancelled {
        check()?;
    }
    crate::host::process::become_subreaper()?;
    let (mut child, foreground) = crate::host::process::TerminalOwner::spawn_foreground(
        Command::new(program)
            .args(command_args)
            .current_dir(mount.mountpoint())
            .env("PVISOR_INSPECT", "1")
            .env("PVISOR_RUN_ID", &record.session_id)
            .env("PVISOR_OVERLAY_STAGE", &overlay.stage_dir),
    )
    .with_context(|| format!("execute inspect command `{program}`"))?;
    let mut tree =
        crate::host::process::OwnedTree::new(child.id() as i32, std::process::id() as i32, true)?;
    let mut deadline = None;
    let status = loop {
        tree.refresh()?;
        if tree.root_exited() {
            // Keep the group leader unreaped through cleanup on platforms that
            // use PGID ownership instead of pidfds.
            tree.cleanup(true)?;
            break child.wait()?;
        }
        if deadline.is_none()
            && context
                .check_cancelled
                .is_some_and(|check| check().is_err())
        {
            tree.signal_root(libc::SIGTERM)?;
            deadline = Some(std::time::Instant::now() + std::time::Duration::from_secs(1));
        }
        if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            tree.cleanup(true)?;
            break child.wait()?;
        }
        tree.wait_root(std::time::Duration::from_millis(10))?;
    };
    drop(foreground);
    // Even if this unmount hangs, the service and frontend have independently
    // armed, bounded whole-request tree cleanup before inspect was admitted.
    mount.close()?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)))
}

struct InspectMount {
    mountpoint: PathBuf,
    cleanup: InspectCleanup,
}

impl InspectMount {
    fn local(
        stage: &Path,
        overlay: &pvisor_core::overlay::OverlayRecord,
        lowers: &[PathBuf],
    ) -> anyhow::Result<Self> {
        let parent = stage.join("inspect");
        std::fs::create_dir_all(&parent)?;
        let root = parent.join(format!("{}-{}", std::process::id(), uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let inspect_root = InspectRoot(root);
        let session =
            mount_overlay_record_read_only(overlay, lowers, &inspect_root.0.join("merged"))?;
        Ok(Self {
            mountpoint: session.mountpoint().to_owned(),
            cleanup: InspectCleanup(Some(InspectCleanupKind::Local {
                inspect_root,
                session,
            })),
        })
    }

    fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }

    fn close(mut self) -> anyhow::Result<()> {
        self.cleanup.close()
    }
}

// Installed before subsequent fallible setup. Explicit close and unwinding use
// the same one-shot cleanup; Drop must not replace the command's primary error.
struct InspectCleanup(Option<InspectCleanupKind>);

enum InspectCleanupKind {
    Remote {
        endpoint: pvisor::host_transport::LiveControlRecord,
        session: String,
        execution: String,
        id: String,
    },
    Local {
        inspect_root: InspectRoot,
        session: ReadOnlyOverlayMount,
    },
}

impl InspectCleanup {
    fn close(&mut self) -> anyhow::Result<()> {
        match self.0.take() {
            Some(InspectCleanupKind::Remote {
                endpoint,
                session,
                execution,
                id,
            }) => endpoint
                .exchange(
                    &session,
                    &execution,
                    pvisor::host_transport::InstanceCommand::UnmountInspect { id },
                )
                .map(|_| ()),
            Some(InspectCleanupKind::Local {
                inspect_root,
                session,
            }) => {
                session.unmount()?;
                drop(inspect_root);
                Ok(())
            }
            None => Ok(()),
        }
    }
}

impl Drop for InspectCleanup {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

// Only the unique invocation directory is ours. Never recursively remove a
// mount or shared inspect/stage contents, including after failed construction.
struct InspectRoot(PathBuf);

impl Drop for InspectRoot {
    fn drop(&mut self) {
        // Failed mount construction can leave its empty mountpoint behind.
        // remove_dir cannot traverse contents or remove a still-mounted entry.
        let _ = std::fs::remove_dir(self.0.join("merged"));
        let _ = std::fs::remove_dir(&self.0);
    }
}

pub(crate) fn drop_overlay(context: &ServiceContext<'_>, args: SelectArgs) -> anyhow::Result<()> {
    use pvisor::session_service::{DropRequest, SessionService};
    anyhow::ensure!(
        args.mount.is_none(),
        "drop source must be pinned before dispatch"
    );
    let request = DropRequest {
        session: pvisor::session_service::SessionSelection {
            selector: Some(args.selector.clone()),
            storage: args.output_dir,
        },
    };
    let id = args
        .reviewed
        .context("discard requires confirmation or --reviewed ID")?;
    let response = SessionService::drop_reviewed(context, request, &id)?;
    if args.json {
        use pvisor::session_service::MutationOutcome;
        println!(
            "{}",
            serde_json::json!({
                "schema_version": 1,
                "operation": "drop",
                "session_id": response.session_id,
                "status": match response.outcome {
                    MutationOutcome::Dropped => "dropped",
                    MutationOutcome::AlreadyDropped => "already_dropped",
                }
            })
        );
    } else if args.release.is_none() {
        render_drop(
            response,
            args.container.as_ref(),
            &args.selector,
            args.no_hints,
        );
    }
    Ok(())
}
fn render_drop(
    response: pvisor::session_service::MutationResponse,
    container: Option<&super::stage_source::ContainerHint>,
    selector: &Path,
    no_hints: bool,
) {
    use pvisor::session_service::MutationOutcome;
    if no_hints {
        println!("Remaining proposals discarded. Applied files are unchanged.");
        return;
    }
    let display = container.map_or(response.session_id.as_str(), |hint| &hint.argument);
    match response.outcome {
        MutationOutcome::AlreadyDropped => {
            println!("remaining staged changes already dropped for {}", display)
        }
        MutationOutcome::Dropped => {
            println!("dropped remaining staged changes for {}", display)
        }
    }
    if !response.pins.is_empty() {
        let source = container
            .filter(|c| !c.mounted)
            .map(|c| c.argument.clone())
            .unwrap_or_else(|| crate::terminal::shell::quote_path(selector));
        println!(
            "Already applied files remain. Preserved host pins: {}",
            response.pins.join(", ")
        );
        println!("  pvisor history {source} --pinned");
        println!("Only to release retained versions before removal:");
        for pin in &response.pins {
            println!("  pvisor history unpin {source}@{pin}");
        }
    } else if let Some(hint) = container.filter(|hint| !hint.mounted) {
        println!(
            "Already applied files remain. To release the name: pvisor rm {}",
            hint.argument
        );
    } else if container.is_some() {
        println!(
            "Already applied files remain. To reuse a container name, check pvisor ps -a --no-trunc and run pvisor rm ID after resolving all mounts."
        );
    } else {
        println!(
            "Already applied files remain. Check writeback history: pvisor review {} --history",
            crate::terminal::shell::quote_path(selector)
        );
    }
}

fn shell_join(parts: &[String]) -> String {
    parts
        .iter()
        .map(|part| {
            if part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "-._/".contains(ch))
            {
                part.clone()
            } else {
                format!("{:?}", part)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_root_cleanup_handles_partial_construction_without_removing_contents() {
        let root = tempfile::tempdir().unwrap();
        let invocation = root.path().join("invocation");
        std::fs::create_dir_all(invocation.join("merged")).unwrap();
        drop(InspectRoot(invocation.clone()));
        assert!(!invocation.exists());
        assert!(root.path().is_dir());

        std::fs::create_dir_all(invocation.join("merged")).unwrap();
        let retained = invocation.join("merged/retain");
        std::fs::write(&retained, b"do not recursively remove").unwrap();
        drop(InspectRoot(invocation));
        assert_eq!(
            std::fs::read(retained).unwrap(),
            b"do not recursively remove"
        );
    }

    #[test]
    fn shell_join_quotes_only_when_needed() {
        assert_eq!(
            shell_join(&["rg".into(), "hello world".into()]),
            "rg \"hello world\""
        );
    }
}
