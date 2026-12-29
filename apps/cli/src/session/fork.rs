//! Workspace branches and native execution restoration for CLI Sessions.
use super::{
    execution,
    layout::{default_storage, paths_overlap, resolve_workspace},
    spawn::{Launch, execute_config},
};
use pvisor::docker::{Container, ContainerAdmission, Store};
use pvisor::session_service::paths::fork_stage_candidate;
use pvisor::session_service::{ServiceContext, check_selected_record, lock_selected_session};
use pvisor::{OverlayFsCommit, OverlayFsSettings};
use pvisor::{RunBundle, restore_logical_checkpoint};
use pvisor::{RunLineage, RunRecord};
use pvisor_journal::api::{DurableFiles, Persistence};

use anyhow::Context;
use clap::Args;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Clone, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ForkArgs {
    /// Foreground container name or ID, task ID, workspace, run.json, stage path or last.
    source: PathBuf,
    /// Branch into a new task: run a command on staged files or restore supported VM execution state.
    #[arg(long, value_enum, default_value = "workspace")]
    state: crate::session::checkpoint::Kind,
    /// Reuse a checkpoint of the selected kind instead of capturing one now.
    #[arg(long, value_name = "ID")]
    checkpoint: Option<String>,
    /// Empty or new directory for the child task's independent stage.
    #[arg(long)]
    stage: Option<PathBuf>,
    /// Unique child container name for a named workspace parent; otherwise a task label.
    #[arg(long)]
    name: Option<String>,
    /// Encoding for a newly captured execution checkpoint only.
    #[arg(long, value_enum)]
    ram_storage: Option<crate::session::checkpoint::RamStorage>,
    /// Read all captured RAM before starting an execution branch (already done for local macOS restores).
    #[arg(long)]
    eager_ram: bool,
    /// Durable idempotency key for an execution branch.
    #[arg(long)]
    request_id: Option<String>,
    #[arg(long, short = 'o', default_value = super::DEFAULT_STORAGE)]
    output_dir: PathBuf,
    /// Agent command; defaults to the source task's command.
    #[arg(last = true, allow_hyphen_values = true)]
    command: Vec<String>,
}

impl ForkArgs {
    pub(crate) fn restores_execution(&self) -> bool {
        self.state == crate::session::checkpoint::Kind::Execution
    }
    pub(crate) fn selection(&self) -> (&Path, &Path) {
        (&self.source, &self.output_dir)
    }
    pub(crate) fn pin_selection(&mut self, path: PathBuf) {
        self.source = path;
    }
}

pub(super) fn seed_project(
    parent: &Path,
    project: &Path,
    stage: &Path,
) -> anyhow::Result<RunLineage> {
    let parent = parent.canonicalize()?;
    anyhow::ensure!(
        !paths_overlap(stage, &parent)
            && !paths_overlap(stage, project)
            && std::fs::read_dir(stage)?.next().is_none(),
        "continuation requires an empty stage outside the source and project"
    );
    let source = pvisor::resolve_run(Some(&parent), &parent)?;
    let (source, _lease) = source.lock_current()?;
    let overlay = source
        .overlay
        .as_ref()
        .context("source has no staged workspace")?;
    anyhow::ensure!(
        source.stage_dir() == parent
            && overlay.stage_dir == parent
            && overlay.target == project
            && overlay.upper.path() == parent.join("upper")
            && source
                .executor
                .as_ref()
                .is_some_and(|e| e.isolation == pvisor_core::IsolationKind::VirtualMachine)
            && source.overlay_lowers.iter().all(|lower| lower == project)
            && !overlay.protect_target
            && overlay.baseline_lower.is_none()
            && pvisor_overlay_core::apply::load_apply_records(&parent)?.is_empty(),
        "expected an unapplied VM proposal for this project"
    );
    let checkpoint = pvisor::checkpoint::create_stopped_checkpoint_locked(&source, None)?;
    pvisor::checkpoint::pin_checkpoint(&checkpoint, stage)?;
    restore_logical_checkpoint(&checkpoint, &stage.join("upper"), &stage.join("preimages"))?;
    Ok(RunLineage {
        parent_run_id: source.run_id,
        checkpoint_id: checkpoint.checkpoint_id,
    })
}

pub(crate) async fn fork(context: &ServiceContext<'_>, args: ForkArgs) -> anyhow::Result<i32> {
    anyhow::ensure!(
        args.state == crate::session::checkpoint::Kind::Execution
            || args.request_id.is_none() && !args.eager_ram,
        "--request-id is only valid for execution fork"
    );
    anyhow::ensure!(
        args.state == crate::session::checkpoint::Kind::Execution || args.ram_storage.is_none(),
        "--ram-storage is only valid for execution capture"
    );
    anyhow::ensure!(
        args.state == crate::session::checkpoint::Kind::Workspace || args.command.is_empty(),
        "execution fork cannot replace the saved command"
    );
    anyhow::ensure!(
        args.checkpoint.is_none() || args.ram_storage.is_none(),
        "--ram-storage cannot change an existing checkpoint"
    );
    let source = super::selected(context, Some(&args.source), &args.output_dir)?;
    if args.state == crate::session::checkpoint::Kind::Execution {
        return fork_execution(context, args, source).await;
    }
    let source_session = lock_selected_session(context, &source)?;
    anyhow::ensure!(
        source_session.as_ref().is_none_or(|(session, _)| session
            .config()
            .overlayfs
            .as_ref()
            .is_none_or(|overlay| overlay.prepared_workspace.is_none())),
        "CAPABILITY_UNSUPPORTED: prepared workspace checkpoint fork is not supported; start a fresh Session with the selector"
    );
    // Hold ownership from selection through copy and durable source retention.
    // The runner starts only after releasing the source's lease.
    let (source, source_lease) = source.lock_current()?;
    context.check(&source)?;
    // Fail before checkpoint/stage mutations when the recorded policy cannot be reconstructed.
    let (mut config, required_sandbox) =
        pvisor::session_service::policy::workspace_config(&source)?;
    if required_sandbox {
        config.run.profile = pvisor_core::RunProfile::Safe;
    }
    super::config::reject_ask_config(&config)?;
    let selected_checkpoint = match args.checkpoint.as_deref() {
        Some(id) => {
            let checkpoint = pvisor::checkpoint::resolve_checkpoint(&source, id)?;
            super::config::reject_ask_file_policy(&checkpoint.access_policy)?;
            Some(checkpoint)
        }
        None => {
            if let Some(overlay) = &source.overlay {
                super::config::reject_ask_file_policy(&overlay.access_policy)?;
            }
            None
        }
    };
    let parent_isolation = source
        .executor
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("workspace fork lacks parent executor boundary evidence"))?
        .isolation;
    let run_id = format!("run-{}", uuid::Uuid::new_v4());
    let (admission, label) = reserve_workspace_child(&source, &run_id, args.name)?;
    let checkpoint = match selected_checkpoint {
        Some(checkpoint) => checkpoint,
        None => pvisor::checkpoint::create_stopped_checkpoint_locked(&source, None)?,
    };
    anyhow::ensure!(
        checkpoint.run_id == source.run_id,
        "checkpoint {} belongs to Session {}, not {}",
        checkpoint.checkpoint_id,
        checkpoint.run_id,
        source.run_id
    );
    let fork_workspace = source
        .workspace
        .clone()
        .unwrap_or_else(|| checkpoint.target.clone());
    let fork_workspace = resolve_workspace(&fork_workspace)?;
    config.run.workspace = Some(fork_workspace.clone());
    let (agent, command) = fork_command(&source.agent, &source.command, args.command);
    config.run.agent = label.unwrap_or(agent);
    config.run.command = command;
    config.overlayfs = Some(OverlayFsSettings {
        durability: pvisor_overlay_core::stage::policy(&checkpoint.preimages_snapshot)?,
        recording: pvisor_overlay_core::stage::recording(&checkpoint.preimages_snapshot)?,
        prepared_workspace: None,
        access_policy: checkpoint.access_policy.clone(),
        base: Some(checkpoint.target.clone()),
        target: None,
        merged_dir: None,
        compose: checkpoint
            .lower_dirs
            .iter()
            .filter(|lower| *lower != &checkpoint.target)
            .cloned()
            .collect(),
        stage: args.stage,
        stage_size_bytes: None,
        mount: Vec::new(),
        access: Vec::new(),
        commit: OverlayFsCommit::Manual,
    });
    // Validate the checkpoint's current sources before creating or pinning a child.
    let lowers = checkpoint
        .lower_dirs
        .iter()
        .map(|path| resolve_workspace(path))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let stage = match config
        .overlayfs
        .as_ref()
        .and_then(|overlay| overlay.stage.as_ref())
    {
        Some(path) => fork_stage_candidate(path)?,
        None => default_storage(&lowers, &run_id)?,
    };
    anyhow::ensure!(
        !stage.exists() || std::fs::read_dir(&stage)?.next().is_none(),
        "child stage must be empty or absent: {}",
        stage.display()
    );
    anyhow::ensure!(
        !paths_overlap(&stage, &source.stage_dir())
            && checkpoint
                .lower_dirs
                .iter()
                .chain(&lowers)
                .all(|lower| !lower.starts_with(&stage)),
        "child stage must not overlap the source Session or contain its filesystem layers"
    );
    Persistence::create_dir_all_durable(&stage)?;
    let upper = stage.join("upper");
    // Exclusive pin creation arbitrates competing forks targeting one empty
    // directory. A loser must never remove the winner's files during cleanup.
    pvisor::checkpoint::pin_checkpoint(&checkpoint, &stage)?;
    if let Err(error) = restore_logical_checkpoint(&checkpoint, &upper, &stage.join("preimages")) {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(error);
    }
    config
        .overlayfs
        .as_mut()
        .context("workspace fork requires OverlayFS settings")?
        .stage = Some(stage);
    drop(source_lease);
    drop(source_session);
    execute_config(
        config,
        run_id,
        Launch::WorkspaceFork {
            admission,
            lineage: RunLineage {
                parent_run_id: source.run_id,
                checkpoint_id: checkpoint.checkpoint_id,
            },
            parent_isolation,
        },
    )
    .await
}

fn reserve_workspace_child(
    source: &RunRecord,
    child_id: &str,
    name: Option<String>,
) -> anyhow::Result<(Option<ContainerAdmission>, Option<String>)> {
    // The owner holds the source directory lock. Never resolve a reusable parent name again.
    let parent =
        Store::find_existing_container(&source.run_id)?.filter(|entry| entry.id() == source.run_id);
    let Some(parent @ Container::Staged(staged)) = parent.as_ref() else {
        return Ok((None, name));
    };
    let bound = staged.record()?;
    check_selected_record(source, &bound)?;
    anyhow::ensure!(
        source.stage_dir() == bound.stage_dir(),
        "workspace fork source does not match its registered container stage"
    );
    // ID-only registration also covers native safe tasks with repeatable Agent labels.
    if parent.name() == parent.id() {
        Ok((Some(ContainerAdmission::reserve(child_id, None)?), name))
    } else {
        let admission = ContainerAdmission::reserve(child_id, name.as_deref())?;
        Ok((Some(admission), None))
    }
}

fn fork_command(
    source_agent: &str,
    source_command: &[String],
    command: Vec<String>,
) -> (String, Vec<String>) {
    if command.is_empty() {
        return (source_agent.to_owned(), source_command.to_vec());
    }
    let agent = super::config::command_name(&command)
        .unwrap_or(source_agent)
        .to_owned();
    (agent, command)
}

pub(crate) async fn resume_execution(
    context: &ServiceContext<'_>,
    source: RunRecord,
    request_id: Option<String>,
    eager_ram: bool,
) -> anyhow::Result<i32> {
    use pvisor::session_service::{
        ResumeRequest, ResumeResponse, SessionSelection, SessionService,
    };
    reject_ask_restore_source(context, &source)?;
    let response = SessionService::resume(
        context,
        ResumeRequest {
            session: SessionSelection {
                selector: Some(source.stage_dir()),
                storage: source.storage,
            },
            request_id,
            eager_ram,
        },
        execute_restored,
    )
    .await?;
    match response {
        ResumeResponse::AlreadyAdmitted { stage } => {
            run_log!("resume request already admitted: {}", stage.display());
            Ok(0)
        }
        ResumeResponse::Finished { exit_code } => Ok(exit_code),
    }
}

async fn fork_execution(
    context: &ServiceContext<'_>,
    args: ForkArgs,
    source: RunRecord,
) -> anyhow::Result<i32> {
    use pvisor::session_service::{
        ExecutionForkRequest, ExecutionForkResponse, SessionSelection, SessionService,
    };
    reject_ask_restore_source(context, &source)?;
    let response = SessionService::fork_execution(
        context,
        ExecutionForkRequest {
            session: SessionSelection {
                selector: Some(source.stage_dir()),
                storage: source.storage,
            },
            checkpoint: args.checkpoint,
            stage: args.stage,
            name: args.name,
            ram_storage: args.ram_storage.map(Into::into),
            eager_ram: args.eager_ram,
            request_id: args.request_id,
        },
        execute_restored,
    )
    .await?;
    match response {
        ExecutionForkResponse::AlreadyAdmitted { session_id, stage } => {
            run_log!(
                "fork request already admitted: Session {} at {}",
                session_id,
                stage.display()
            );
            Ok(0)
        }
        ExecutionForkResponse::Finished { exit_code } => Ok(exit_code),
    }
}

fn reject_ask_restore_source(
    context: &ServiceContext<'_>,
    source: &RunRecord,
) -> anyhow::Result<()> {
    let session = lock_selected_session(context, source)?;
    // Policy inspection does not mutate the Execution. The execution-operation
    // lease above fences its identity/config while a live source keeps its RAM
    // and workspace lease. Restore/fork admission takes its own runtime locks.
    let current = RunRecord::read(&source.stage_dir())?;
    check_selected_record(source, &current)?;
    context.check(&current)?;
    if let Some(overlay) = &current.overlay {
        super::config::reject_ask_file_policy(&overlay.access_policy)?;
    }
    if let Some((session, _)) = &session {
        super::config::reject_ask_config(session.config())?;
        super::config::reject_ask_policies(&session.spec().policies, &Default::default())?;
    }
    Ok(())
}

async fn execute_restored(
    execution: pvisor::session_service::RestoredExecution,
) -> anyhow::Result<i32> {
    super::config::reject_ask_config(&execution.config)?;
    super::config::reject_ask_policies(&execution.spec.policies, &execution.overlay.access_policy)?;
    let stage = execution.stage.clone();
    let managed = execution
        .start_with(|config, stage, executor, overlay| {
            let builder = execution::builder(config, stage, overlay, false)?
                .executor(Arc::new(executor))
                .event_sink(Arc::new(super::trajectory::open(config, stage)?));
            Ok(builder.build())
        })
        .await?;
    execution::announce(managed.handle());
    let result = execution::wait(managed).await?;
    run_log!("Run Bundle: {}", RunBundle::path(&stage).display());
    if let Some(failure) = &result.failure {
        run_log!(
            "pVisor task failed: {:?}: {}",
            failure.kind,
            failure.message
        );
    }
    Ok(super::exit_code(result.state, result.exit_code))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pvisor::session_execution::{
        ForkOptions, ForkRequest, ResumeRequest, SESSION_SCHEMA_VERSION,
    };
    use pvisor::{RunConfig, RunExecutorKind, Session, SessionState};

    #[test]
    fn workspace_child_registration_follows_the_bound_parent_not_its_label() {
        const TEST: &str = "session::fork::tests::workspace_child_registration_follows_the_bound_parent_not_its_label";
        if std::env::var("PVISOR_FORK_FIXTURE").as_deref() != Ok(TEST) {
            let root = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST])
                .env("PVISOR_FORK_FIXTURE", TEST)
                .env("PVISOR_RUN_HOME", root.path().join("runs"))
                .env("PVISOR_DOCKER_HOME", root.path().join("docker"))
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let make_record = || {
            let id = format!("run-{}", uuid::Uuid::new_v4());
            let stage = temp.path().canonicalize().unwrap().join(&id);
            std::fs::create_dir_all(stage.join("upper")).unwrap();
            let record: RunRecord = serde_json::from_value(serde_json::json!({
                "schema_version":3, "completion_protocol":2, "run_id":id, "session_id":id,
                "execution_id":"execution-test","agent":"label","command":["true"],
                "executor":{"name":"test","kind":"process","isolation":"rootless_process"},
                "pid":0,"state":"running","started_at_unix_ms":1,"storage":stage,
                "network":{},"gateway_listen":null,
                "overlay":{"id":id,"generation":0,"target":temp.path(),
                    "upper":{"upper_dir":stage.join("upper"),"work_dir":stage.join("work")},
                    "merged_dir":stage.join("merged"),"stage_dir":stage,"auto_apply":false,"state":"staged"}
            })).unwrap();
            record.write().unwrap();
            record
        };
        let parent = make_record();
        let child = make_record();
        let reserve =
            |name: &str| reserve_workspace_child(&parent, &child.run_id, Some(name.into()));
        let (native, label) = reserve("legacy label").unwrap();
        assert!(native.is_none());
        assert_eq!(label.as_deref(), Some("legacy label"));
        ContainerAdmission::reserve(&parent.run_id, Some("coding"))
            .unwrap()
            .publish(&parent)
            .unwrap();
        assert!(reserve("coding").is_err());
        let (admission, label) = reserve("branch").unwrap();
        assert!(label.is_none());
        admission.unwrap().publish(&child).unwrap();
        let lookup = |name| Store::find_existing_container(name).unwrap().unwrap();
        assert_eq!(lookup("coding").id(), parent.run_id);
        assert_eq!(lookup("branch").id(), child.run_id);
        assert_eq!(lookup(&child.run_id).name(), "branch");

        let unnamed = make_record();
        let (admission, _) = reserve_workspace_child(&parent, &unnamed.run_id, None).unwrap();
        admission.unwrap().publish(&unnamed).unwrap();
        let next = make_record();
        let (admission, label) =
            reserve_workspace_child(&unnamed, &next.run_id, Some("branch".into())).unwrap();
        assert_eq!(label.as_deref(), Some("branch"));
        admission.unwrap().publish(&next).unwrap();
        assert_eq!(lookup(&next.run_id).name(), next.run_id);
        assert_eq!(lookup("branch").id(), child.run_id);
    }

    #[test]
    fn fork_inherits_or_reidentifies_the_agent_with_its_command() {
        let source = vec!["/bin/sh".into(), "-c".into(), "work".into()];
        assert_eq!(
            fork_command("sh", &source, Vec::new()),
            ("sh".into(), source)
        );
        assert_eq!(
            fork_command("sh", &[], vec!["/usr/local/bin/codex".into()]),
            ("codex".into(), vec!["/usr/local/bin/codex".into()])
        );
    }

    fn write_session(session: &Session) {
        pvisor::write_private_json(&session.root().join("session.json"), session).unwrap();
    }

    fn patch_session(session: &mut Session, edit: impl FnOnce(&mut serde_json::Value)) {
        let mut value = serde_json::to_value(&*session).unwrap();
        edit(&mut value);
        *session = serde_json::from_value(value).unwrap();
    }

    fn fixture(root: &Path) -> (RunRecord, Session) {
        let record: RunRecord = serde_json::from_value(serde_json::json!({
            "schema_version":1,"run_id":"session-fence","execution_id":"execution-old","session_id":"session-fence",
            "agent":"probe","pid":0,"command":["probe"],"state":"hibernated",
            "started_at_unix_ms":1,"finished_at_unix_ms":2,"storage":root,"network":{},"gateway_listen":null,"overlay":null
        })).unwrap();
        record.write().unwrap();
        let mut config = RunConfig::default();
        config.run.executor = RunExecutorKind::Vm;
        config.overlaynet.mode = pvisor::OverlayNetMode::Off;
        let session: Session = serde_json::from_value(serde_json::json!({
            "version":SESSION_SCHEMA_VERSION,"run_id":record.run_id,"root":root,
            "active_execution":"execution-current","owner_epoch":"execution-current","kind":"task","state":"suspended",
            "profile":{"active_stage":root,"previous_stage":root,
            "config":config,"spec":pvisor_core::RunSpec::process("session-fence", "probe", "probe"),
            "head":null,"checkpoints":{},"requests":{},"resumes":{},"forks":{},"stores":[root.join("execution-snapshots")]}
        })).unwrap();
        (record, session)
    }
    fn assert_conflict(error: anyhow::Error) {
        assert_eq!(
            error
                .downcast_ref::<pvisor_core::host_protocol::AgentCtlHostError>()
                .unwrap()
                .code,
            pvisor_core::host_protocol::AgentCtlHostErrorCode::Conflict
        );
    }

    #[tokio::test]
    async fn workspace_selector_fork_rejects_before_checkpoint_or_child_stage() {
        let root = tempfile::tempdir().unwrap();
        let (source, mut session) = fixture(root.path());
        patch_session(&mut session, |value| {
            value["active_execution"] = serde_json::json!(source.execution_id.clone().unwrap());
        });
        let overlay = OverlayFsSettings {
            prepared_workspace: Some(pvisor::PreparedBase {
                store: root.path().join("private-workspace-store"),
                base: pvisor::BaseReference { id: "a".repeat(64) },
            }),
            ..Default::default()
        };
        patch_session(&mut session, |value| {
            value["profile"]["config"]["overlayfs"] = serde_json::to_value(overlay).unwrap();
        });
        write_session(&session);
        let checkpoints = root.path().join("checkpoints");
        std::fs::create_dir(&checkpoints).unwrap();
        std::fs::write(
            checkpoints.join("sentinel"),
            b"unchanged checkpoint backing",
        )
        .unwrap();
        let child = root.path().join("uncreated-child");
        let before_record = serde_json::to_value(&source).unwrap();
        let before_session = serde_json::to_value(&session).unwrap();
        let error = fork(
            &ServiceContext::default(),
            ForkArgs {
                source: root.path().into(),
                state: crate::session::checkpoint::Kind::Workspace,
                checkpoint: None,
                stage: Some(child.clone()),
                name: None,
                ram_storage: None,
                eager_ram: false,
                request_id: None,
                output_dir: root.path().into(),
                command: vec![],
            },
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("CAPABILITY_UNSUPPORTED: prepared workspace checkpoint fork"),
            "{error:#}"
        );
        assert!(!child.exists());
        assert_eq!(std::fs::read_dir(&checkpoints).unwrap().count(), 1);
        assert_eq!(
            std::fs::read(checkpoints.join("sentinel")).unwrap(),
            b"unchanged checkpoint backing"
        );
        assert_eq!(
            serde_json::to_value(RunRecord::read(root.path()).unwrap()).unwrap(),
            before_record
        );
        assert_eq!(
            serde_json::to_value(session.current().unwrap()).unwrap(),
            before_session
        );
    }

    #[tokio::test]
    async fn execution_fork_policy_check_preserves_the_live_execution_lease() {
        let root = tempfile::tempdir().unwrap();
        let (source, mut session) = fixture(root.path());
        patch_session(&mut session, |value| {
            value["active_execution"] = serde_json::json!(source.execution_id.clone().unwrap());
        });
        let mut stored = serde_json::to_value(&session).unwrap();
        stored["state"] = serde_json::to_value(SessionState::Running).unwrap();
        session = serde_json::from_value(stored).unwrap();
        write_session(&session);
        let (_, live_execution) = source.lock_current().unwrap();
        let before = std::fs::read(root.path().join("run.json")).unwrap();

        reject_ask_restore_source(&ServiceContext::default(), &source).unwrap();

        assert!(source.lock_current().is_err());
        assert_eq!(std::fs::read(root.path().join("run.json")).unwrap(), before);
        drop(live_execution);
    }

    #[tokio::test]
    async fn execution_restore_rejects_recorded_and_spec_asks_before_service_mutation() {
        for location in ["recorded", "spec"] {
            let root = tempfile::tempdir().unwrap();
            let (mut source, mut session) = fixture(root.path());
            patch_session(&mut session, |value| {
                value["active_execution"] = serde_json::json!(source.execution_id.clone().unwrap());
            });
            let ask =
                pvisor_core::FileAccessPolicy::new_with_ask(vec![], vec!["secret".into()], vec![])
                    .unwrap();
            if location == "spec" {
                patch_session(&mut session, |value| {
                    value["profile"]["spec"]["policies"]["session"]["filesystem"] =
                        serde_json::to_value(ask).unwrap();
                });
            } else {
                source.overlay = Some(
                    serde_json::from_value(serde_json::json!({
                        "id":"session-fence","target":root.path(),
                        "upper":{"upper_dir":root.path().join("upper"),"work_dir":root.path().join("work")},
                        "merged_dir":root.path().join("merged"),"stage_dir":root.path(),
                        "auto_apply":false,"state":"staged","access_policy":ask
                    }))
                    .unwrap(),
                );
                source.write().unwrap();
            }
            write_session(&session);
            assert!(session.config().overlayfs.is_none());
            let before_session = serde_json::to_value(session.current().unwrap()).unwrap();
            let before_record = std::fs::read(root.path().join("run.json")).unwrap();
            for _ in 0..2 {
                let error = resume_execution(
                    &ServiceContext::default(),
                    source.clone(),
                    Some("retry".into()),
                    false,
                )
                .await
                .unwrap_err();
                assert!(error.to_string().contains("ask file policies"), "{error:#}");
                let error = fork_execution(
                    &ServiceContext::default(),
                    ForkArgs {
                        source: root.path().into(),
                        state: crate::session::checkpoint::Kind::Execution,
                        checkpoint: None,
                        stage: Some(root.path().join("child")),
                        name: None,
                        ram_storage: None,
                        eager_ram: false,
                        request_id: Some("retry".into()),
                        output_dir: root.path().into(),
                        command: vec![],
                    },
                    source.clone(),
                )
                .await
                .unwrap_err();
                assert!(error.to_string().contains("ask file policies"), "{error:#}");
                assert_eq!(
                    serde_json::to_value(session.current().unwrap()).unwrap(),
                    before_session
                );
                assert_eq!(
                    std::fs::read(root.path().join("run.json")).unwrap(),
                    before_record
                );
                assert!(!root.path().join("child").exists());
                assert!(!root.path().join("executions").exists());
            }
        }
    }

    #[tokio::test]
    async fn cached_resume_and_fork_replays_are_fenced_under_session_lock() {
        let root = tempfile::tempdir().unwrap();
        let (source, mut session) = fixture(root.path());
        let resume = ResumeRequest {
            stage: root.path().into(),
            eager_ram: false,
        };
        let fork = ForkRequest {
            options: ForkOptions {
                checkpoint: None,
                stage: None,
                name: None,
                ram_storage: None,
                eager_ram: false,
            },
            stage: root.path().join("unconfirmed-child"),
            session_id: "child".into(),
            checkpoint_id: "checkpoint".into(),
        };
        patch_session(&mut session, |value| {
            value["profile"]["resumes"]["replay"] = serde_json::to_value(resume).unwrap();
            value["profile"]["forks"]["replay"] = serde_json::to_value(fork).unwrap();
        });
        write_session(&session);
        let before = std::fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_conflict(
            resume_execution(
                &ServiceContext::default(),
                source.clone(),
                Some("replay".into()),
                false,
            )
            .await
            .unwrap_err(),
        );
        let args = ForkArgs {
            source: root.path().into(),
            state: crate::session::checkpoint::Kind::Execution,
            checkpoint: None,
            stage: None,
            name: None,
            ram_storage: None,
            eager_ram: false,
            request_id: Some("replay".into()),
            output_dir: root.path().into(),
            command: vec![],
        };
        assert_conflict(
            fork_execution(&ServiceContext::default(), args, source)
                .await
                .unwrap_err(),
        );
        assert_eq!(
            session.current().unwrap().active_execution(),
            "execution-current"
        );
        // The operation lease may be created, but no branch or restore is staged.
        assert!(!root.path().join("unconfirmed-child").exists());
        assert!(before.iter().all(|name| root.path().join(name).exists()));
    }
}
