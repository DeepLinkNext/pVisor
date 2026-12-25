//! Managed launch contracts exercised as an embedding caller, without a VM.
use async_trait::async_trait;
use pvisor::session_service::{ConfiguredLaunch, SessionService, StageLaunch};
use pvisor::{
    ExecutionContext, ExecutorOutput, FilesystemMode, OverlayFsSettings, OverlayHint, PVisor,
    PVisorConfig, ProcessExecutor, RunConfig, RunExecutor, RunExecutorKind, RunLineage, RunPolicy,
    RunStdio, VmSettings,
};
use pvisor_core::{
    ExecutorKind, ExecutorPlan, FilesystemAccess, FilesystemCapability, IsolationKind, PolicyMode,
    RunInvocation, RunProfile, RunSpec, RunState, StdioMode,
};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn launch<'a>(workspace: &'a Path, storage: &'a Path) -> ConfiguredLaunch<'a> {
    ConfiguredLaunch {
        run_id: "configured",
        workspace,
        storage,
        stage: None,
        image: None,
        lineage: None,
    }
}

#[test]
fn configured_host_request_preserves_policy_stdio_limits_and_lineage_without_starting() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    let storage = workspace.join("stage");
    let mut config = RunConfig::default();
    config.run.agent = "test".into();
    config.run.command = vec!["/bin/echo".into(), "literal ; argument".into()];
    config.run.profile = RunProfile::Safe;
    config.run.policy = RunPolicy::Enforce;
    config.run.stdio = RunStdio::Capture;
    config.run.timeout_ms = Some(1234);
    config.run.resource_limits.memory_bytes = Some(1 << 20);
    config.filesystem = FilesystemMode::Sandbox;
    let lineage = RunLineage {
        parent_run_id: "parent".into(),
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
    let RunInvocation::Process(process) = &spec.invocation;
    assert_eq!(process.program, "/bin/echo");
    assert_eq!(process.args, ["literal ; argument"]);
    assert_eq!(process.cwd.as_deref(), workspace.to_str());
    assert_eq!(process.stdin, StdioMode::Inherit);
    assert_eq!(
        (process.stdout, process.stderr),
        (StdioMode::Capture, StdioMode::Capture)
    );
    assert_eq!(spec.runtime.profile, RunProfile::Safe);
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
    assert!(!spec.metadata.contains_key("pvisor.vm.guest_cwd"));
    assert!(!storage.exists());
}

#[test]
fn configured_stage_keeps_project_scope_separate_from_guest_cwd() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    let storage = workspace.join("stage");
    let mut config = RunConfig::default();
    config.run.executor = RunExecutorKind::Vm;
    config.run.command = vec!["/bin/sh".into()];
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
    let RunInvocation::Process(process) = &spec.invocation;
    assert_eq!(process.stdin, StdioMode::Null);
    assert_eq!(process.cwd.as_deref(), Some("/work"));
    assert_eq!(process.env["PVISOR_STAGE"], "1");
    assert_eq!(process.env["EXPLICIT"], "value");
    assert_eq!(
        spec.metadata["pvisor.workspace"],
        serde_json::json!(workspace)
    );
    assert_eq!(
        spec.metadata["pvisor.stage"],
        serde_json::json!({
            "scope": "whole-rootfs", "path": storage, "size_limit_bytes": 4096
        })
    );
    assert_eq!(
        spec.metadata[pvisor::session_service::PROJECT_APPLY_SCOPE_KEY]["root"],
        serde_json::json!(workspace)
    );
    assert_eq!(spec.metadata["pvisor.vm.guest_cwd"], "/work");
    assert_eq!(
        spec.metadata["pvisor.vm.stage_stdio"],
        serde_json::json!({"interactive":false,"tty":[25,90]})
    );
    assert_eq!(
        spec.metadata["pvisor.vm.env_unset"],
        serde_json::json!(["REMOVED"])
    );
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
    let mut config = RunConfig::default();
    config.run.executor = RunExecutorKind::Vm;
    config.run.command = vec!["/bin/true".into()];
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
    let RunInvocation::Process(process) = &spec.invocation;
    assert!(!process.inherit_env);
    assert_eq!(process.env["HOME"], "/image/home");
    assert_eq!(process.cwd, None);
    assert_eq!(
        spec.metadata["pvisor.environment"],
        serde_json::json!({
            "inherits_host": false, "projected_keys": process.env.keys().collect::<Vec<_>>()
        })
    );
    assert_eq!(spec.metadata["pvisor.vm.overlay_target"], "/project");
    assert_eq!(spec.metadata["pvisor.vm.guest_cwd"], "/project");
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
    let mut config = RunConfig::default();
    let project =
        |config: &RunConfig| SessionService::configured_spec(config, launch(&workspace, &storage));
    assert!(
        project(&config)
            .unwrap_err()
            .to_string()
            .contains("missing Agent command")
    );
    config.run.command.push("/bin/true".into());
    config.run.pass_env.push("INVALID=NAME".into());
    assert!(
        project(&config)
            .unwrap_err()
            .to_string()
            .contains("--pass-env")
    );
    config.run.pass_env.clear();
    config.run.filesystem.push(FilesystemCapability {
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
    let mut config = RunConfig::default();
    config.run.executor = RunExecutorKind::Vm;
    config.run.workspace = Some(project.clone());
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
    let mut config = RunConfig::default();
    config.overlaynet.mode = pvisor::OverlayNetMode::Proxy;
    config.overlaynet.policy = pvisor::OverlayNetPolicy::Deny;
    config.overlaynet.listen = "127.0.0.1:0".into();
    let overlay = OverlayHint {
        protect_target: true,
        ..Default::default()
    };
    let drivers =
        PVisorConfig::from_run_config(&config, Path::new("/stage"), overlay.clone()).unwrap();
    assert_eq!(drivers.overlay, overlay);
    assert_eq!(drivers.network.mode, pvisor::OverlayNetMode::Proxy);
    assert_eq!(drivers.network.listen, "127.0.0.1:0");
    assert_eq!(
        drivers.network.network.mode,
        pvisor_core::network::NetworkMode::NoNetwork
    );
    config.gateway.mode = pvisor::GatewayMode::Capture;
    let capture =
        PVisorConfig::from_run_config(&config, Path::new("/stage"), OverlayHint::default());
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
impl RunExecutor for SelectedExecutor {
    fn descriptor(&self) -> ExecutorPlan {
        let mut plan = ProcessExecutor::default().descriptor();
        if self.vm.is_some() {
            plan.kind = ExecutorKind::VirtualMachine;
            plan.isolation = IsolationKind::VirtualMachine;
        }
        plan
    }
    fn supports(&self, _: &RunInvocation) -> bool {
        self.selections.fetch_add(1, Ordering::SeqCst) == 0
    }
    fn continuation_settings(&self) -> Option<(VmSettings, pvisor::features::FeatureSettings)> {
        self.vm
            .clone()
            .map(|settings| (settings, Default::default()))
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
        .executors(vec![Arc::new(SelectedExecutor {
            selections: selections.clone(),
            vm,
        })])
        .build()
}

#[tokio::test]
async fn admitted_executor_is_selected_once_and_plan_has_no_startup_effects() {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let selections = Arc::new(AtomicUsize::new(0));
    let visor = runtime(&stage, &selections, None);
    let mut spec = RunSpec::process("admitted-session", "test", "/bin/sh");
    let RunInvocation::Process(process) = &mut spec.invocation;
    process.args = vec!["-c".into(), "exit 7".into()];
    spec.runtime.timeout_ms = Some(10_000);
    let mut unrelated = RunConfig::default();
    unrelated.run.executor = RunExecutorKind::Vm;
    let plan = SessionService::prepare_managed(&visor, spec, unrelated).unwrap();
    assert_eq!(plan.config().run.executor, RunExecutorKind::Host);
    assert!(!stage.exists());
    assert_eq!(plan.spec().runtime.timeout_ms, Some(10_000));
    assert_eq!(plan.config().run.timeout_ms, Some(10_000));
    assert_eq!(selections.load(Ordering::SeqCst), 1);
    let result = plan.start().await.unwrap().wait().await.unwrap();
    assert_eq!(result.state, RunState::Failed);
    assert_eq!(result.exit_code, Some(7));
    assert_eq!(selections.load(Ordering::SeqCst), 1);
}

#[test]
fn vm_mismatched_continuation_is_rejected_before_storage_or_execution() {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let selections = Arc::new(AtomicUsize::new(0));
    let visor = runtime(&stage, &selections, Some(VmSettings::default()));
    let error = SessionService::prepare_managed(
        &visor,
        RunSpec::process("vm-session", "test", "/bin/true"),
        RunConfig::default(),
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
    let mut unrelated = RunConfig::default();
    unrelated.run.executor = RunExecutorKind::Vm;
    unrelated.vm.cpus = 1;
    unrelated.vm.library_dir = Some(root.path().join("invalid-caller-library"));
    unrelated.gateway.mode = pvisor::GatewayMode::Capture;
    let mut spec = RunSpec::process("vm-session", "test", "/bin/true");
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
