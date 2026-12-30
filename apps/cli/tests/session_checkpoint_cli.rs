use std::path::Path;
use std::process::{Command, Output};

fn invoke(args: &[&str], stage: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pvisor"));
    if let Some(stage) = stage {
        let offset = if args[0] == "checkpoint" { 2 } else { 1 };
        command
            .args(&args[..offset])
            .arg(stage)
            .args(&args[offset..]);
    } else {
        command.args(args);
    }
    command.env("PATH", "").output().unwrap()
}
fn fixture(root: &Path) -> pvisor::ExecutionRecord {
    let stage = root.join("stage");
    let target = root.join("target");
    std::fs::create_dir_all(stage.join("upper")).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let journal = stage.join("preimages");
    let core = pvisor_overlay_core::OverlayCore::new_with_exclusions_and_preimages(
        vec![target.clone()],
        stage.join("upper"),
        None,
        vec![],
        Some(journal.clone()),
    )
    .unwrap();
    core.observe_read(Path::new("file")).unwrap();
    std::fs::write(stage.join("upper/file"), b"staged").unwrap();
    drop(core);
    pvisor_overlay_core::stage::seal(&stage.join("upper"), &journal).unwrap();
    let record: pvisor::ExecutionRecord = serde_json::from_value(serde_json::json!({
        "schema_version":1,"run_id":"session-test","session_id":"session-test","agent":"sh",
        "pid":0,"command":["/bin/sh"],"state":"completed", "started_at_unix_ms":1,
        "finished_at_unix_ms":2,"storage":stage,"network":{},"gateway_listen":null,
        "overlay":{"id":"session-test","generation":7,"target":target,
            "upper":{"upper_dir":stage.join("upper"),"work_dir":stage.join("work")},
            "merged_dir":stage.join("merged"),"stage_dir":stage,"auto_apply":false,"state":"staged"}
    }))
    .unwrap();
    record.write().unwrap();
    record
}
#[test]
fn docker_commands_never_reinterpret_an_existing_session_as_their_target() {
    let root = tempfile::tempdir().unwrap();
    let stage = fixture(root.path()).stage_dir();
    let before = std::fs::read(stage.join("run.json")).unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("PVISOR_DOCKER_HOME", root.path().join("containers"))
            .env("PVISOR_IMAGE_STORE", root.path().join("images"))
            .env("PVISOR_RUN_HOME", root.path().join("runs"))
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        &["kill", "stage"][..],
        &["container", "kill", "stage"],
        &["kill", "--json", "stage"],
        &["kill", "--", "stage"],
        &["container", "inspect", "--", "stage"],
        &["inspect", "--type", "container", "--", "stage"],
    ] {
        let result = cli(args);
        assert_eq!(result.status.code(), Some(1), "{args:?}: {result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("No such container: stage"),
            "{args:?}: {result:?}"
        );
    }
    for args in [
        &["inspect", "stage"][..],
        &["inspect", "stage", "--", "touch", "marker"],
        &["image", "inspect", "--", "stage"],
        &["inspect", "--", "--files", "stage"],
    ] {
        let result = cli(args);
        assert_eq!(result.status.code(), Some(1), "{args:?}: {result:?}");
        assert_eq!(result.stdout, b"[]\n", "{args:?}: {result:?}");
        assert!(!root.path().join("marker").exists());
    }
    assert_eq!(std::fs::read(stage.join("run.json")).unwrap(), before);
    let result = parsed(cli(&["kill", "--session", "stage", "--json"]));
    assert_eq!(result["session_id"], "session-test");
    assert_eq!(result["already_stopped"], true);
}

#[test]
fn registered_container_uses_only_confirmed_execution_state() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let id = format!("run-{}", uuid::Uuid::new_v4());
    let mut record = fixture(&root);
    record.session_id = id.clone();
    record.owner_session_id = id.clone();
    record.schema_version = 3;
    record.completion_protocol = Some(2);
    record.execution_id = Some("execution-test".into());
    record.executor = Some(pvisor_core::ExecutorIdentity {
        name: "test".into(),
        kind: pvisor_core::ExecutorKind::Process,
        isolation: pvisor_core::IsolationKind::RootlessProcess,
    });
    record.write().unwrap();
    let home = root.join("runs");
    record.register_discovery(&home).unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(&root)
            .env("HOME", &root)
            .env("PVISOR_DOCKER_HOME", root.join("docker"))
            .env("PVISOR_IMAGE_STORE", root.join("images"))
            .env("PVISOR_RUN_HOME", &home)
            .args(args)
            .output()
            .unwrap()
    };
    assert!(cli(&["ps", "-aq"]).stdout.is_empty());
    assert!(!cli(&["container", "inspect", &id]).status.success());
    let dir = home.join(".pvisor/containers");
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    pvisor::write_private_json(
        &dir.join(format!("{id}.json")),
        &serde_json::json!({"name":"coding","id":id,"root":record.stage_dir()}),
    )
    .unwrap();
    let row = &parsed(cli(&["inspect", "coding"]))[0];
    assert_eq!(row["Id"], id);
    assert_eq!(row["State"]["Status"], "unknown");
    assert!(row["State"]["ExitCode"].is_null());
    assert_eq!(parsed(cli(&["container", "inspect", &id[..12]]))[0], *row);
    let status = parsed(cli(&["status", "coding", "--lifecycle", "--json"]));
    assert_eq!(status["run"]["run_id"], id);
    assert_eq!(status["state"], "unknown");
    let list = parsed(cli(&["checkpoint", "list", "coding", "--json"]));
    assert_eq!(list["session_id"], id);
    assert!(list["checkpoints"].as_array().unwrap().is_empty());
    for args in [
        &["suspend", "coding"][..],
        &["resume", "coding"],
        &["checkpoint", "create", "coding", "--kind", "execution"],
        &["fork", "coding", "--state", "execution"],
    ] {
        let output = cli(args);
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("CAPABILITY_UNSUPPORTED") && error.contains(&id),
            "{error}"
        );
    }
    for args in [
        ["suspend", "coding", "--vm-pause"],
        ["suspend", "coding", "--vm-offload"],
        ["resume", "coding", "--vm-load"],
    ] {
        let output = cli(&args);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("no valid recorded owner"),
            "{output:?}"
        );
    }
    assert!(!cli(&["checkpoint", "create", "coding"]).status.success());
    assert!(!record.stage_dir().join("checkpoints").exists());
    assert!(cli(&["ps", "-q"]).stdout.is_empty());
    let listed = cli(&[
        "container",
        "ls",
        "-a",
        "--filter",
        "ancestor=@host",
        "--format",
        "{{.Names}} {{.Image}}",
    ]);
    assert!(listed.status.success(), "{listed:?}");
    assert_eq!(listed.stdout, b"coding @host\n");
    for args in [
        &["kill", "coding"][..],
        &["stop", "coding"],
        &["logs", "coding"],
        &["wait", "coding"],
        &["rm", "-f", "coding"],
        &["exec", "coding", "true"],
    ] {
        assert!(!cli(args).status.success(), "{args:?}");
    }
    assert!(record.stage_dir().join("upper/file").is_file());
}

#[test]
fn status_review_unknown_is_structured_and_preserves_stage_and_apply_fence() {
    let root = tempfile::tempdir().unwrap();
    let mut record = fixture(root.path());
    record.schema_version = 3;
    record.completion_protocol = Some(2);
    record.execution_id = Some("interrupted-execution".into());
    record.write().unwrap();
    let stage = record.stage_dir();
    let bytes = std::fs::read(stage.join("upper/file")).unwrap();
    for args in [
        vec!["status", "--review", "--json"],
        vec!["review", "--json"],
    ] {
        let output = invoke(&args, Some(&stage));
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["state"], "unknown");
        assert_eq!(value["code"], "COMPLETION_UNCOMMITTED");
        assert_eq!(value["stage_retained"], true);
        assert_eq!(value["workspace_mutation_allowed"], false);
        assert_eq!(value["recovery"]["command"], "status");
        assert!(value.get("safety").is_none());
    }
    let text = invoke(&["status", "--review"], Some(&stage));
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("outcome: UNKNOWN"));
    assert!(text.contains("pvisor status"));
    let status = invoke(&["status", "--json"], Some(&stage));
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert_eq!(
        pvisor::ExecutionRecord::read(&stage).unwrap().state,
        pvisor::ExecutionRecordState::Unknown
    );
    let apply = invoke(&["apply", "--all"], Some(&stage));
    assert!(!apply.status.success());
    assert_eq!(std::fs::read(stage.join("upper/file")).unwrap(), bytes);
    assert!(!root.path().join("target/file").exists());
    assert!(!stage.join("completion.json").exists());
}

#[cfg(target_os = "linux")]
fn managed_fixture(root: &Path) -> pvisor::ExecutionRecord {
    let stage = root.join("stage");
    let target = root.join("target");
    std::fs::create_dir_all(&target).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let listen = listener.local_addr().unwrap().to_string();
    drop(listener);
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args([
            "spawn",
            "--filesystem",
            "host",
            "--overlaynet-deny-all",
            "--overlaynet-listen",
        ])
        .arg(&listen)
        .args(["--gateway-mode", "off", "--stdio", "capture", "--stage"])
        .arg(&stage)
        .args(["--", "/bin/sh", "-c", "printf staged > file"])
        .current_dir(&target)
        .env("PVISOR_RUN_HOME", root.join("runs"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stage.join("workspace-launch-policy.json").is_file());
    assert_eq!(std::fs::read(stage.join("upper/file")).unwrap(), b"staged");
    assert!(!target.join("file").exists());
    pvisor::ExecutionRecord::read(&stage).unwrap()
}

fn filesystem_snapshot(
    root: &Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    fn visit(
        root: &Path,
        path: &Path,
        snapshot: &mut std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>,
    ) {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let is_dir = entry.file_type().unwrap().is_dir();
            snapshot.insert(
                path.strip_prefix(root).unwrap().to_path_buf(),
                if is_dir {
                    None
                } else {
                    Some(std::fs::read(&path).unwrap())
                },
            );
            if is_dir {
                visit(root, &path, snapshot);
            }
        }
    }
    let mut snapshot = std::collections::BTreeMap::new();
    visit(root, root, &mut snapshot);
    snapshot
}

#[test]
#[cfg(target_os = "linux")]
fn inspect_launch_errors_clean_owned_mount_roots_and_preserve_the_proposal() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let record = managed_fixture(root.path());
    let stage = record.stage_dir();
    let target = root.path().join("target");
    let inspect = stage.join("inspect");
    std::fs::create_dir(&inspect).unwrap();
    let shared = inspect.join("retain-shared-entry");
    std::fs::write(&shared, b"not an invocation root").unwrap();
    let nonexecutable = root.path().join("nonexecutable");
    std::fs::write(&nonexecutable, b"#!/bin/sh\nexit 99\n").unwrap();
    std::fs::set_permissions(&nonexecutable, std::fs::Permissions::from_mode(0o600)).unwrap();
    let before_target = filesystem_snapshot(&target);
    let before_upper = filesystem_snapshot(&stage.join("upper"));
    let before_record = std::fs::read(stage.join("run.json")).unwrap();
    let before_receipt = std::fs::read(stage.join("completion.json")).unwrap();

    for (program, errno) in [(root.path().join("missing"), 2), (nonexecutable, 13)] {
        let output = invoke(
            &["inspect", "--files", "--", program.to_str().unwrap()],
            Some(&stage),
        );
        assert_eq!(output.status.code(), Some(1));
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("execute inspect command"), "{error}");
        assert!(error.contains(&format!("os error {errno}")), "{error}");
        assert_eq!(filesystem_snapshot(&target), before_target);
        assert_eq!(filesystem_snapshot(&stage.join("upper")), before_upper);
        assert_eq!(
            std::fs::read(stage.join("run.json")).unwrap(),
            before_record
        );
        assert_eq!(
            std::fs::read(stage.join("completion.json")).unwrap(),
            before_receipt
        );
        assert_eq!(std::fs::read(&shared).unwrap(), b"not an invocation root");
        assert_eq!(std::fs::read_dir(&inspect).unwrap().count(), 1);
        #[cfg(target_os = "linux")]
        assert!(
            !std::fs::read_to_string("/proc/self/mountinfo")
                .unwrap()
                .contains(inspect.to_str().unwrap())
        );
    }
    let output = invoke(
        &[
            "inspect",
            "--files",
            "--",
            "/bin/sh",
            "-c",
            "test \"$(/bin/cat file)\" = staged",
        ],
        Some(&stage),
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(std::fs::read_dir(&inspect).unwrap().count(), 1);
    assert_eq!(filesystem_snapshot(&target), before_target);
    assert_eq!(filesystem_snapshot(&stage.join("upper")), before_upper);
}

fn parsed(output: Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn session_commands_are_builtins_and_mutations_need_explicit_selection() {
    let output = invoke(&["--help"], None);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    for name in ["review", "checkpoint", "suspend", "resume"] {
        assert!(text.contains(&format!("  {name} ")), "{text}");
        assert!(invoke(&[name, "--help"], None).status.success());
    }
    for args in [
        &["apply"][..],
        &["drop"],
        &["kill"],
        &["fork"],
        &["checkpoint", "create"],
    ] {
        assert_eq!(invoke(args, None).status.code(), Some(2));
    }
    assert_eq!(
        invoke(&["fork", "source", "--state", "nonsense"], None)
            .status
            .code(),
        Some(2)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn workspace_checkpoint_and_fork_keep_the_registered_parent_identity() {
    use std::os::unix::fs::DirBuilderExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let record = managed_fixture(&root);
    let home = root.join("runs");
    let dir = home.join(".pvisor/containers");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    pvisor::write_private_json(
        &dir.join(format!("{}.json", record.session_id)),
        &serde_json::json!({"name":"coding","id":record.session_id,"root":record.stage_dir()}),
    )
    .unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(root.join("target"))
            .env("HOME", &root)
            .env("PVISOR_RUN_HOME", &home)
            .env("PVISOR_DOCKER_HOME", root.join("docker"))
            .env("PVISOR_IMAGE_STORE", root.join("images"))
            .args(args)
            .output()
            .unwrap()
    };
    let saved = parsed(cli(&["checkpoint", "create", "coding", "--json"]));
    assert_eq!(saved["session_id"], record.session_id);
    assert_eq!(saved["kind"], "workspace");
    let id = saved["checkpoint_id"].as_str().unwrap();
    let conflict = cli(&["fork", "coding", "--name", "coding", "--stage", "../child"]);
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("container name already in use"));
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("pvisor ps -a --no-trunc"));
    assert!(!root.join("child").exists());
    let branch = cli(&[
        "fork",
        "coding",
        "--name",
        "branch",
        "--checkpoint",
        id,
        "--stage",
        "../child",
        "--",
        "/bin/true",
    ]);
    assert!(branch.status.success(), "{branch:?}");
    let child = pvisor::ExecutionRecord::read(&root.join("child")).unwrap();
    assert_ne!(child.session_id, record.session_id);
    assert_eq!(child.lineage.unwrap().parent_session_id, record.session_id);
    let listed = cli(&["ps", "-a", "--no-trunc", "--format", "{{.ID}} {{.Names}}"]);
    assert!(listed.status.success(), "{listed:?}");
    let rows = String::from_utf8(listed.stdout).unwrap();
    for (name, id) in [
        ("coding", &record.session_id),
        ("branch", &child.session_id),
    ] {
        assert!(
            rows.lines().any(|line| line == format!("{id} {name}")),
            "{rows}"
        );
        assert_eq!(parsed(cli(&["inspect", name]))[0]["Id"], *id);
        assert_eq!(
            parsed(cli(&["review", name, "--json"]))["run"]["run_id"],
            *id
        );
    }
    let shown = parsed(cli(&["checkpoint", "show", "coding", id, "--json"]));
    assert_eq!(shown["branch_references"], 1);
}

#[test]
fn workspace_management_retry_and_deletion_are_session_scoped() {
    let temp = tempfile::tempdir().unwrap();
    let record = fixture(temp.path());
    let stage = record.stage_dir();
    let create = || {
        parsed(invoke(
            &[
                "checkpoint",
                "create",
                "--request-id",
                "my-request",
                "--json",
            ],
            Some(&stage),
        ))
    };
    let first = create();
    assert_eq!(first["reused"], false);
    assert_eq!(first["checkpoint"]["kind"], "workspace");
    assert_eq!(first["checkpoint"]["workspace_generation"], 7);
    let second = create();
    assert_eq!(second["reused"], true);
    assert_eq!(second["checkpoint_id"], first["checkpoint_id"]);
    let list = parsed(invoke(&["checkpoint", "list", "--json"], Some(&stage)));
    assert_eq!(list["checkpoints"].as_array().unwrap().len(), 1);
    let id = first["checkpoint_id"].as_str().unwrap();
    let shown = parsed(invoke(&["checkpoint", "show", "--json", id], Some(&stage)));
    assert_eq!(shown["branch_references"], 0);
    let deleted = parsed(invoke(
        &["checkpoint", "delete", "--json", id],
        Some(&stage),
    ));
    assert_eq!(deleted["deleted"], true);
    let retry = invoke(
        &[
            "checkpoint",
            "create",
            "--request-id",
            "my-request",
            "--json",
        ],
        Some(&stage),
    );
    assert_eq!(retry.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&retry.stderr).contains("already committed"));
    let gc = parsed(invoke(&["checkpoint", "gc", "--json"], Some(&stage)));
    assert_eq!(gc["scope"], "session_workspace_transactions");
}

#[test]
fn unsupported_execution_operations_cannot_change_the_session_or_capture_files() {
    let temp = tempfile::tempdir().unwrap();
    let record = fixture(temp.path());
    let stage = record.stage_dir();
    let original = std::fs::read(stage.join("run.json")).unwrap();
    for args in [
        &["suspend"][..],
        &["resume"],
        &["checkpoint", "create", "--kind", "execution"],
        &["fork", "--state", "execution"],
    ] {
        let output = invoke(args, Some(&stage));
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("CAPABILITY_UNSUPPORTED"));
        assert_eq!(std::fs::read(stage.join("run.json")).unwrap(), original);
        assert!(!stage.join("checkpoints").exists());
    }
    let status = parsed(invoke(&["status", "--json"], Some(&stage)));
    assert_eq!(status["checkpoint_capability"]["execution"], false);
    assert_eq!(status["workspace_generation"], 7);
    assert!(
        parsed(invoke(&["kill", "--session", "--json"], Some(&stage)))["already_stopped"]
            .as_bool()
            .unwrap()
    );
}

#[test]
fn legacy_workspace_fork_rejects_missing_policy_without_mutation() {
    let temp = tempfile::tempdir().unwrap();
    let record = fixture(temp.path());
    let stage = record.stage_dir();
    let child = temp.path().join("child");
    // Admission creates the lease file even when launch policy validation rejects the fork.
    let (_, lease) = record.lock_current().unwrap();
    drop(lease);
    let original = filesystem_snapshot(temp.path());
    let fork = |checkpoint: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pvisor"));
        command.arg("fork");
        if let Some(id) = checkpoint {
            command.args(["--checkpoint", id]);
        }
        command
            .arg("--stage")
            .arg(&child)
            .arg(&stage)
            .args(["--", "/bin/sh", "-c", "printf child > file"])
            .env("PVISOR_RUN_HOME", temp.path().join("runs"))
            .output()
            .unwrap()
    };
    let assert_rejected = |output: Output| {
        assert_eq!(output.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("requires persisted runtime-resolved launch policy"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!child.exists());
    };
    assert_rejected(fork(None));
    assert_eq!(filesystem_snapshot(temp.path()), original);
    assert!(!stage.join("checkpoints").exists());

    let checkpoint = parsed(invoke(&["checkpoint", "create", "--json"], Some(&stage)));
    let id = checkpoint["checkpoint_id"].as_str().unwrap();
    let original = filesystem_snapshot(temp.path());
    assert_rejected(fork(Some(id)));
    assert_eq!(filesystem_snapshot(temp.path()), original);
    let show = parsed(invoke(&["checkpoint", "show", "--json", id], Some(&stage)));
    assert_eq!(show["branch_references"], 0);
}

#[test]
#[cfg(target_os = "linux")]
fn workspace_ask_fork_rejection_is_inert_and_retryable() {
    for location in ["inherited", "recorded", "checkpoint"] {
        let temp = tempfile::tempdir().unwrap();
        let mut record = managed_fixture(temp.path());
        let stage = record.stage_dir();
        let ask = pvisor_core::FileAccessPolicy::layered(
            [(
                pvisor_core::PolicyScope::User,
                &pvisor_core::FileAccessPolicy::new_with_ask(vec![], vec!["secret".into()], vec![])
                    .unwrap(),
            )],
            &Default::default(),
        );
        let checkpoint = if location == "checkpoint" {
            let checkpoint = parsed(invoke(&["checkpoint", "create", "--json"], Some(&stage)));
            let id = checkpoint["checkpoint_id"].as_str().unwrap().to_owned();
            let manifest = stage.join("checkpoints").join(&id).join("checkpoint.json");
            let mut value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
            value["access_policy"] = serde_json::to_value(&ask).unwrap();
            std::fs::write(manifest, serde_json::to_vec(&value).unwrap()).unwrap();
            Some(id)
        } else {
            if location == "inherited" {
                let path = stage.join("workspace-launch-policy.json");
                let mut value: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                value["policies"]["session"]["filesystem"] = serde_json::to_value(&ask).unwrap();
                std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
            } else {
                record.overlay.as_mut().unwrap().access_policy = ask;
                record.write().unwrap();
            }
            None
        };
        let (_, lease) = record.lock_current().unwrap();
        drop(lease);
        // Admission lock files are not checkpoint/stage mutations.
        std::fs::write(stage.join("session.lock"), []).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            stage.join("session.lock"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let original = filesystem_snapshot(temp.path());
        let child = temp.path().join("child");
        for _ in 0..2 {
            let mut command = Command::new(env!("CARGO_BIN_EXE_pvisor"));
            command.arg("fork");
            if let Some(id) = &checkpoint {
                command.args(["--checkpoint", id]);
            }
            let output = command
                .arg("--stage")
                .arg(&child)
                .arg(&stage)
                .output()
                .unwrap();
            assert!(!output.status.success());
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains("ask file policies"), "{location}: {error}");
            assert!(!child.exists());
            let after = filesystem_snapshot(temp.path());
            assert_eq!(
                after.keys().collect::<Vec<_>>(),
                original.keys().collect::<Vec<_>>()
            );
            for (path, before) in &original {
                assert!(
                    after.get(path) == Some(before),
                    "{location}: changed {}",
                    path.display()
                );
            }
        }
        if let Some(id) = checkpoint {
            let show = parsed(invoke(&["checkpoint", "show", "--json", &id], Some(&stage)));
            assert_eq!(show["branch_references"], 0);
        } else {
            assert!(!stage.join("checkpoints").exists());
        }
    }
}

#[test]
#[cfg(target_os = "linux")]
fn workspace_fork_copies_files_and_preimages_and_retains_source_checkpoint() {
    let temp = tempfile::tempdir().unwrap();
    let record = managed_fixture(temp.path());
    let stage = record.stage_dir();
    let checkpoint = parsed(invoke(&["checkpoint", "create", "--json"], Some(&stage)));
    let id = checkpoint["checkpoint_id"].as_str().unwrap();
    let child = temp.path().join("child");
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["fork", "--checkpoint", id, "--stage"])
        .arg(&child)
        .arg(&stage)
        .args(["--", "/bin/sh", "-c", "printf child > file"])
        .env("PVISOR_RUN_HOME", temp.path().join("runs"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let child_record = pvisor::ExecutionRecord::read(&child).unwrap();
    let child_listen: std::net::SocketAddr = child_record
        .overlaynet_listen
        .as_deref()
        .expect("fork retains the parent's OverlayNet proxy")
        .parse()
        .unwrap();
    assert!(child_listen.ip().is_loopback());
    assert_ne!(child_listen.port(), 0);
    assert_ne!(child_record.session_id, record.session_id);
    assert_eq!(child_record.lineage.as_ref().unwrap().checkpoint_id, id);
    assert_eq!(std::fs::read(child.join("upper/file")).unwrap(), b"child");
    assert_eq!(std::fs::read(stage.join("upper/file")).unwrap(), b"staged");
    assert!(child.join("preimages").is_dir());
    assert!(child.join("source-checkpoint.json").is_file());
    let show = parsed(invoke(&["checkpoint", "show", "--json", id], Some(&stage)));
    assert_eq!(show["branch_references"], 1);
    let delete = invoke(&["checkpoint", "delete", id], Some(&stage));
    assert_eq!(delete.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&delete.stderr).contains("CHECKPOINT_REFERENCED"));
    assert!(invoke(&["drop"], Some(&child)).status.success());
    assert!(child.join("source-checkpoint.json").is_file());
    assert!(stage.join("checkpoints").join(id).exists());
}
