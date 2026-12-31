//! Selector routing through the installed CLI, without starting a workload.
#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const FIRST: &str = "run-11111111-1111-4111-8111-111111111111";
const SECOND: &str = "run-22222222-2222-4222-8222-222222222222";

fn run(root: &Path, args: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .current_dir(root)
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("PVISOR_RUN_HOME", root.join("runs"))
        .env("PVISOR_DOCKER_HOME", root.join("docker"))
        .env("PVISOR_IMAGE_STORE", root.join("images"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("timed out: {args:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

fn status(root: &Path, selector: &str, expected: &str) -> Value {
    let output = run(root, &["status", selector, "--json"]);
    assert!(output.status.success(), "{selector}: {output:?}");
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["run"]["run_id"], expected);
    value
}

fn task(root: &Path, dir: &str, id: &str) {
    let stage = root.join(dir);
    fs::create_dir_all(stage.join("upper")).unwrap();
    let record: pvisor::ExecutionRecord = serde_json::from_value(json!({
        "schema_version":3, "completion_protocol":2, "run_id":id, "session_id":id,
        "execution_id":"execution-test", "agent":"label", "command":["true"],
        "executor":{"name":"test","kind":"process","isolation":"rootless_process"},
        "pid":0, "state":"running", "started_at_unix_ms":1, "storage":stage,
        "network":{}, "gateway_listen":null, "workspace":root,
        "overlay":{"id":id,"generation":0,"target":root,
            "upper":{"upper_dir":stage.join("upper"),"work_dir":stage.join("work")},
            "merged_dir":stage.join("merged"),"stage_dir":stage,"auto_apply":false,"state":"staged"}
    }))
    .unwrap();
    record.write().unwrap();
}

fn bind(root: &Path, id: &str) {
    let index = root.join("runs/.pvisor/containers");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&index)
        .unwrap();
    task(root, &format!("runs/{id}"), id);
    let binding = json!({"id":id, "name":"edit", "root":root.join("runs").join(id)});
    fs::write(index.join(format!("{id}.json")), binding.to_string()).unwrap();
}

#[test]
fn inspect_miss_and_unsupported_compose_network_have_actionable_diagnostics() {
    let root = tempfile::tempdir().unwrap();
    let output = run(root.path(), &["inspect", "gone"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("No such container or image: gone"));
    fs::write(
        root.path().join("compose.yaml"),
        "services:\n  web:\n    image: local\n    networks: [buildnet]\n",
    )
    .unwrap();
    let output = run(root.path(), &["compose", "config"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("project default network"),
        "{output:?}"
    );
    fs::write(
        root.path().join("compose.yaml"),
        "services:\n  web:\n    image: local\n    volumes: ['./src:/src:stage']\n",
    )
    .unwrap();
    let output = run(root.path(), &["compose", "config", "--services"]);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains(":stage") && error.contains("pvisor run"),
        "{output:?}"
    );
}

#[test]
fn every_stage_command_rejects_a_name_collision_before_opening_either_stage() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    task(&root, "edit", "local");
    bind(&root, FIRST);
    for args in [
        &["review", "edit"][..],
        &["apply", "edit", "--all"],
        &["drop", "edit"],
        &["status", "edit"],
        &["inspect", "--files", "edit", "--", "true"],
        &["export", "edit", "--all", "--output", "out"],
        &["checkpoint", "create", "edit"],
        &["fork", "edit"],
        &["suspend", "edit"],
        &["resume", "edit", "--vm-load"],
    ] {
        let output = run(&root, args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        for hint in ["ambiguous", "./edit", "full container ID", FIRST] {
            assert!(error.contains(hint), "{args:?}: {error}");
        }
    }
    for name in ["out", "docker", "images", "edit/session.lock"] {
        assert!(!root.join(name).exists(), "{name}");
    }
    status(&root, "./edit", "local");
    status(&root, FIRST, FIRST);
    let output = run(&root, &["review", "edit", "--mount", "/workspace"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--mount selects an image"));
}

#[test]
fn selected_stage_keeps_its_identity_when_it_indexes_a_newer_session() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    task(&root, "runs/first", FIRST);
    task(&root, "runs/second", SECOND);
    let first = root.join("runs/first");
    let second = root.join("runs/second");
    let mut newer = pvisor::ExecutionRecord::read(&second).unwrap();
    newer.started_at_unix_ms += 1;
    newer.write().unwrap();
    newer.register_discovery(&first).unwrap();

    status(&root, FIRST, FIRST);
    status(&root, "./runs/first", FIRST);
    status(&root, SECOND, SECOND);
    let saved = run(&root, &["checkpoint", "list", FIRST, "--json"]);
    assert!(saved.status.success(), "{saved:?}");
    let list: Value = serde_json::from_slice(&saved.stdout).unwrap();
    assert_eq!(list["session_id"], FIRST);
    let preview = run(&root, &["apply", FIRST, "--dry-run", "--all", "--json"]);
    let value: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(value["source"]["stage"], json!(first), "{preview:?}");
}

#[test]
fn project_capture_directory_is_not_a_task_discovery_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let legacy = ".pvisor/capture";
    task(&root, legacy, FIRST);
    for selector in [FIRST, "last", "."] {
        let output = run(&root, &["status", selector, "--json"]);
        assert!(!output.status.success(), "{selector}: {output:?}");
    }

    let explicit = run(&root, &["status", FIRST, "--store", legacy, "--json"]);
    assert!(explicit.status.success(), "{explicit:?}");
    let value: Value = serde_json::from_slice(&explicit.stdout).unwrap();
    assert_eq!(value["run"]["stage"], json!(root.join(legacy)));

    task(&root, "runs/current", FIRST);
    for selector in [FIRST, "last", "."] {
        let value = status(&root, selector, FIRST);
        assert_eq!(value["run"]["stage"], json!(root.join("runs/current")));
    }
    let ambiguous = run(&root, &["status", FIRST, "--store", legacy, "--json"]);
    assert!(!ambiguous.status.success(), "{ambiguous:?}");
    assert!(
        String::from_utf8_lossy(&ambiguous.stderr).contains("ambiguous existing Session selector")
    );
}

#[test]
fn duplicate_discovered_ids_require_an_explicit_stage() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    task(&root, "runs/one", FIRST);
    task(&root, "runs/two", FIRST);
    for args in [
        &["status", FIRST][..],
        &["kill", FIRST],
        &["exec", FIRST, "true"],
        &["review", FIRST],
    ] {
        let output = run(&root, args);
        assert!(!output.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("ambiguous existing Session selector"),
            "{args:?} {output:?}"
        );
    }
    for selector in ["./runs/one", "./runs/two"] {
        let value = status(&root, selector, FIRST);
        assert_eq!(
            value["run"]["stage"],
            json!(root.join(selector).canonicalize().unwrap())
        );
    }
}

#[test]
fn names_are_resolved_each_time_but_exact_task_ids_survive_name_reuse() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    bind(&root, FIRST);
    status(&root, "edit", FIRST);
    fs::remove_file(root.join(format!("runs/.pvisor/containers/{FIRST}.json"))).unwrap();
    bind(&root, SECOND);
    status(&root, "edit", SECOND);
    status(&root, FIRST, FIRST);
    status(&root, &SECOND[..12], SECOND);
    task(&root, "runs/native", "edit");
    for args in [
        &["status", "edit"][..],
        &["checkpoint", "list", "edit", "--json"],
        &["fork", "edit"],
        &["suspend", "edit", "--vm-pause"],
        &["resume", "edit", "--vm-load"],
        &["review", "edit"],
        &["apply", "edit", "--all"],
        &["drop", "edit"],
        &["inspect", "--files", "edit", "--", "true"],
        &["export", "edit", "--all", "--output", "out"],
    ] {
        let output = run(&root, args);
        assert!(!output.status.success(), "{args:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        for hint in ["ambiguous", "runs/native", "full container ID", SECOND] {
            assert!(error.contains(hint), "{args:?}: {error}");
        }
    }
    status(&root, "./runs/native", "edit");
    status(&root, SECOND, SECOND);
    task(&root, "runs/short", &SECOND[..12]);
    let output = run(&root, &["status", &SECOND[..12]]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("runs/short"));
}

#[test]
fn docker_control_names_never_resolve_to_local_paths_or_task_labels() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    task(&root, "edit", "local");
    task(&root, "runs/native", "edit");
    for args in [&["exec", "edit", "true"][..], &["kill", "edit"]] {
        let direct = run(&root, args);
        let grouped = run(&root, &[&["container"][..], args].concat());
        assert!(!direct.status.success());
        assert_eq!(direct.status, grouped.status);
        assert_eq!(direct.stderr, grouped.stderr);
        assert!(
            String::from_utf8_lossy(&direct.stderr).contains("No such container: edit"),
            "{direct:?}"
        );
    }
    assert!(!root.join("edit/session.lock").exists());
    assert!(!root.join("runs/native/session.lock").exists());
}

#[test]
fn a_foreground_id_requires_the_same_registered_stage() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    bind(&root, FIRST);
    status(&root, FIRST, FIRST);
    task(&root, "other", FIRST);
    let index = root.join(format!("runs/.pvisor/containers/{FIRST}.json"));
    let binding = json!({"id":FIRST, "name":"edit", "root":root.join("other")});
    fs::write(index, binding.to_string()).unwrap();
    let output = run(&root, &["status", FIRST]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("ambiguous"));
}

#[test]
fn last_is_reserved_for_new_image_containers() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let output = run(&root, &["run", "--name", "last", "fixture:local", "true"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("'last' is reserved"),
        "{output:?}"
    );
    fs::write(
        root.join("compose.yaml"),
        "services:\n  app:\n    image: fixture:local\n    container_name: last\n",
    )
    .unwrap();
    let output = run(&root, &["compose", "-p", "demo", "config"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("'last' is reserved"));
    assert_eq!(
        fs::read_dir(root.join("docker/instances")).unwrap().count(),
        0
    );
}

#[test]
fn checkpoint_lookup_tracks_name_reuse_but_rejects_a_rebound_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let selected = |source: &str| {
        let output = run(&root, &["checkpoint", "list", source, "--json"]);
        assert!(output.status.success(), "{source}: {output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["session_id"].clone()
    };
    let binding = |id: &str| root.join(format!("runs/.pvisor/containers/{id}.json"));
    bind(&root, FIRST);
    for source in ["edit", &FIRST[..12], FIRST, "last"] {
        assert_eq!(selected(source), FIRST);
    }
    fs::remove_file(binding(FIRST)).unwrap();
    bind(&root, SECOND);
    assert_eq!(selected("edit"), SECOND);
    assert_eq!(selected(FIRST), FIRST);
    assert_eq!(selected(&format!("runs/{FIRST}/run.json")), FIRST);

    let stale = json!({"id":SECOND,"name":"edit","root":root.join("runs").join(FIRST)});
    fs::write(binding(SECOND), stale.to_string()).unwrap();
    let output = run(&root, &["checkpoint", "create", "edit"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid staged container binding"));
    assert!(!root.join("docker").exists());
    assert!(!root.join("images").exists());
}

#[test]
fn paths_and_workspace_aliases_do_not_create_catalogs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    task(&root, "runs/local", "native");
    symlink("runs/local", root.join("alias")).unwrap();
    for selector in ["alias", "./alias", "alias/", "runs/local", "last", "native"] {
        status(&root, selector, "native");
    }
    assert!(!root.join("docker").exists());
    assert!(!root.join("images").exists());
    bind(&root, FIRST);
    symlink("alias", root.join(&FIRST[..12])).unwrap();
    let output = run(&root, &["status", &FIRST[..12]]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains(FIRST));
    status(&root, &format!("./{}", &FIRST[..12]), "native");
}

#[test]
fn an_unreadable_catalog_blocks_bare_paths_but_not_explicit_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    task(&root, "edit", "local");
    let instances = root.join("docker/instances");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&instances)
        .unwrap();
    status(&root, "edit", "local");
    let instance = instances.join("a".repeat(64));
    fs::create_dir(&instance).unwrap();
    fs::write(instance.join("session.json"), "corrupt").unwrap();
    let output = run(&root, &["status", "edit"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("./edit"));
    status(&root, "./edit", "local");
    assert!(!root.join("images").exists());
    assert_eq!(fs::read_dir(root.join("docker")).unwrap().count(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn image_collision_is_distinct_from_mount_selection_and_admission() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let id = "a".repeat(64);
    let dir = root.join("docker/instances").join(&id);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    let mounts = ["project", "notes"].map(|name| {
        json!({"source":root.join(name),"target":format!("/{name}"),"read_only":false,"staged":true})
    });
    let session = json!({
        "version":pvisor::session_execution::SESSION_SCHEMA_VERSION,
        "run_id":id,"root":dir,"active_execution":"","owner_epoch":"",
        "state":"created","kind":"container","profile":{
            "name":"edit","created_ms":1,"started_ms":0,"restart_count":0,
            "argv":["true"],"env":{},"cwd":"/","user":"",
            "image":{"reference":"fixture","id":"fixture","digest":"fixture","platform":"linux/amd64",
                "cache":{"location":root.join("images"),"handle":"fixture"},"env":{},"entrypoint":[],
                "cmd":["true"],"cwd":"/","user":"","stop_signal":15,"volumes":[],"created_ms":1},
            "config":{"name":"edit","image":"fixture","command":[],"env":{},"mounts":mounts,
                "ports":[],"cpus":1,"memory_mib":128,"auto_remove":false,"interactive":false,"network":false}
        }
    });
    let file = dir.join("session.json");
    fs::write(&file, session.to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let inspected = run(&root, &["inspect", "edit"]);
    assert!(inspected.status.success(), "{inspected:?}");
    let metadata: Value = serde_json::from_slice(&inspected.stdout).unwrap();
    let changes = &metadata[0]["Pvisor"]["Changes"];
    assert_eq!(changes["StageCount"], 2);
    assert_eq!(changes["State"], "unknown");
    let copy = run(&root, &["cp", "edit:/notes/result", "./result"]);
    let hint = String::from_utf8_lossy(&copy.stderr);
    assert!(
        !copy.status.success() && hint.contains("pvisor review edit --files --mount /notes"),
        "{hint}"
    );
    assert!(
        hint.contains("pvisor review edit --files --mount /project"),
        "{hint}"
    );
    assert!(!hint.contains("pvisor export") && !root.join("result").exists());
    let conflict = run(&root, &["run", "--name", "edit", "fixture"]);
    assert_eq!(conflict.status.code(), Some(125));
    assert!(
        String::from_utf8_lossy(&conflict.stderr).contains("already in use: edit (created)"),
        "{conflict:?}"
    );
    let error = run(&root, &["review", "edit"]);
    assert!(!error.status.success());
    let message = String::from_utf8_lossy(&error.stderr);
    assert!(
        message.contains("--mount '/project' --diff") && message.contains("/notes"),
        "{message}"
    );
    assert!(!message.contains(root.to_str().unwrap()));
    for (args, expected) in [
        (
            &["review", "edit", "--history", "--json"][..],
            "--mount '/project' --history --json",
        ),
        (&["review", "edit", "--files"], "--mount '/project' --files"),
        (&["status", "edit"], "status does not support --mount"),
        (
            &["export", "edit", "--path", "a", "-o", "out"],
            "export does not support --mount",
        ),
        (
            &["apply", "edit", "--path", "a", "--dry-run"],
            "original command",
        ),
    ] {
        let output = run(&root, args);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{output:?}"
        );
    }
    assert_eq!(
        changes["Mounts"],
        json!([
            {"Destination":"/project","State":"unknown"},
            {"Destination":"/notes","State":"unknown"}
        ])
    );
    for mount in changes["Mounts"].as_array().unwrap() {
        let target = mount["Destination"].as_str().unwrap();
        let review = run(&root, &["review", "edit", "--mount", target]);
        assert!(!review.status.success());
        assert!(
            String::from_utf8_lossy(&review.stderr).contains("no staged generation"),
            "{target}: {review:?}"
        );
    }
    for args in [
        &["checkpoint", "create", "edit"][..],
        &["fork", &id],
        &["suspend", "edit", "--vm-pause"],
        &["resume", &id[..12], "--vm-load"],
    ] {
        let output = run(&root, args);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("do not accept image containers"),
            "{args:?}: {output:?}"
        );
    }
    task(&root, "edit", "local");
    for (args, hint) in [
        (&["review", "edit"][..], "ambiguous stage selector"),
        (&["status", &id], "exactly one staged bind"),
        (&["drop", "edit", "--mount", "/proj"], "exactly name"),
        (
            &["review", "edit", "--mount", "/project"],
            "no staged generation",
        ),
    ] {
        let output = run(&root, args);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(hint),
            "{args:?}: {output:?}"
        );
    }
    task(&root, "runs/native", &id);
    let output = run(&root, &["status", &id]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unique container ID prefix"));
    status(&root, "./runs/native", &id);

    let mut historical = session;
    historical["profile"]["name"] = json!("last");
    historical["profile"]["config"]["name"] = json!("last");
    fs::write(dir.join("session.json"), historical.to_string()).unwrap();
    let output = run(&root, &["status", "last"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("ambiguous stage selector last"));
    let output = run(&root, &["review", "last", "--mount", "/notes"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("no staged generation"));
}
