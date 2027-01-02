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

#[rstest::rstest]
#[case::guest_port("-p", "invalid", "invalid guest port")]
#[case::host_port("-p", "99999:80", "invalid host port")]
#[case::bind("-v", "./missing:/other", "./missing")]
#[case::duplicate("-v", "/work", "duplicate mount destination")]
fn invalid_run_does_not_leave_anonymous_volumes(
    #[case] flag: &str,
    #[case] value: &str,
    #[case] reason: &str,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    invoke(root, &["volume", "create", "keep"], 0);
    let error = invoke(
        root,
        &[
            "run",
            "--rm",
            "-v",
            "/work",
            flag,
            value,
            "unused.invalid/test",
            "true",
        ],
        125,
    );
    assert!(error.contains(reason), "{error}");
    assert_eq!(invoke(root, &["volume", "ls", "-q"], 0), "keep\n");
    assert!(invoke(root, &["ps", "-aq"], 0).is_empty());
}

#[rstest::rstest]
#[case::zero("0", "expected a guest port 1–65535")]
#[case::overflow("65536", "expected a guest port 1–65535")]
#[case::udp_zero("0/udp", "expected a guest port 1–65535")]
#[case::protocol("80/sctp", "expected /tcp or /udp")]
#[case::repeated("80/tcp/tcp", "expected /tcp or /udp")]
#[case::host_mapping("1234:80", "expected a guest port 1–65535")]
#[case::signed("+80", "expected a guest port 1–65535")]
fn port_rejects_invalid_selectors_before_storage(#[case] port: &str, #[case] reason: &str) {
    let temp = tempfile::tempdir().unwrap();
    for args in [
        &["port", "web", port][..],
        &["container", "port", "web", port],
    ] {
        let error = invoke(temp.path(), args, 2);
        assert!(error.contains(reason), "{error}");
    }
    assert!(!temp.path().join("store").exists());
}

#[rstest::rstest]
#[case::default_tcp("80")]
#[case::tcp("80/tcp")]
#[case::udp("80/udp")]
fn port_accepts_supported_selectors_before_container_lookup(#[case] port: &str) {
    let temp = tempfile::tempdir().unwrap();
    let short = invoke(temp.path(), &["port", "web", port], 1);
    let grouped = invoke(temp.path(), &["container", "port", "web", port], 1);
    assert_eq!(short, grouped);
    assert!(short.contains("No such container: web"), "{short}");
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

#[rstest::rstest]
#[case::partial(&["bridge", "absent", "none"], &["bridge", "none"])]
#[case::all_missing(&["absent"], &[])]
fn network_inspect_keeps_successful_rows(#[case] selectors: &[&str], #[case] expected: &[&str]) {
    let temp = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .env("HOME", temp.path())
        .env("PVISOR_DOCKER_HOME", temp.path().join("store"))
        .env("PVISOR_RUN_HOME", temp.path().join("runs"))
        .env_remove("PVISOR_IMAGE_STORE")
        .args(["network", "inspect"])
        .args(selectors)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("absent"));
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    let names: Vec<_> = rows
        .iter()
        .map(|row| row["Name"].as_str().unwrap())
        .collect();
    assert_eq!(names, expected);
}

#[test]
fn compose_project_name_suggests_override_and_identifies_volume_scope() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("实验一");
    fs::create_dir(&project).unwrap();
    fs::write(
        project.join("compose.yaml"),
        "services: {api: {image: alpine}}",
    )
    .unwrap();
    let call = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(&project)
            .env_clear()
            .env("HOME", temp.path())
            .env("PVISOR_DOCKER_HOME", temp.path().join("store"))
            .arg("compose")
            .args(args)
            .output()
            .unwrap()
    };
    let invalid = call(&["config", "-q"]);
    let message = String::from_utf8_lossy(&invalid.stderr);
    assert!(!invalid.status.success());
    assert!(
        message.contains("实验一") && message.contains("-p"),
        "{message}"
    );
    let explicit = call(&["-p", "experiment", "down", "-v"]);
    assert!(
        explicit.status.success() && explicit.stderr.is_empty(),
        "{explicit:?}"
    );
    fs::write(
        project.join("compose.yaml"),
        "name: lab\nservices: {api: {image: alpine}}",
    )
    .unwrap();
    let implicit = call(&["down", "-v"]);
    assert!(implicit.status.success(), "{implicit:?}");
    assert!(String::from_utf8_lossy(&implicit.stderr).contains("project \"lab\""));
}

#[test]
fn build_check_shares_definition_and_ignore_precedence_without_opening_storage() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let context = root.join("src");
    fs::create_dir(&context).unwrap();
    fs::write(
        context.join("Containerfile"),
        "ARG BASE\nFROM $BASE AS compile\nRUN false\nFROM compile AS release\n",
    )
    .unwrap();
    fs::write(context.join(".dockerignore"), "!\n").unwrap();
    fs::write(context.join(".containerignore"), "target\n").unwrap();
    fs::write(
        root.join("compose.yaml"),
        "services: {api: {build: {context: src, args: {BASE: scratch}, target: release}}}",
    )
    .unwrap();
    let standalone = ["build", "--check", "--build-arg", "BASE=scratch", "src"];
    let compose = ["compose", "-p", "demo", "build", "--check"];
    assert!(invoke(root, &standalone, 0).contains("src/Containerfile"));
    assert_eq!(invoke(root, &compose, 0), "api: build check passed\n");
    assert!(
        invoke(
            root,
            &[
                "image",
                "build",
                "--check",
                "-q",
                "--build-arg",
                "BASE=scratch",
                "src"
            ],
            0
        )
        .is_empty()
    );
    let missing = invoke(root, &["build", "--check", "-f", "missing", "src"], 1);
    assert!(missing.contains("missing"), "{missing}");

    fs::write(context.join("Dockerfile"), "FROM scratch AS release\n").unwrap();
    for cmd in [&standalone[..], &compose[..]] {
        let error = invoke(root, cmd, 1);
        assert!(error.contains(".dockerignore"), "{error}");
    }
    fs::write(context.join("Dockerfile.dockerignore"), "ok\n").unwrap();
    assert!(invoke(root, &standalone, 0).contains("src/Dockerfile"));
    invoke(root, &compose, 0);
    fs::write(context.join("Dockerfile"), "FROM scratch\nCOPY missing\n").unwrap();
    for cmd in [&standalone[..], &compose[..]] {
        let error = invoke(root, cmd, 1);
        assert!(
            error.contains("Dockerfile") && error.contains("line 2") && error.contains("COPY"),
            "{error}"
        );
    }
    assert!(!root.join("store").exists());
    assert!(!root.join("runs").exists());
}

#[test]
fn compose_build_selection_and_arguments_are_scoped_to_the_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("project")).unwrap();
    fs::write(
        root.join("project/Dockerfile"),
        "ARG BASE\nFROM $BASE AS app\n",
    )
    .unwrap();
    fs::write(
        root.join("project/compose.yaml"),
        r#"
services:
  api:
    build: {args: {BASE: scratch}}
    depends_on: [cache]
  cache:
    image: redis:7
    depends_on: [seed]
  seed:
    image: local/seed:dev
    build: .
  unrelated:
    build: missing
"#,
    )
    .unwrap();
    let compose = |args: &[&str], code| {
        let mut cmd = vec!["compose", "-p", "ci", "-f", "project/compose.yaml"];
        cmd.extend_from_slice(args);
        invoke(root, &cmd, code)
    };
    assert_eq!(
        compose(&["config", "--images"], 0),
        "local/seed:dev\nredis:7\nci-api:latest\nci-unrelated:latest\n"
    );
    let before = compose(&["config"], 0);
    assert_eq!(
        compose(&["build", "--check", "api"], 0),
        "api: build check passed\n"
    );
    let error = compose(&["build", "--check", "--with-dependencies", "api"], 1);
    assert!(
        error.contains("service seed") && error.contains("FROM"),
        "{error}"
    );
    assert_eq!(
        compose(
            &[
                "build",
                "--check",
                "--with-dependencies",
                "--build-arg",
                "BASE=",
                "--build-arg",
                "BASE=scratch",
                "api",
                "api"
            ],
            0
        ),
        "seed: build check passed\napi: build check passed\n"
    );
    let empty = compose(&["build", "--check", "--build-arg", "BASE=", "api"], 1);
    assert!(
        empty.contains("service api") && empty.contains("FROM"),
        "{empty}"
    );
    assert_eq!(compose(&["config"], 0), before);
    assert!(!root.join("store").exists());
    assert!(!root.join("runs").exists());
}

#[test]
fn compose_variable_files_replace_dotenv_and_resolve_from_the_caller() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("project")).unwrap();
    fs::write(root.join("project/.env"), "QA_DOTENV=default\n").unwrap();
    fs::write(
        root.join("base.env"),
        "QA_REPO=demo\nQA_TAG=v1\nHOME=wrong\n",
    )
    .unwrap();
    fs::write(root.join("override.env"), "QA_TAG=${QA_REPO}-v2\n").unwrap();
    fs::write(root.join("project/compose.yaml"),
        "services: {api: {image: '${QA_REPO}:${QA_TAG}', environment: {SEEN: '${QA_DOTENV:-no}', USER_HOME: '$HOME'}}}").unwrap();
    let args = [
        "compose",
        "-f",
        "project/compose.yaml",
        "-p",
        "qa",
        "--env-file",
        "base.env",
        "--env-file",
        "override.env",
        "config",
    ];
    let text = invoke(root, &args, 0);
    let config: serde_yaml::Value = serde_yaml::from_str(&text).unwrap();
    let api = &config["services"]["api"];
    assert_eq!(api["image"].as_str(), Some("demo:demo-v2"));
    assert_eq!(api["environment"]["SEEN"].as_str(), Some("no"));
    assert_eq!(api["environment"]["USER_HOME"].as_str(), root.to_str());
    fs::remove_file(root.join("override.env")).unwrap();
    assert!(invoke(root, &args, 1).contains("override.env"));
    assert!(!root.join("store").exists());
}

#[test]
fn compose_lifecycle_option_errors_leave_the_store_unopened() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("compose.yaml"),
        "services: {web: {image: example.invalid/web}}",
    )
    .unwrap();
    for (args, code) in [
        (&["restart", "absent"][..], 1),
        (&["run", "--rm", "absent", "true"], 1),
        (&["run", "web", "true"], 2),
        (&["logs", "--tail", "bad"], 2),
        (&["up", "--foreground", "--wait"], 2),
        (&["up", "--foreground", "-d"], 2),
    ] {
        let mut cmd = vec!["compose", "-p", "test"];
        cmd.extend_from_slice(args);
        invoke(root, &cmd, code);
    }
    assert!(!root.join("store").exists());
    assert!(!root.join("runs").exists());
}

#[test]
fn orders_build_rejects_excluded_sources_then_recovers_without_a_store() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let api = root.join("api");
    fs::create_dir_all(api.join("src")).unwrap();
    fs::write(api.join("src/orders"), "fixture").unwrap();
    fs::write(
        api.join("Containerfile"),
        "FROM scratch AS assets\nCOPY src/orders /orders\nFROM scratch AS release\nCOPY --from=assets /orders /orders\n",
    ).unwrap();
    fs::write(
        root.join("compose.yaml"),
        r#"
services:
  api:
    build:
      context: ./api
      args: {PORT: 8000, DEBUG: false, VERSION: "2.00"}
      target: release
    environment: {INVENTORY_URL: "http://inventory:8001", READ_ONLY: true}
    labels: {release: 2}
    depends_on: [inventory]
  inventory: {image: inventory:dev}
"#,
    )
    .unwrap();
    let config = invoke(root, &["compose", "-p", "orders", "config"], 0);
    let resolved: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
    let service = &resolved["services"]["api"];
    assert_eq!(service["build"]["args"]["PORT"].as_str(), Some("8000"));
    assert_eq!(service["build"]["args"]["DEBUG"].as_str(), Some("false"));
    assert_eq!(service["build"]["args"]["VERSION"].as_str(), Some("2.00"));
    assert_eq!(service["environment"]["READ_ONLY"].as_str(), Some("true"));
    assert_eq!(service["labels"]["release"].as_str(), Some("2"));
    fs::write(root.join("resolved.yaml"), &config).unwrap();
    assert_eq!(
        invoke(
            root,
            &["compose", "-f", "resolved.yaml", "-p", "orders", "config"],
            0
        ),
        config
    );
    let build = ["build", "--check", "--target", "release", "api"];
    let compose = [
        "compose",
        "-p",
        "orders",
        "build",
        "--check",
        "--with-dependencies",
        "api",
    ];
    fs::write(api.join(".containerignore"), "src/*\n").unwrap();
    for args in [&build[..], &compose[..]] {
        let error = invoke(root, args, 1);
        assert!(
            error.contains("Containerfile")
                && error.contains("line 2")
                && error.contains("src/orders"),
            "{error}"
        );
    }
    fs::write(api.join(".containerignore"), "src/*\n!src/orders\n").unwrap();
    invoke(root, &build, 0);
    assert_eq!(invoke(root, &compose, 0), "api: build check passed\n");
    fs::rename(api.join("src/orders"), api.join("src/other")).unwrap();
    let error = invoke(root, &compose, 1);
    assert!(
        error.contains("service api") && error.contains("src/orders"),
        "{error}"
    );
    assert!(!root.join("store").exists());
    assert!(!root.join("runs").exists());
}

#[test]
fn stdin_dockerfile_uses_context_ignores_and_publishes_labels() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let context = root.join("src");
    fs::create_dir(&context).unwrap();
    fs::write(context.join("item"), "payload").unwrap();
    fs::write(context.join("Dockerfile"), "INVALID").unwrap();
    fs::write(context.join("Dockerfile.dockerignore"), "item\n").unwrap();
    let run = |args: &[&str]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(root)
            .env("HOME", root)
            .env("PVISOR_DOCKER_HOME", root.join("store"))
            .env("PVISOR_RUN_HOME", root.join("runs"))
            .env_remove("PVISOR_IMAGE_STORE")
            .args(["build", "-f", "-"])
            .args(args)
            .arg("src")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"FROM scratch\nCOPY item /file\nLABEL source=recipe\n")
            .unwrap();
        child.wait_with_output().unwrap()
    };
    fs::write(context.join(".dockerignore"), "item\n").unwrap();
    let error = run(&["--check"]);
    assert!(!error.status.success());
    let error = String::from_utf8_lossy(&error.stderr);
    assert!(
        error.contains("<stdin>") && error.contains("item"),
        "{error}"
    );
    fs::write(context.join(".dockerignore"), "").unwrap();
    assert!(run(&["--check"]).status.success());
    assert!(!root.join("store").exists());
    let built = run(&["-t", "demo:stdin", "--label", "source=cli"]);
    assert!(built.status.success(), "{built:?}");
    let image: Value =
        serde_json::from_str(&invoke(root, &["image", "inspect", "demo:stdin"], 0)).unwrap();
    assert_eq!(image[0]["Config"]["Labels"]["source"], "cli");
    assert_eq!(
        fs::read_to_string(context.join("Dockerfile")).unwrap(),
        "INVALID"
    );
}

#[test]
fn compose_build_mapping_reports_the_misspelled_field() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("compose.yaml"),
        "services: {web: {build: {dockerFile: Appfile}}}",
    )
    .unwrap();
    let error = invoke(dir.path(), &["compose", "-p", "ci", "config", "-q"], 1);
    assert!(
        error.contains("dockerFile") && error.contains("dockerfile"),
        "{error}"
    );
    assert!(!dir.path().join("store").exists());
}

#[test]
fn compose_build_publishes_overrides_to_selected_images_only() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("src/Containerfile"),
        "FROM scratch\nARG VERSION=default\nENV RELEASE=$VERSION\nCMD [\"/app\"]\n",
    )
    .unwrap();
    fs::write(
        root.join("compose.yaml"),
        r#"
services:
  api:
    build: {context: src, args: {VERSION: yaml}}
    depends_on: [lib]
  lib: {build: src}
  unrelated: {build: missing}
"#,
    )
    .unwrap();
    let names = invoke(
        root,
        &[
            "compose",
            "-p",
            "ci",
            "build",
            "--with-dependencies",
            "--build-arg",
            "VERSION=one=two",
            "api",
        ],
        0,
    );
    assert_eq!(names, "ci-lib:latest\nci-api:latest\n");
    let store = pvisor::docker::Store::open(root.join("store")).unwrap();
    let images = store.images().unwrap();
    assert_eq!(images.len(), 2);
    assert!(images.iter().all(|image| image.env["RELEASE"] == "one=two"));
    invoke(root, &["compose", "-p", "ci", "build", "api"], 0);
    let images = store.images().unwrap();
    let release = |tag| {
        &images
            .iter()
            .find(|image| image.reference == tag)
            .unwrap()
            .env["RELEASE"]
    };
    assert_eq!(release("ci-api:latest"), "yaml");
    assert_eq!(release("ci-lib:latest"), "one=two");
    assert!(store.instances(true).unwrap().is_empty());
}

#[rstest::rstest]
#[case::bad_key(&["build", "--build-arg", "BAD-NAME", "."], 1, "BAD-NAME")]
#[case::bad_override(&["compose", "-p", "ci", "build", "--build-arg", "=private"], 1, "invalid build argument")]
#[case::unknown_service(&["compose", "-p", "ci", "build", "--check", "absent"], 1, "no such service")]
#[case::output(&["build", "--check", "-o", "type=oci,dest=result", "."], 2, "--output")]
#[case::id(&["build", "--check", "--iidfile", "result", "."], 2, "--iidfile")]
#[case::pull(&["compose", "build", "--check", "--pull"], 2, "--pull")]
#[case::config(&["compose", "config", "--images", "--services"], 2, "--images")]
fn invalid_build_options_are_inert(
    #[case] args: &[&str],
    #[case] code: i32,
    #[case] message: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("compose.yaml"), "services: {web: {build: .}}").unwrap();
    let error = invoke(root, args, code);
    assert!(
        error.contains(message) && !error.contains("private"),
        "{error}"
    );
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

#[test]
fn local_image_selectors_round_trip_without_pull() {
    use sha2::{Digest, Sha256};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("store");
    let store = pvisor::docker::Store::open(home.clone()).unwrap();
    let config = br#"{"config":{}}"#;
    let hex: String = Sha256::digest(config)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let id = format!("sha256:{hex}");
    let digest = format!("sha256:{}", "b".repeat(64));
    let pool = store.image_pool_location();
    let configs = pool.parent().unwrap().join("configs");
    fs::create_dir_all(&configs).unwrap();
    fs::write(configs.join(format!("{hex}.json")), config).unwrap();
    let image = json!({
        "reference":"alpine:3.20", "id":id, "digest":digest, "platform":"linux/amd64",
        "cache":{"location":pool, "handle":"metadata-only"},
        "env":{}, "entrypoint":[], "cmd":["true"], "cwd":"/", "user":"",
        "stop_signal":15, "volumes":[], "created_ms":0
    });
    fs::write(home.join("images.json"), json!([image]).to_string()).unwrap();
    let metadata: Value =
        serde_json::from_str(&invoke(root, &["image", "inspect", "alpine:3.20"], 0)).unwrap();
    let pinned = metadata[0]["RepoDigests"][0].as_str().unwrap();
    assert_eq!(
        pinned,
        format!("registry-1.docker.io/library/alpine@{digest}")
    );
    invoke(
        root,
        &[
            "tag",
            pinned,
            "trial:alpha",
            "trial:beta",
            "model.v1:latest",
        ],
        0,
    );
    for selector in [
        "docker.io/library/alpine:3.20",
        "index.docker.io/alpine:3.20",
        "library/alpine:3.20",
        "trial:alpha",
        "localhost/trial:beta",
        "model.v1:latest",
        pinned,
        &format!("alpine@{digest}"),
        &format!("trial@{digest}"),
    ] {
        invoke(root, &["image", "exists", selector], 0);
        assert_eq!(
            invoke(root, &["image", "inspect", "-f", "{{.Id}}", selector], 0).trim(),
            id
        );
        assert_eq!(
            invoke(root, &["images", "-q", "--no-trunc", selector], 0).trim(),
            id
        );
    }
    assert_eq!(
        invoke(root, &["images", "-q", "--no-trunc", "library/alpine"], 0).trim(),
        id
    );
    assert_eq!(
        invoke(
            root,
            &[
                "images",
                "--sort",
                "repository",
                "--format",
                "{{.Tag}}",
                "trial"
            ],
            0
        ),
        "alpha\nbeta\n"
    );
    for missing in [
        format!("other@{digest}"),
        format!("alpine@{id}"),
        format!("docker.io/trial@{digest}"),
    ] {
        invoke(root, &["image", "exists", &missing], 1);
        assert!(invoke(root, &["images", "-q", &missing], 0).is_empty());
    }
    for (pattern, names) in [
        ("trial:*", "localhost/trial:alpha\nlocalhost/trial:beta\n"),
        ("model.v1:*", "localhost/model.v1:latest\n"),
        ("docker.io/library/alpine:3.20", "alpine:3.20\n"),
        ("index.docker.io/alpine:*", "alpine:3.20\n"),
        ("docker.io/library/trial:*", ""),
        ("localhost/alpine:*", ""),
    ] {
        assert_eq!(
            invoke(
                root,
                &[
                    "images",
                    "--sort",
                    "repository",
                    "--format",
                    "{{.Names}}",
                    "-f",
                    &format!("reference={pattern}")
                ],
                0
            ),
            names,
            "{pattern}"
        );
    }
    let mut conflicting = image.clone();
    conflicting["reference"] = json!("alpine:other");
    conflicting["id"] = json!(format!("sha256:{}", "c".repeat(64)));
    fs::write(
        home.join("images.json"),
        json!([image, conflicting]).to_string(),
    )
    .unwrap();
    assert!(invoke(root, &["image", "exists", pinned], 125).contains("ambiguous"));
    assert!(invoke(root, &["images", "-q", pinned], 1).contains("ambiguous"));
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
