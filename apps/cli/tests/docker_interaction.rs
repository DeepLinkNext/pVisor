//! Unix Docker-style CLI queries, using private stores and no guest execution.
#![cfg(unix)]

use serde_json::{Value, json};
use std::os::unix::fs::DirBuilderExt;
use std::{fs, path::Path, process::Command};

fn invoke(root: &Path, args: &[&str], code: i32) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .current_dir(root)
        .env("HOME", root)
        .env("PVISOR_DOCKER_HOME", root.join("store"))
        .env("PVISOR_RUN_HOME", root.join("runs"))
        .env_remove("PVISOR_IMAGE_STORE")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
    if code == 0 {
        String::from_utf8(output.stdout).unwrap()
    } else {
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        String::from_utf8(output.stderr).unwrap()
    }
}

#[test]
fn version_is_local_and_does_not_claim_a_docker_engine() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let version = env!("CARGO_PKG_VERSION");
    for flag in ["-v", "--version"] {
        assert_eq!(invoke(root, &[flag], 0), format!("pvisor {version}\n"));
    }
    let text = invoke(root, &["version"], 0);
    let output = invoke(root, &["version", "--format", "json"], 0);
    let report: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(report["Client"]["Version"], version);
    assert_eq!(report.get("Server"), Some(&Value::Null));
    let template = "{{.Client.Version}} {{.Client.Os}}/{{.Client.Arch}}";
    let fields = invoke(root, &["version", "-f", template], 0);
    let platform = fields.trim().strip_prefix(&format!("{version} ")).unwrap();
    assert!(text.contains(version) && text.contains(platform) && !text.contains("Server:"));
    assert!(
        invoke(root, &["version", "-f", "{{.Server.Version}}"], 1).contains("unknown format field")
    );
    assert!(fs::read_dir(root).unwrap().next().is_none());
}

#[test]
fn docker_errors_point_to_the_selected_command_without_opening_stores() {
    let temp = tempfile::tempdir().unwrap();
    for (input, code, message, command) in [
        ("ps --invalid=value", 125, "unknown flag: --invalid", "ps"),
        (
            "compose -f missing.yml ps --bad",
            125,
            "unknown flag: --bad",
            "compose ps",
        ),
        (
            "compose --project-name=up -f ps logs --bad",
            125,
            "unknown flag: --bad",
            "compose logs",
        ),
        (
            "image ls -Z",
            125,
            "unknown shorthand flag: 'Z'",
            "image ls",
        ),
        (
            "container bad",
            2,
            "unknown command: pvisor container bad",
            "container",
        ),
        (
            "container export --all x",
            125,
            "unknown flag: --all",
            "container export",
        ),
        (
            "container run -h",
            125,
            "unknown shorthand flag: 'h'",
            "container run",
        ),
        (
            "run",
            125,
            "'pvisor run' requires at least 1 argument",
            "run",
        ),
        (
            "exec web",
            2,
            "'pvisor exec' requires at least 2 arguments",
            "exec",
        ),
        ("logs a b", 2, "'pvisor logs' requires 1 argument", "logs"),
        ("ps extra", 2, "'pvisor ps' accepts no arguments", "ps"),
        (
            "images one two",
            2,
            "'pvisor images' accepts at most 1 argument",
            "images",
        ),
        ("cp one", 2, "'pvisor cp' requires 2 arguments", "cp"),
        (
            "container stop",
            2,
            "'pvisor container stop' requires at least 1 argument",
            "container stop",
        ),
    ] {
        let args = input.split_whitespace().collect::<Vec<_>>();
        let error = invoke(temp.path(), &args, code);
        assert!(error.contains(message), "{error}");
        assert!(
            error.contains(&format!("Run 'pvisor {command} --help'")),
            "{error}"
        );
    }
    assert!(fs::read_dir(temp.path()).unwrap().next().is_none());
}

#[test]
fn missing_export_source_does_not_publish_a_tar_at_either_entry_point() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let short = invoke(root, &["export", "-o", "out.tar", "missing"], 1);
    let grouped = invoke(
        root,
        &["container", "export", "-o", "out.tar", "missing"],
        1,
    );
    assert_eq!(short, grouped);
    assert!(short.contains("No such container: missing"));
    assert!(!root.join("out.tar").exists());
}

#[test]
fn info_reports_a_local_inventory_without_a_daemon_or_workload() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let info = invoke(root, &["info", "--format", "json"], 0);
    assert_eq!(
        info,
        invoke(root, &["system", "info", "-f", "{{json .}}"], 0)
    );
    let data: Value = serde_json::from_str(&info).unwrap();
    assert_eq!(data["ClientInfo"]["Version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(data["Architecture"], std::env::consts::ARCH);
    for key in [
        "Images",
        "Containers",
        "ContainersRunning",
        "ContainersPaused",
        "ContainersStopped",
    ] {
        assert_eq!(data[key], 0);
    }
    assert_eq!(
        invoke(root, &["info", "-f", "{{.Containers}} {{.Images}}"], 0),
        "0 0\n"
    );
    assert_eq!(
        invoke(root, &["info"], 0),
        invoke(root, &["system", "info"], 0)
    );
    assert!(invoke(root, &["info", "-f", "{{.Bogus}}"], 1).contains("unknown format field"));
    assert!(fs::read_dir(root).unwrap().next().is_none());
    let store = root.join("store");
    fs::DirBuilder::new().mode(0o700).create(&store).unwrap();
    fs::write(store.join("images.json"), "invalid").unwrap();
    invoke(root, &["info"], 1);
    assert_eq!(fs::read_dir(store).unwrap().count(), 1);
}

#[test]
fn info_rejects_a_dangling_store_instead_of_reporting_an_empty_inventory() {
    let root = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("missing", root.path().join("store")).unwrap();
    let error = invoke(root.path(), &["system", "info"], 1);
    assert!(error.contains("owned private directory"), "{error}");
    assert!(!root.path().join("missing").exists());
}

#[test]
fn info_counts_image_ids_not_tags_and_grouped_export_uses_the_same_container() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let context = root.join("context");
    fs::create_dir(&context).unwrap();
    fs::write(context.join("file"), "hello").unwrap();
    fs::write(
        context.join("Dockerfile"),
        "FROM scratch\nCOPY file /file\nCMD [\"/file\"]\n",
    )
    .unwrap();
    invoke(
        root,
        &["build", "-t", "local:one", "-t", "local:two", "context"],
        0,
    );
    let store = pvisor::docker::Store::open(root.join("store")).unwrap();
    let request = serde_json::from_value(json!({
        "name":"test", "image":"local:one", "command":[], "entrypoint":null,
        "env":{}, "cwd":null, "user":null, "mounts":[], "ports":[], "cpus":1,
        "memory_mib":32, "auto_remove":false, "interactive":false, "tty":null, "network":false
    }))
    .unwrap();
    store.create(request).unwrap();
    let output = invoke(root, &["info", "--format", "json"], 0);
    assert_eq!(
        output,
        invoke(root, &["system", "info", "-f", "{{json .}}"], 0)
    );
    let info: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(info["ClientInfo"]["Version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(info["Images"], 1);
    assert_eq!(info["Containers"], 1);
    assert_eq!(info["ContainersRunning"], 0);
    assert_eq!(info["ContainersStopped"], 1);
    assert_eq!(
        invoke(root, &["info", "-f", "{{.Containers}} {{.Images}}"], 0),
        "1 1\n"
    );
    for args in [
        &["export", "-o", "short.tar", "test"][..],
        &["container", "export", "-o", "grouped.tar", "test"],
    ] {
        invoke(root, args, 0);
    }
    let archive = fs::read(root.join("short.tar")).unwrap();
    assert!(!archive.is_empty());
    assert_eq!(fs::read(root.join("grouped.tar")).unwrap(), archive);
    assert!(
        invoke(root, &["container", "export", "-o", "short.tar", "test"], 1)
            .contains("nothing was replaced")
    );
    assert_eq!(fs::read(root.join("short.tar")).unwrap(), archive);
    assert!(!root.join("runs").exists());
}
