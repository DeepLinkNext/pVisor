//! Managed launch contracts exercised as an embedding caller, without a VM.
use async_trait::async_trait;
use pvisor::session_service::{ConfiguredLaunch, SessionService, StageLaunch};
use pvisor::{
    ExecutionContext, Executor, ExecutorOutput, FilesystemMode, OverlayFsSettings, OverlayHint,
    PVisor, PVisorConfig, ProcessExecutor, SessionConfig, SessionLineage, TaskExecutorKind,
    TaskPolicy, TaskStdio, VmSettings,
};
use pvisor_core::{
    ExecutionProfile, ExecutionState, ExecutorKind, ExecutorPlan, FilesystemAccess,
    FilesystemCapability, Invocation, IsolationKind, PolicyMode, SessionSpec, StdioMode,
};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn launch<'a>(workspace: &'a Path, storage: &'a Path) -> ConfiguredLaunch<'a> {
    ConfiguredLaunch {
        session_id: "configured",
        workspace,
        storage,
        stage: None,
        image: None,
        lineage: None,
    }
}

#[rstest::rstest]
#[case::hidden("pvisor.sandbox.hidden_paths", serde_json::json!(["/opt/tool/helper"]))]
#[case::gpu("pvisor.sandbox.no_gpu", serde_json::json!(true))]
fn retired_sandbox_restrictions_are_rejected_before_startup(
    #[case] key: &str,
    #[case] value: serde_json::Value,
) {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let visor = PVisor::builder().storage(&stage).build();
    let mut spec = SessionSpec::process("retired", "test", "/bin/true");
    spec.metadata.insert(key.into(), value);
    let error = visor.resolve_operation(spec).unwrap_err();
    assert!(error.to_string().contains(key), "{error}");
    assert!(!stage.exists());
}

#[tokio::test]
async fn configured_application_home_requires_explicit_projection() {
    // Supply real environment variables without mutating a shared test process.
    const CHILD: &str = "PVISOR_TEST_STATE_ROOT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let root = tempfile::tempdir().unwrap();
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "configured_application_home_requires_explicit_projection",
            ])
            .env(CHILD, "1")
            .env("HOME", root.path())
            .env("XDG_STATE_HOME", root.path().join("state"))
            .env("CODEX_HOME", root.path().join("codex"))
            .kill_on_drop(true);
        let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.status())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
        return;
    }

    let root = tempfile::tempdir().unwrap();
    let storage = root.path().join("stage");
    for program in ["/bin/true", "codex"] {
        let mut config = SessionConfig::default();
        config.task.command = vec![program.into()];
        config.task.inherit_env = false;
        for pass in [false, true] {
            if pass {
                config.task.pass_env.push("CODEX_HOME".into());
            }
            let spec =
                SessionService::configured_spec(&config, launch(root.path(), &storage)).unwrap();
            let Invocation::Process(process) = &spec.invocation;
            assert_eq!(process.env["HOME"], std::env::var("HOME").unwrap());
            assert_eq!(
                process.env["XDG_STATE_HOME"],
                std::env::var("XDG_STATE_HOME").unwrap()
            );
            assert_eq!(
                process.env.get("CODEX_HOME").cloned(),
                pass.then(|| std::env::var("CODEX_HOME").unwrap())
            );
            assert!(!spec.metadata.contains_key("pvisor.environment"));
            assert!(!spec.metadata.contains_key("pvisor.stage"));
            assert!(spec.capabilities.filesystem.is_empty());
            let runtime = PVisor::new();
            let plan = SessionService::prepare_managed(&runtime, spec, config.clone()).unwrap();
            assert_eq!(plan.config().task.pass_env, config.task.pass_env);
        }
    }
}

#[test]
fn continuation_projects_only_explicit_host_names_still_in_the_invocation() {
    let visor = PVisor::new();
    let mut config = SessionConfig::default();
    config.task.pass_env = vec!["REMOVED".into(), "EXPLICIT".into()];
    let mut spec = SessionSpec::process("projection", "test", "true");
    let Invocation::Process(process) = &mut spec.invocation;
    process.inherit_env = false;
    process.env.insert("EXPLICIT".into(), "provided".into());
    process.env.insert("LITERAL".into(), "sdk-only".into());
    spec.metadata.insert(
        "pvisor.environment".into(),
        serde_json::json!({"inherits_host": true, "projected_keys": ["REMOVED"]}),
    );
    let plan = SessionService::prepare_managed(&visor, spec, config).unwrap();
    assert!(!plan.config().task.inherit_env);
    assert_eq!(plan.config().task.pass_env, ["EXPLICIT"]);
    let Invocation::Process(admitted) = &plan.spec().invocation;
    assert_eq!(admitted.env["LITERAL"], "sdk-only");
}

#[test]
#[cfg(target_os = "linux")]
fn rootless_admission_does_not_infer_grants_or_arguments_from_the_program() {
    let executor =
        ProcessExecutor::rootless_with_launcher(std::env::current_exe().unwrap()).unwrap();
    let visor = PVisor::builder().executor(Arc::new(executor)).build();
    for program in ["agent", "codex", "/opt/client/zcode"] {
        let mut spec = SessionSpec::process("client", "test", program);
        spec.runtime.profile = ExecutionProfile::Safe;
        spec.capabilities.network = pvisor_core::NetworkCapability::Deny;
        let Invocation::Process(process) = &mut spec.invocation;
        process.inherit_env = false;
        process.args = vec!["--literal".into()];
        let prepared =
            SessionService::prepare_managed(&visor, spec, SessionConfig::default()).unwrap();
        let Invocation::Process(process) = &prepared.spec().invocation;
        assert!(!process.inherit_env);
        assert_eq!(process.args, ["--literal"]);
        assert!(prepared.spec().capabilities.filesystem.is_empty());
    }
}

#[test]
fn configured_host_request_preserves_policy_stdio_limits_and_lineage_without_starting() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    let storage = workspace.join("stage");
    let mut config = SessionConfig::default();
    config.task.agent = "test".into();
    config.task.command = vec!["/bin/echo".into(), "literal ; argument".into()];
    config.task.profile = ExecutionProfile::Safe;
    config.task.policy = TaskPolicy::Enforce;
    config.task.stdio = TaskStdio::Capture;
    config.task.timeout_ms = Some(1234);
    config.task.resource_limits.memory_bytes = Some(1 << 20);
    config.filesystem = FilesystemMode::Sandbox;
    let lineage = SessionLineage {
        parent_session_id: "parent".into(),
        checkpoint_id: "branch".into(),
    };
    let spec = SessionService::configured_spec(
        &config,
        ConfiguredLaunch {
            lineage: Some(&lineage),
            ..launch(&workspace, &storage)
        },
    )
    .unwrap();
    let Invocation::Process(process) = &spec.invocation;
    assert_eq!(process.program, "/bin/echo");
    assert_eq!(process.args, ["literal ; argument"]);
    assert_eq!(process.cwd.as_deref(), workspace.to_str());
    assert_eq!(process.stdin, StdioMode::Inherit);
    assert_eq!(
        (process.stdout, process.stderr),
        (StdioMode::Capture, StdioMode::Capture)
    );
    assert_eq!(spec.runtime.profile, ExecutionProfile::Safe);
    assert_eq!(spec.runtime.policy_mode, PolicyMode::Enforce);
    assert_eq!(spec.runtime.timeout_ms, Some(1234));
    assert_eq!(spec.runtime.resource_limits.memory_bytes, Some(1 << 20));
    assert_eq!(spec.metadata["pvisor.sandbox.required"], true);
    assert_eq!(spec.metadata["pvisor.sandbox.landlock"], true);
    assert_eq!(spec.metadata["pvisor.filesystem.mode"], "sandbox");
    assert_eq!(
        spec.metadata["pvisor.lineage"],
        serde_json::to_value(lineage).unwrap()
    );
    assert!(!spec.metadata.contains_key("pvisor.frontend"));
    assert!(spec.vm_inputs.guest_cwd.is_none());
    assert!(!storage.exists());
}

#[test]
fn configured_stage_keeps_project_scope_separate_from_guest_cwd() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    let storage = workspace.join("stage");
    let mut config = SessionConfig::default();
    config.task.executor = TaskExecutorKind::Vm;
    config.task.command = vec!["/bin/sh".into()];
    config.vm.rootfs = Some("/".into());
    config.overlayfs = Some(OverlayFsSettings {
        base: Some("/".into()),
        stage: Some(storage.clone()),
        stage_size_bytes: Some(4096),
        ..Default::default()
    });
    let stage = StageLaunch {
        cwd: "/work".into(),
        interactive: false,
        tty: Some([25, 90]),
        env: [("EXPLICIT".into(), "value".into())].into(),
        unset_env: vec!["REMOVED".into()],
    };
    let spec = SessionService::configured_spec(
        &config,
        ConfiguredLaunch {
            stage: Some(&stage),
            ..launch(&workspace, &storage)
        },
    )
    .unwrap();
    let Invocation::Process(process) = &spec.invocation;
    assert_eq!(process.stdin, StdioMode::Null);
    assert_eq!(process.cwd.as_deref(), Some("/work"));
    assert_eq!(process.env["PVISOR_STAGE"], "1");
    assert_eq!(process.env["EXPLICIT"], "value");
    assert_eq!(
        spec.metadata["pvisor.workspace"],
        serde_json::json!(workspace)
    );
    assert!(!spec.metadata.contains_key("pvisor.stage"));
    let drivers = PVisorConfig::from_session_config(
        &config,
        &storage,
        OverlayHint {
            stage_dir: Some(storage.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(drivers.overlay.stage_size_bytes, Some(4096));
    assert_eq!(
        spec.metadata[pvisor::session_service::PROJECT_APPLY_SCOPE_KEY]["root"],
        serde_json::json!(workspace)
    );
    assert_eq!(
        spec.vm_inputs.guest_cwd.as_deref(),
        Some(Path::new("/work"))
    );
    assert_eq!(
        spec.vm_inputs.stage_stdio,
        Some(pvisor::VmStageStdio {
            interactive: false,
            tty: Some([25, 90])
        })
    );
    assert_eq!(spec.vm_inputs.env_unset, ["REMOVED"]);
    assert!(
        !spec
            .metadata
            .contains_key(pvisor::session_execution::STORE_KEY)
    );
    assert!(!storage.exists());
}

#[test]
fn configured_image_uses_vm_environment_and_selects_an_external_snapshot_store() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let workspace = root.join("workspace");
    let storage = workspace.join("stage");
    let rootfs = root.join("rootfs");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&rootfs).unwrap();
    let image = pvisor::cache::PreparedImage {
        rootfs: rootfs.clone(),
        digest: "image-digest".into(),
        env: [("HOME".into(), "/image/home".into())].into(),
        entrypoint: vec![],
        cmd: vec![],
    };
    let mut config = SessionConfig::default();
    config.task.executor = TaskExecutorKind::Vm;
    config.task.command = vec!["/bin/true".into()];
    config.vm.rootfs = Some(rootfs);
    config.overlayfs = Some(OverlayFsSettings {
        target: Some("/project".into()),
        ..Default::default()
    });
    let spec = SessionService::configured_spec(
        &config,
        ConfiguredLaunch {
            image: Some(&image),
            ..launch(&workspace, &storage)
        },
    )
    .unwrap();
    let Invocation::Process(process) = &spec.invocation;
    assert!(!process.inherit_env);
    assert_eq!(process.env["HOME"], "/image/home");
    assert_eq!(process.cwd, None);
    assert!(!spec.metadata.contains_key("pvisor.environment"));
    assert_eq!(
        spec.vm_inputs.overlay_target.as_deref(),
        Some(Path::new("/project"))
    );
    assert_eq!(
        spec.vm_inputs.guest_cwd.as_deref(),
        Some(Path::new("/project"))
    );
    assert_eq!(spec.metadata["pvisor.vm.image_digest"], "image-digest");
    let store = Path::new(
        spec.metadata[pvisor::session_execution::STORE_KEY]
            .as_str()
            .unwrap(),
    );
    assert_eq!(store, root.join("pvisor-execution-snapshots/configured"));
    assert!(!store.exists());
    assert!(!storage.exists());
}

#[test]
fn invalid_configured_inputs_fail_before_storage_creation() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    let storage = workspace.join("stage");
    let mut config = SessionConfig::default();
    let project = |config: &SessionConfig| {
        SessionService::configured_spec(config, launch(&workspace, &storage))
    };
    assert!(
        project(&config)
            .unwrap_err()
            .to_string()
            .contains("missing Agent command")
    );
    config.task.command.push("/bin/true".into());
    config.task.pass_env.push("INVALID=NAME".into());
    assert!(
        project(&config)
            .unwrap_err()
            .to_string()
            .contains("--pass-env")
    );
    config.task.pass_env.clear();
    config.task.filesystem.push(FilesystemCapability {
        path: workspace.display().to_string(),
        access: FilesystemAccess::ReadWrite,
    });
    assert!(
        project(&config)
            .unwrap_err()
            .to_string()
            .contains("overlaps")
    );
    assert!(!storage.exists());
}

#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
#[tokio::test]
async fn prepared_filesystem_leases_follow_the_runtime_owner() {
    use pvisor::environment_snapshot::SnapshotStore;
    use pvisor::session_service::LaunchFilesystem;
    use pvisor_vm::api::RuntimeSupport;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("file"), b"baseline").unwrap();
    let prepare = |name: &str| {
        let store = root.join(name);
        let catalog = SnapshotStore::new(&store).unwrap();
        let base = if name == "rootfs" {
            catalog.prepare_rootfs(&project).unwrap()
        } else {
            catalog.prepare_workspace(&project).unwrap()
        };
        let pin = std::fs::File::open(base.root().parent().unwrap().join("reference")).unwrap();
        (
            pvisor::PreparedBase {
                store,
                base: base.reference().clone(),
            },
            pin,
        )
    };
    let (rootfs, root_pin) = prepare("rootfs");
    let (workspace, workspace_pin) = prepare("workspace");
    let mut config = SessionConfig::default();
    config.task.executor = TaskExecutorKind::Vm;
    config.task.workspace = Some(project.clone());
    config.vm.prepared_rootfs = Some(rootfs);
    config.overlayfs = Some(OverlayFsSettings {
        prepared_workspace: Some(workspace),
        base: Some(project.clone()),
        ..Default::default()
    });
    if pvisor_vm::api::VmPlatform::embedded_kernel().is_none() {
        std::fs::write(
            root.join(pvisor_vm::api::VmPlatform::firmware_name()),
            b"fixture",
        )
        .unwrap();
        config.vm.library_dir = Some(root.clone());
    }
    let leases = LaunchFilesystem::prepare(&mut config).await.unwrap();
    let check_held = || {
        for pin in [&root_pin, &workspace_pin] {
            assert_eq!(
                fs2::FileExt::try_lock_exclusive(pin).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    };
    check_held();
    let vm = pvisor::VmExecutor::new(config.vm.clone()).unwrap();
    let visor = leases
        .bind_vm(PVisor::builder(), vm, &project)
        .unwrap()
        .build();
    let retained = visor.clone();
    drop(visor);
    check_held();
    drop(retained);
    for pin in [&root_pin, &workspace_pin] {
        fs2::FileExt::try_lock_exclusive(pin).unwrap();
    }
}

#[test]
fn configured_drivers_preserve_overlay_and_network_selection() {
    let mut config = SessionConfig::default();
    config.overlaynet.mode = pvisor::OverlayNetMode::Proxy;
    config.overlaynet.policy = pvisor::OverlayNetPolicy::Deny;
    config.overlaynet.listen = "127.0.0.1:0".into();
    let overlay = OverlayHint {
        protect_target: true,
        ..Default::default()
    };
    let drivers =
        PVisorConfig::from_session_config(&config, Path::new("/stage"), overlay.clone()).unwrap();
    assert_eq!(drivers.overlay, overlay);
    assert_eq!(drivers.network.mode, pvisor::OverlayNetMode::Proxy);
    assert_eq!(drivers.network.listen, "127.0.0.1:0");
    assert_eq!(
        drivers.network.network.mode,
        pvisor_core::network::NetworkMode::NoNetwork
    );
    config.gateway.mode = pvisor::GatewayMode::Capture;
    let capture =
        PVisorConfig::from_session_config(&config, Path::new("/stage"), OverlayHint::default());
    #[cfg(feature = "gateway")]
    {
        let capture = capture.unwrap();
        let gateway = capture.gateway.unwrap();
        assert_eq!(gateway.output_dir, Path::new("/stage"));
        assert_eq!(gateway.proxy.network, capture.network.network);
    }
    #[cfg(not(feature = "gateway"))]
    assert!(capture.is_err());
}

struct SelectedExecutor {
    selections: Arc<AtomicUsize>,
    vm: Option<VmSettings>,
}
#[async_trait]
impl Executor for SelectedExecutor {
    fn descriptor(&self) -> ExecutorPlan {
        let mut plan = ProcessExecutor::default().descriptor();
        if self.vm.is_some() {
            plan.kind = ExecutorKind::VirtualMachine;
            plan.isolation = IsolationKind::VirtualMachine;
        }
        plan
    }
    fn capability_plan(&self, _: &SessionSpec, _: bool) -> pvisor_core::CapabilityEnforcementPlan {
        self.selections.fetch_add(1, Ordering::SeqCst);
        self.descriptor().capability_plan
    }
    fn continuation_settings(&self) -> Option<VmSettings> {
        self.vm.clone()
    }
    async fn execute(&self, context: &ExecutionContext) -> ExecutorOutput {
        ProcessExecutor::default().execute(context).await
    }
}
fn runtime(
    stage: &std::path::Path,
    selections: &Arc<AtomicUsize>,
    vm: Option<VmSettings>,
) -> PVisor {
    PVisor::builder()
        .storage(stage)
        .instance_control(false)
        .network(pvisor::NetworkDriverConfig::new(
            pvisor::OverlayNetMode::Off,
            Default::default(),
        ))
        .executor(Arc::new(SelectedExecutor {
            selections: selections.clone(),
            vm,
        }))
        .build()
}

#[tokio::test]
async fn admitted_executor_is_selected_once_and_plan_has_no_startup_effects() {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let selections = Arc::new(AtomicUsize::new(0));
    let visor = runtime(&stage, &selections, None);
    let mut spec = SessionSpec::process("admitted-session", "test", "/bin/sh");
    let Invocation::Process(process) = &mut spec.invocation;
    process.args = vec!["-c".into(), "exit 7".into()];
    spec.runtime.timeout_ms = Some(10_000);
    let plan = SessionService::prepare_managed(&visor, spec, SessionConfig::default()).unwrap();
    assert_eq!(plan.config().task.executor, TaskExecutorKind::Host);
    assert!(!stage.exists());
    assert_eq!(plan.spec().runtime.timeout_ms, Some(10_000));
    assert_eq!(plan.config().task.timeout_ms, Some(10_000));
    assert_eq!(selections.load(Ordering::SeqCst), 1);
    let result = plan.start().await.unwrap().wait().await.unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert_eq!(result.exit_code, Some(7));
    assert_eq!(selections.load(Ordering::SeqCst), 1);
}

#[rstest::rstest]
#[case::vm_to_host(TaskExecutorKind::Vm)]
#[case::container_to_host(TaskExecutorKind::Container)]
fn host_refuses_foreign_continuation_before_startup(#[case] requested: TaskExecutorKind) {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let visor = PVisor::builder().storage(&stage).build();
    let mut config = SessionConfig::default();
    config.task.executor = requested;
    let spec = SessionSpec::process("host-session", "test", "/bin/true");
    let error = SessionService::prepare_managed(&visor, spec, config)
        .err()
        .expect("the bound Host cannot satisfy another executor kind");
    assert!(error.to_string().contains("executor=host"), "{error:#}");
    assert!(!stage.exists());
}

#[test]
fn vm_mismatched_continuation_is_rejected_before_storage_or_execution() {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let selections = Arc::new(AtomicUsize::new(0));
    let visor = runtime(&stage, &selections, Some(VmSettings::default()));
    let error = SessionService::prepare_managed(
        &visor,
        SessionSpec::process("vm-session", "test", "/bin/true"),
        SessionConfig::default(),
    )
    .err()
    .expect("Host continuation cannot describe a VM Session");
    assert!(error.to_string().contains("executor=vm"), "{error:#}");
    assert!(!stage.exists());
}

#[test]
fn continuation_captures_selected_executor_and_runtime_settings() {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let selections = Arc::new(AtomicUsize::new(0));
    let actual = VmSettings {
        cpus: 3,
        memory_mib: 512,
        rootfs: Some(root.path().to_owned()),
        ..Default::default()
    };
    let visor = runtime(&stage, &selections, Some(actual.clone()));
    let mut unrelated = SessionConfig::default();
    unrelated.task.executor = TaskExecutorKind::Vm;
    unrelated.vm.cpus = 1;
    unrelated.vm.library_dir = Some(root.path().join("invalid-caller-library"));
    unrelated.gateway.mode = pvisor::GatewayMode::Capture;
    let mut spec = SessionSpec::process("vm-session", "test", "/bin/true");
    let inputs = pvisor::VmExecutionInputs {
        guest_cwd: Some("/work".into()),
        env_unset: vec!["HOME".into()],
        ..Default::default()
    };
    inputs.apply_to(&mut spec).unwrap();
    let plan = SessionService::prepare_managed(&visor, spec, unrelated).unwrap();
    assert_eq!(plan.vm_inputs(), &inputs);
    assert_eq!(plan.config().vm, actual);
    assert_eq!(plan.config().overlaynet.mode, pvisor::OverlayNetMode::Off);
    assert_eq!(plan.config().gateway.mode, pvisor::GatewayMode::Off);
    assert!(!stage.exists());
    drop(plan);
    assert!(!stage.exists());
}

#[tokio::test]
async fn caller_and_runtime_owned_sessions_bind_the_same_identity_before_launch() {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let visor = PVisor::builder().storage(&stage).build();
    let mut spec = SessionSpec::process("one-session", "test", "/bin/sh");
    let Invocation::Process(process) = &mut spec.invocation;
    process.args = vec!["-c".into(), "exit 0".into()];
    let caller = visor.session(spec.clone()).unwrap();
    let managed = SessionService::prepare_managed(&visor, spec, SessionConfig::default()).unwrap();
    assert_eq!(caller.session_id(), managed.session_id());
    assert_eq!(caller.kind(), pvisor::SessionKind::Task);
    assert_eq!(caller.state(), pvisor::SessionState::Created);
    assert_eq!(caller.state(), managed.state());
    assert_eq!(caller.root(), managed.root());
    assert_eq!(caller.spec().session_id, managed.spec().session_id);
    assert!(!stage.exists());
    drop(caller);
    let running = managed.start().await.unwrap();
    let selected = running.handle().execution_id().clone();
    let completed = running.wait().await.unwrap();
    assert_eq!(completed.session_id.as_str(), "one-session");
    assert_eq!(completed.execution_id, selected);
    assert_eq!(completed.state, ExecutionState::Completed);
    let saved = pvisor::Session::read_stage(&stage).unwrap().unwrap();
    assert_eq!(saved.session_id(), completed.session_id.as_str());
    assert_eq!(saved.active_execution(), selected.as_str());
    assert_eq!(saved.state(), pvisor::SessionState::Terminal);
}
