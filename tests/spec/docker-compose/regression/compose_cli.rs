//! Compose parsing and read-only configuration through the installed frontend.
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn call(directory: &Path, args: &[&str]) -> Output {
    call_env(directory, args, &[])
}

fn call_env(directory: &Path, args: &[&str], environment: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .current_dir(directory)
        .env_remove("COMPOSE_PROJECT_NAME")
        .env_remove("COMPOSE_FILE")
        .env_remove("COMPOSE_ENV_FILES")
        .env_remove("COMPOSE_DISABLE_ENV_FILE")
        .env_remove("COMPOSE_PATH_SEPARATOR")
        .env_remove("COMPOSE_PROFILES")
        .env_remove("PVISOR_COMPOSE_TEST_TAG")
        .env_remove("PVISOR_COMPOSE_CHILD_TAG")
        .env_remove("PVISOR_IMAGE_STORE")
        .envs(environment.iter().copied())
        .env("PVISOR_DOCKER_HOME", directory.join("store"))
        .env("PVISOR_RUN_HOME", directory.join("sessions"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn compose_overrides_merge_by_resource_and_keep_the_base_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir_all(dir.join("base/src")).unwrap();
    fs::write(dir.join("base/src/Dockerfile"), "FROM scratch\n").unwrap();
    fs::write(
        dir.join("base/base.yml"),
        r#"
name: original
services:
  api:
    build: ./src
    command: [echo, base]
    entrypoint: [sh, -c]
    environment: [KEEP=1, CHANGE=old]
    volumes: ["./old:/app:ro"]
    ports: ["8080:80", "8443:443"]
    healthcheck: {test: [CMD, "false"], retries: 2}
    depends_on: [db]
  db: {image: db}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("dev.yml"),
        r#"
name: changed
services:
  api:
    build: {args: {VERSION: "${COMPOSE_PROJECT_NAME}"}}
    command: [sleep, "9"]
    entrypoint: []
    environment: {CHANGE: new}
    volumes: ["./src:/app"]
    ports: [{published: "8080", target: 80}, "8081:80"]
    healthcheck: {test: [CMD, "true"]}
    depends_on: {db: {condition: service_started}}
"#,
    )
    .unwrap();
    let result = call(
        dir,
        &[
            "compose",
            "-f",
            "base/base.yml",
            "-f",
            "dev.yml",
            "config",
            "--format",
            "json",
            "--check-local",
        ],
    );
    assert!(result.status.success(), "{result:?}");
    let doc: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let api = &doc["services"]["api"];
    assert_eq!(api["build"]["args"]["VERSION"], "changed");
    assert_eq!(
        api["environment"],
        serde_json::json!({"KEEP":"1","CHANGE":"new"})
    );
    assert_eq!(api["command"], serde_json::json!(["sleep", "9"]));
    assert_eq!(api["entrypoint"], serde_json::json!([]));
    assert_eq!(
        api["healthcheck"]["test"],
        serde_json::json!(["CMD", "true"])
    );
    assert_eq!(api["healthcheck"]["retries"], 2);
    assert_eq!(api["ports"].as_array().unwrap().len(), 3);
    assert_eq!(
        api["volumes"],
        serde_json::json!([format!(
            "{}/base/./src:/app:rw",
            dir.canonicalize().unwrap().display()
        )])
    );
    assert!(!dir.join("store").exists());
}

#[test]
fn compose_profiles_activate_only_selected_services_and_dependencies() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("compose.yaml"),
        r#"
name: selection
services:
  app: {image: app}
  cache: {image: cache, profiles: [dev]}
  test: {image: test, profiles: [dev, ci], depends_on: [cache]}
  other: {image: other, profiles: [ops], env_file: absent}
"#,
    )
    .unwrap();
    let list = ["compose", "config", "--services"];
    assert_eq!(call(dir, &list).stdout, b"app\n");
    assert_eq!(
        call(dir, &["compose", "config", "--profiles"]).stdout,
        b"ci\ndev\nops\n"
    );
    assert_eq!(
        call_env(dir, &list, &[("COMPOSE_PROFILES", "ci,dev")]).stdout,
        b"app\ncache\ntest\n"
    );
    assert_eq!(
        call(dir, &["compose", "config", "--services", "test"]).stdout,
        b"cache\ntest\n"
    );
    let missing = call(dir, &["compose", "--profile", "ci", "config", "-q"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("disabled by profiles"));
    let all = call(dir, &["compose", "--profile", "*", "config", "-q"]);
    assert!(!all.status.success());
    assert!(String::from_utf8_lossy(&all.stderr).contains("absent"));
    assert!(!dir.join("store").exists());
}

#[test]
fn build_secret_preflight_requires_grants_and_excludes_context_aliases() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let file = dir.join("compose.yaml");
    let recipe = dir.join("Dockerfile");
    let grant = dir.join("auth");
    let config = |grants: &str| {
        fs::write(
            &file,
            format!(
                "name: private\nservices:\n  app:\n    build:\n      context: .\n      secrets: {grants}\nsecrets:\n  key: {{file: ./auth}}\n"
            ),
        )
        .unwrap();
    };
    let check = || call(dir, &["compose", "build", "--check"]);
    fs::write(
        &recipe,
        "FROM scratch\nRUN --mount=type=secret,id=token,required=true true\n",
    )
    .unwrap();
    config("[]");
    let absent = check();
    assert!(!absent.status.success());
    assert!(String::from_utf8_lossy(&absent.stderr).contains("required build secret token"));
    config("[{source: key, target: token}]");
    let model = call(dir, &["compose", "config", "--format", "json", "app"]);
    assert!(model.status.success(), "{model:?}");
    let doc: serde_json::Value = serde_json::from_slice(&model.stdout).unwrap();
    assert!(
        doc["secrets"]["key"]["file"]
            .as_str()
            .unwrap()
            .ends_with("/auth")
    );
    assert!(!check().status.success());
    fs::write(dir.join("original"), "inert-marker").unwrap();
    std::os::unix::fs::symlink("original", &grant).unwrap();
    assert!(!check().status.success());
    fs::remove_file(&grant).unwrap();
    fs::hard_link(dir.join("original"), &grant).unwrap();
    assert!(check().status.success());
    fs::write(&recipe, "FROM scratch\nCOPY original /leak\n").unwrap();
    let hidden = check();
    assert!(!hidden.status.success());
    assert!(String::from_utf8_lossy(&hidden.stderr).contains("missing or excluded"));
    let standalone = call(
        dir,
        &["build", "--check", "--secret", "id=token,src=auth", "."],
    );
    assert!(!standalone.status.success());
    assert!(String::from_utf8_lossy(&standalone.stderr).contains("missing or excluded"));
    config("[key, key]");
    assert!(!call(dir, &["compose", "config", "-q"]).status.success());
    assert!(!dir.join("store").exists());
    assert!(!dir.join("sessions").exists());
}

#[test]
fn compose_never_policy_and_quiet_build_do_not_contact_a_registry() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/Dockerfile"), "FROM scratch\nCMD [\"/app\"]\n").unwrap();
    fs::write(
        dir.join("compose.yaml"),
        r#"
name: pulls
services:
  app: {image: example:local, build: ./src, pull_policy: build}
  offline: {image: example.invalid/offline:1, pull_policy: never}
"#,
    )
    .unwrap();
    let quiet = call(dir, &["compose", "build", "-q"]);
    assert!(
        quiet.status.success() && quiet.stdout.is_empty() && quiet.stderr.is_empty(),
        "{quiet:?}"
    );
    assert!(call(dir, &["compose", "pull"]).status.success());
    let absent = call(dir, &["compose", "up", "-d", "offline"]);
    assert!(!absent.status.success());
    assert!(String::from_utf8_lossy(&absent.stderr).contains("pull_policy prevents pulling"));
    assert!(call(dir, &["ps", "-aq"]).stdout.is_empty());
}

#[test]
fn compose_inline_build_round_trips_and_failed_rebuild_keeps_both_tags() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("context")).unwrap();
    let file = root.join("compose.yaml");
    fs::write(
        &file,
        r#"
name: inline
services:
  api:
    image: demo:local
    build:
      context: ./context
      tags: [demo:extra]
      labels: [source=compose]
      pull: true
      no_cache: "true"
      args: {VALUE: hello}
      dockerfile_inline: |
        FROM scratch
        ARG VALUE
        ENV SAVED=$$VALUE
        LABEL source=dockerfile
        CMD ["/tagged"]
"#,
    )
    .unwrap();
    let output = call(root, &["compose", "config", "--format", "json"]);
    assert!(output.status.success(), "{output:?}");
    let model: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let build = &model["services"]["api"]["build"];
    assert_eq!(build["no_cache"], true);
    assert_eq!(build["pull"], true);
    assert_eq!(build["tags"][0], "demo:extra");
    assert!(
        build["dockerfile_inline"]
            .as_str()
            .unwrap()
            .contains("$$VALUE")
    );
    fs::write(&file, &output.stdout).unwrap();
    let result = call(root, &["compose", "build", "--check"]);
    assert!(result.status.success(), "{result:?}");
    assert!(!root.join("store").exists());
    let built = call(root, &["compose", "build"]);
    assert!(built.status.success(), "{built:?}");
    let inspect = |name| {
        let out = call(root, &["image", "inspect", name]);
        assert!(out.status.success(), "{out:?}");
        let image: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(image[0]["Config"]["Labels"]["source"], "compose");
        assert!(
            image[0]["Config"]["Env"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "SAVED=hello")
        );
        image[0]["Id"].as_str().unwrap().to_string()
    };
    let id = inspect("demo:local");
    assert_eq!(inspect("demo:extra"), id);
    let mut invalid = model;
    invalid["services"]["api"]["build"]["dockerfile_inline"] = "FROM scratch\nINVALID".into();
    fs::write(&file, invalid.to_string()).unwrap();
    let error = call(root, &["compose", "build"]);
    assert!(!error.status.success());
    assert!(String::from_utf8_lossy(&error.stderr).contains("dockerfile_inline"));
    assert_eq!(inspect("demo:local"), id);
    assert_eq!(inspect("demo:extra"), id);
    invalid["services"]["api"]["build"]["dockerfile"] = "Dockerfile".into();
    fs::write(&file, invalid.to_string()).unwrap();
    let conflict = call(root, &["compose", "config", "-q"]);
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("mutually exclusive"));
}

#[test]
fn compose_local_checks_follow_selection_and_do_not_allocate_resources() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("compose.yaml"),
        r#"
name: preflight
services:
  web: {image: web, depends_on: [db], volumes: ["./site:/site:ro"]}
  db: {image: db, volumes: [data:/data], secrets: [key]}
  other: {build: ./absent}
volumes: {data: {}}
secrets: {key: {file: ./key}}
"#,
    )
    .unwrap();
    let check = ["compose", "config", "--check-local", "-q", "web"];
    assert!(
        call(dir, &["compose", "config", "--check-runtime", "-q"])
            .status
            .success()
    );
    let missing = call(dir, &check);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("service db"));
    fs::write(dir.join("key"), "test fixture").unwrap();
    let missing = call(dir, &check);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("service web"));
    fs::create_dir(dir.join("site")).unwrap();
    assert!(call(dir, &check).status.success());
    let all = call(dir, &["compose", "config", "-q", "--check-local"]);
    assert!(!all.status.success());
    assert!(String::from_utf8_lossy(&all.stderr).contains("service other"));
    assert!(!dir.join("store").exists());
    assert!(!dir.join("sessions").exists());
}

#[rstest::rstest]
#[case::command("command: [sleep, 60]", "command[1]")]
#[case::entrypoint("entrypoint: [sh, -c, null]", "entrypoint[2]")]
#[case::healthcheck("healthcheck: {test: [CMD, true]}", "healthcheck.test[1]")]
fn compose_argument_errors_identify_service_and_field(#[case] field: &str, #[case] path: &str) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("compose.yaml"),
        format!("name: check\nservices:\n  worker:\n    image: app\n    {field}\n"),
    )
    .unwrap();
    let output = call(dir.path(), &["compose", "config", "-q"]);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(&format!("services.worker.{path} must be a string")),
        "{error}"
    );
    assert!(!dir.path().join("store").exists());
}

#[test]
fn watch_rules_round_trip_without_touching_sources_or_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let file = dir.join("compose.yaml");
    fs::write(
        &file,
        r#"
name: watch
services:
  web:
    build: .
    develop:
      watch:
        - {action: sync+restart, path: src, target: /app, ignore: ['*.tmp'], initial_sync: true}
        - {action: rebuild, path: Dockerfile}
"#,
    )
    .unwrap();
    let out = call(dir, &["compose", "config", "--format", "json"]);
    assert!(out.status.success(), "{out:?}");
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let rule = &doc["services"]["web"]["develop"]["watch"][0];
    assert_eq!(rule["action"], "sync+restart");
    assert_eq!(rule["target"], "/app");
    assert_eq!(rule["initial_sync"], true);
    fs::write(&file, &out.stdout).unwrap();
    assert!(call(dir, &["compose", "config", "-q"]).status.success());
    assert!(!dir.join("src").exists());
    assert!(!dir.join("store").exists());
}

#[rstest::rstest]
#[case::escape("action: sync, path: ../other, target: /app")]
#[case::root("action: sync, path: src, target: /")]
#[case::system("action: sync, path: src, target: /proc/1")]
#[case::missing_target("action: sync, path: src")]
#[case::missing_build("action: rebuild, path: src")]
#[case::host_command("action: sync+exec, path: src, target: /web, exec: echo")]
fn invalid_watch_rules_fail_before_admission(#[case] rule: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("compose.yaml"), format!(
        "name: demo\nservices:\n  web:\n    image: alpine\n    develop:\n      watch: [{{{rule}}}]\n"
    )).unwrap();
    assert!(!call(dir, &["compose", "config", "-q"]).status.success());
    assert!(!dir.join("store").exists());
}

#[test]
fn compose_default_memory_respects_service_limits_and_is_not_a_build_setting() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("compose.yaml"),
        r#"
name: budgets
services:
  web: {image: web}
  db: {image: db, mem_limit: 256m}
  api: {image: api, deploy: {resources: {limits: {memory: 1G}}}}
"#,
    )
    .unwrap();
    let result = call(
        dir,
        &[
            "compose",
            "--default-memory",
            "1536MiB",
            "config",
            "--format",
            "json",
        ],
    );
    assert!(result.status.success(), "{result:?}");
    let model: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let services = &model["services"];
    assert_eq!(services["web"]["mem_limit"], "1536MiB");
    assert_eq!(services["db"]["mem_limit"], "256m");
    assert_eq!(services["api"]["mem_limit"], "1G");
    assert!(
        !call(dir, &["compose", "--default-memory", "1m", "config"])
            .status
            .success()
    );
    assert!(
        !call(
            dir,
            &["compose", "--default-memory", "1g", "build", "--check"]
        )
        .status
        .success()
    );
    assert!(!dir.join("store").exists());
}

#[test]
fn compose_file_and_environment_select_one_project_before_accessing_storage() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("sub")).unwrap();
    fs::write(
        dir.join("compose.yaml"),
        "name: base\nservices: {app: {image: main}}",
    )
    .unwrap();
    fs::write(dir.join("sub/qa.yml"), "name: qa\nservices: {app: {image: 'qa:${PVISOR_COMPOSE_TEST_TAG:-test}-${PVISOR_COMPOSE_CHILD_TAG}'}}").unwrap();
    fs::write(
        dir.join("sub/.env"),
        "PVISOR_COMPOSE_CHILD_TAG=sub\nPVISOR_COMPOSE_TEST_TAG=dir",
    )
    .unwrap();
    fs::write(
        dir.join(".env"),
        "COMPOSE_FILE=sub/qa.yml\nPVISOR_COMPOSE_TEST_TAG=caller",
    )
    .unwrap();
    fs::write(
        dir.join("a.env"),
        "COMPOSE_FILE=sub/qa.yml\nPVISOR_COMPOSE_TEST_TAG=a",
    )
    .unwrap();
    fs::write(dir.join("b.env"), "PVISOR_COMPOSE_TEST_TAG=b").unwrap();
    let config = &["compose", "config", "--images"];
    assert_eq!(call(dir, config).stdout, b"qa:caller-sub\n");
    assert_eq!(
        call_env(dir, config, &[("COMPOSE_DISABLE_ENV_FILE", "1")]).stdout,
        b"main\n"
    );
    assert_eq!(
        call_env(dir, config, &[("COMPOSE_FILE", "compose.yaml")]).stdout,
        b"main\n"
    );
    assert_eq!(
        call_env(dir, config, &[("COMPOSE_ENV_FILES", "a.env,b.env")]).stdout,
        b"qa:b-\n"
    );
    assert_eq!(
        call_env(
            dir,
            &["compose", "--env-file", "a.env", "config", "--images"],
            &[("COMPOSE_ENV_FILES", "missing")]
        )
        .stdout,
        b"qa:a-\n"
    );
    assert_eq!(
        call_env(
            dir,
            &["compose", "-f", "sub/qa.yml", "config", "--images"],
            &[("COMPOSE_FILE", "missing")]
        )
        .stdout,
        b"qa:dir-sub\n"
    );
    fs::write(dir.join("compose.override.yaml"), "services: {}").unwrap();
    for args in [&["compose", "down"], &["compose", "ps"]] {
        for vars in [
            vec![("COMPOSE_FILE", "missing")],
            vec![("COMPOSE_FILE", "")],
            vec![("COMPOSE_FILE", "compose.yaml:sub/qa.yml")],
            vec![
                ("COMPOSE_FILE", "compose.yaml;sub/qa.yml"),
                ("COMPOSE_PATH_SEPARATOR", ";"),
            ],
            vec![("COMPOSE_DISABLE_ENV_FILE", "true")],
            vec![("COMPOSE_ENV_FILES", "absent")],
        ] {
            let out = call_env(dir, args, &vars);
            assert!(!out.status.success(), "{vars:?}: {out:?}");
            assert!(!dir.join("store").exists());
        }
    }
    assert_eq!(
        call(
            dir,
            &["compose", "-f", "compose.yaml", "config", "--images"]
        )
        .stdout,
        b"main\n"
    );
}

#[test]
fn compose_udp_publication_is_opt_in_and_does_not_enable_other_privileges() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("compose.yaml");
    let args = [
        "compose",
        "--publish-udp",
        "config",
        "--check-runtime",
        "-q",
    ];
    for ports in [
        "['5000:5000/tcp', '5000:5000/udp']",
        "[{target: 5000, published: 5000, protocol: udp}]",
    ] {
        fs::write(
            &file,
            format!("name: udp\nservices: {{app: {{image: sample, ports: {ports}}}}}"),
        )
        .unwrap();
        let output = call(temp.path(), &args);
        assert!(output.status.success(), "{output:?}");
        assert!(
            !call(temp.path(), &["compose", "config", "--check-runtime", "-q"])
                .status
                .success()
        );
    }
    for field in [
        "ports: ['5000:0/udp']",
        "ports: ['5000:53/tcp/udp']",
        "cap_add: [NET_ADMIN]",
        "network_mode: host",
    ] {
        fs::write(
            &file,
            format!("name: udp\nservices: {{app: {{image: sample, {field}}}}}"),
        )
        .unwrap();
        assert!(!call(temp.path(), &args).status.success(), "{field}");
    }
    assert!(!temp.path().join("store").exists());
}

#[test]
fn guest_capability_opt_in_is_per_name_and_never_permits_host_administration() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("compose.yaml");
    let args = [
        "compose",
        "--allow-guest-cap",
        "NET_ADMIN",
        "--allow-guest-cap",
        "SYS_NICE",
        "config",
        "--check-runtime",
        "-q",
    ];
    for (field, allowed) in [
        (
            "cap_add: [CAP_NET_ADMIN, SYS_NICE], pid: private, sysctls: [net.ipv4.conf.all.src_valid_mark=1]",
            true,
        ),
        ("cap_add: [SYS_TIME]", false),
        ("cap_add: [NET_ADMIN, SYS_MODULE]", false),
        ("cap_add: [ALL]", false),
        ("pid: host", false),
        ("pid: 'service:app'", false),
        ("sysctls: [net.ipv4.conf.all.src_valid_mark=0]", false),
        (
            "cap_add: [NET_ADMIN], sysctls: [net.ipv4.conf.all.src_valid_mark=2]",
            false,
        ),
        (
            "cap_add: [NET_ADMIN], sysctls: [kernel.hostname=host]",
            false,
        ),
        ("cap_add: [NET_ADMIN], ports: ['51820:51820/udp']", false),
    ] {
        fs::write(
            &file,
            format!("name: caps\nservices: {{app: {{image: sample, {field}}}}}"),
        )
        .unwrap();
        let result = call_env(temp.path(), &args, &[("PVISOR_GUEST_KERNEL", "linux")]);
        assert_eq!(result.status.success(), allowed, "{field}: {result:?}");
        let native = call_env(
            temp.path(),
            &args,
            &[("PVISOR_GUEST_KERNEL", "rust-native")],
        );
        assert!(!native.status.success(), "{field}");
    }
    assert!(!temp.path().join("store").exists());
    assert!(!temp.path().join("sessions").exists());
}

#[test]
fn compose_planning_preserves_runtime_requests_and_refuses_unsupported_launches() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("compose.yaml");
    for (field, value) in [
        ("network_mode", "host"),
        ("ports", "['127.0.0.1:53:53/udp']"),
        ("cap_add", "[NET_ADMIN]"),
        ("sysctls", "{net.ipv4.conf.all.src_valid_mark: '1'}"),
        ("runtime", "io.containerd.wasmedge.v1"),
    ] {
        fs::write(
            &file,
            format!("name: checks\nservices: {{app: {{image: example, {field}: {value}}}}}"),
        )
        .unwrap();
        let plan = call(root.path(), &["compose", "config", "--format", "json"]);
        assert!(plan.status.success(), "{plan:?}");
        let doc: serde_json::Value = serde_json::from_slice(&plan.stdout).unwrap();
        let expected: serde_json::Value = serde_yaml::from_str(value).unwrap();
        assert_eq!(doc["services"]["app"][field], expected);
        assert!(String::from_utf8_lossy(&plan.stderr).contains("cannot be started"));
        for command in [
            &["compose", "config", "--check-runtime"][..],
            &["compose", "up", "-d"],
            &["compose", "run", "--rm", "app"],
        ] {
            let out = call(root.path(), command);
            assert!(!out.status.success(), "{field}: {out:?}");
            assert!(!root.path().join("store").exists());
            assert!(!root.path().join("sessions").exists());
        }
    }
}

#[test]
fn compose_home_binds_use_the_invoking_home_not_the_project_directory() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::write(
        root.path().join("compose.yaml"),
        "name: demo\nservices: {app: {image: local, volumes: ['~/data:/data']}}",
    )
    .unwrap();
    let out = call_env(
        root.path(),
        &["compose", "config", "--format", "json"],
        &[("HOME", home.to_str().unwrap())],
    );
    assert!(out.status.success(), "{out:?}");
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        doc["services"]["app"]["volumes"][0],
        format!("{}/data:/data:rw", home.display())
    );
    assert!(!home.exists());
}

#[test]
fn compose_help_and_config_do_not_create_a_store_or_session() {
    let directory = tempfile::tempdir().unwrap();
    for args in [
        vec!["compose", "--help"],
        vec!["compose", "up", "--help"],
        vec!["compose", "exec", "--help"],
        vec!["compose", "logs", "--help"],
        vec!["compose", "ps", "--help"],
        vec!["compose", "port", "--help"],
        vec!["compose", "down", "--help"],
        vec!["compose", "build", "--help"],
        vec!["help", "compose"],
    ] {
        let output = call(directory.path(), &args);
        assert!(output.status.success(), "{output:?}");
    }
    fs::write(directory.path().join("compose.yaml"),
        "name: demo\nservices:\n  web:\n    image: alpine:${PVISOR_COMPOSE_TEST_TAG:-3.20}\n    depends_on: [db]\n  db:\n    image: redis:7\n").unwrap();
    let config = call(directory.path(), &["compose", "-p", "override", "config"]);
    assert!(config.status.success(), "{config:?}");
    let text = String::from_utf8(config.stdout).unwrap();
    assert!(text.contains("name: override"), "{text}");
    assert!(text.contains("alpine:3.20"), "{text}");
    let services = call(directory.path(), &["compose", "config", "--services"]);
    assert_eq!(services.stdout, b"db\nweb\n");
    let quiet = call(directory.path(), &["compose", "config", "-q"]);
    assert!(quiet.status.success());
    assert!(quiet.stdout.is_empty());
    assert!(!directory.path().join("store").exists());
    assert!(!directory.path().join("sessions").exists());
}

#[test]
fn compose_invalid_config_options_and_selection_fail_before_storage() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("compose.yaml"),
        "services: {app: {image: alpine}}\n",
    )
    .unwrap();
    for args in [
        vec!["compose", "up"],
        vec!["compose", "up", "-d", "--build", "--no-build"],
        vec!["compose", "up", "-d", "--force-recreate", "--no-recreate"],
        vec!["compose", "up", "--wait", "--wait-timeout", "0"],
        vec!["compose", "up", "-d", "missing"],
        vec!["compose", "pull", "missing"],
        vec!["compose", "stop", "missing"],
        vec!["compose", "ps", "missing"],
        vec!["compose", "exec", "-T", "missing", "true"],
        vec![
            "compose",
            "-f",
            "compose.yaml",
            "-f",
            "other.yaml",
            "config",
        ],
        vec!["compose", "down", "--unsupported"],
    ] {
        let output = call(directory.path(), &args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
    }
    fs::write(
        directory.path().join("compose.yaml"),
        "services: {app: {image: alpine, privileged: true}}\n",
    )
    .unwrap();
    let output = call(directory.path(), &["compose", "up", "-d"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("privileged"));
    assert!(!directory.path().join("store").exists());
    assert!(!directory.path().join("sessions").exists());
}

#[test]
fn compose_discovers_parent_files_and_empty_queries_are_project_scoped() {
    let directory = tempfile::tempdir().unwrap();
    let child = directory.path().join("child");
    fs::create_dir(&child).unwrap();
    fs::write(
        directory.path().join("docker-compose.yml"),
        "name: demo\nservices: {app: {image: alpine}}\n",
    )
    .unwrap();
    assert!(call(&child, &["compose", "config", "-q"]).status.success());
    assert!(!child.join("store").exists());
    for args in [
        vec!["compose", "ps", "-aq"],
        vec!["compose", "logs"],
        vec!["compose", "stop"],
        vec!["compose", "down"],
    ] {
        let output = call(&child, &args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
    }
}

#[test]
fn compose_build_uses_local_context_without_creating_service_containers() {
    let directory = tempfile::tempdir().unwrap();
    let context = directory.path().join("src");
    fs::create_dir(&context).unwrap();
    fs::write(
        context.join("Appfile"),
        "FROM scratch\nARG MESSAGE=default\nENV MESSAGE=$MESSAGE\nCMD [\"/bin/true\"]\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("compose.yaml"),
        r#"
name: build-test
services:
  app:
    build:
      context: ./src
      dockerfile: Appfile
      args: {MESSAGE: from-compose}
volumes:
  data: {}
"#,
    )
    .unwrap();
    let config = call(directory.path(), &["compose", "config", "-q"]);
    assert!(config.status.success(), "{config:?}");
    for args in [
        &["compose", "build", "--timeout", "0"][..],
        &["compose", "build", "--timeout", "60", "--check"],
    ] {
        let output = call(directory.path(), args);
        assert!(!output.status.success(), "{output:?}");
    }
    assert!(!directory.path().join("store").exists());
    let no_build = call(directory.path(), &["compose", "up", "-d", "--no-build"]);
    assert!(!no_build.status.success(), "{no_build:?}");
    assert!(String::from_utf8_lossy(&no_build.stderr).contains("no local image"));
    let output = call(directory.path(), &["compose", "build", "--no-cache"]);
    assert!(output.status.success(), "{output:?}");
    let store = pvisor::docker::Store::open(directory.path().join("store")).unwrap();
    let images = store.images().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].reference, "build-test-app:latest");
    assert_eq!(images[0].env["MESSAGE"], "from-compose");
    assert!(store.instances(true).unwrap().is_empty());
    assert_eq!(store.networks().unwrap().len(), 2);
    assert!(
        !directory
            .path()
            .join("store/volumes/build-test_data")
            .exists()
    );
    fs::write(context.join("Appfile"), "INVALID instruction\n").unwrap();
    let failed = call(directory.path(), &["compose", "build"]);
    assert!(!failed.status.success(), "{failed:?}");
    assert_eq!(store.images().unwrap()[0].id, images[0].id);
}

#[test]
fn compose_config_export_can_be_reloaded_without_reinterpreting_literal_dollars() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("compose.yaml"),
        r#"
name: roundtrip
services:
  app:
    image: alpine
    command: [sh, -c, "echo $$HOME; echo price=$5; echo trailing$"]
    environment:
      LITERAL: "$${HOME}"
    volumes: ["./data-$$HOME:/data:ro"]
"#,
    )
    .unwrap();
    let first = call(directory.path(), &["compose", "config"]);
    assert!(first.status.success(), "{first:?}");
    let output = String::from_utf8(first.stdout).unwrap();
    assert!(output.contains("echo $$HOME"), "{output}");
    fs::write(directory.path().join("resolved.yaml"), &output).unwrap();
    for _ in 0..3 {
        let reloaded = call(
            directory.path(),
            &["compose", "-f", "resolved.yaml", "config"],
        );
        assert!(reloaded.status.success(), "{reloaded:?}");
        assert_eq!(String::from_utf8(reloaded.stdout).unwrap(), output);
    }
    assert!(!directory.path().join("store").exists());
    assert!(!directory.path().join("sessions").exists());
}

#[test]
fn compose_yaml_merges_preserve_precedence_nulls_and_config_roundtrip() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("compose.yaml"),
        r#"
name: fragments
x-base: &base
  image: alpine:${PVISOR_COMPOSE_TEST_TAG:-3.20}
  entrypoint: [sh, -c, 'printf "%s" "$$1"', --]
  command: [inherited]
  environment: &environment
    KEEP: "$${LITERAL}"
    OVERRIDE: base
x-later: &later
  image: wrong:latest
  user: "123"
services:
  app:
    <<: [*base, *later]
    command: []
    environment:
      <<: *environment
      OVERRIDE: explicit
  reset:
    <<: *base
    entrypoint: null
    command: ''
"#,
    )
    .unwrap();
    let first = call(directory.path(), &["compose", "config"]);
    assert!(first.status.success(), "{first:?}");
    let config: serde_yaml::Value = serde_yaml::from_slice(&first.stdout).unwrap();
    let app = &config["services"]["app"];
    assert_eq!(app["image"].as_str(), Some("alpine:3.20"));
    assert_eq!(app["user"].as_str(), Some("123"));
    assert_eq!(app["entrypoint"].as_sequence().unwrap().len(), 4);
    assert!(app["command"].as_sequence().unwrap().is_empty());
    assert_eq!(app["environment"]["KEEP"].as_str(), Some("$${LITERAL}"));
    assert_eq!(app["environment"]["OVERRIDE"].as_str(), Some("explicit"));
    assert!(config["services"]["reset"]["entrypoint"].is_null());
    assert!(
        config["services"]["reset"]["command"]
            .as_sequence()
            .unwrap()
            .is_empty()
    );
    fs::write(directory.path().join("resolved.yaml"), &first.stdout).unwrap();
    let second = call(
        directory.path(),
        &["compose", "-f", "resolved.yaml", "config"],
    );
    assert!(second.status.success(), "{second:?}");
    assert_eq!(second.stdout, first.stdout);
    for yaml in [
        "services: {app: {<<: 42, image: alpine}}",
        "services: {app: {<<: [42], image: alpine}}",
        "x-base: &base {image: alpine, privileged: true}\nservices: {app: {<<: *base}}",
    ] {
        fs::write(directory.path().join("compose.yaml"), yaml).unwrap();
        let invalid = call(directory.path(), &["compose", "config", "-q"]);
        assert!(!invalid.status.success(), "{yaml}: {invalid:?}");
    }
    assert!(!directory.path().join("store").exists());
    assert!(!directory.path().join("sessions").exists());
}

#[test]
fn compose_env_files_resolve_from_config_directory_and_failure_preserves_inputs() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    let caller = directory.path().join("caller");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&caller).unwrap();
    fs::write(
        project.join("compose.yaml"),
        "name: env-contract\nservices:\n  app:\n    image: alpine:3.20\n    env_file: [base.env, override.env]\n    environment: {VALUE: explicit, EMPTY: ''}\n",
    )
    .unwrap();
    fs::write(
        project.join("base.env"),
        "BASE=kept\nVALUE=base\nORDER=first\n",
    )
    .unwrap();
    fs::write(project.join("override.env"), "VALUE=file\nORDER=second\n").unwrap();
    // A conflicting file in the invocation directory must never be read.
    fs::write(caller.join("base.env"), "BASE=wrong\n").unwrap();
    let config_before = fs::read(project.join("compose.yaml")).unwrap();
    let output = call(
        &caller,
        &["compose", "-f", "../project/compose.yaml", "config"],
    );
    assert!(output.status.success(), "{output:?}");
    let config: serde_yaml::Value = serde_yaml::from_slice(&output.stdout).unwrap();
    let environment = &config["services"]["app"]["environment"];
    assert_eq!(environment["BASE"].as_str(), Some("kept"));
    assert_eq!(environment["ORDER"].as_str(), Some("second"));
    assert_eq!(environment["VALUE"].as_str(), Some("explicit"));
    assert_eq!(environment["EMPTY"].as_str(), Some(""));
    fs::write(caller.join("resolved.yaml"), &output.stdout).unwrap();
    let reloaded = call(&caller, &["compose", "-f", "resolved.yaml", "config"]);
    assert!(reloaded.status.success(), "{reloaded:?}");
    assert_eq!(reloaded.stdout, output.stdout);
    fs::remove_file(project.join("override.env")).unwrap();
    let failed = call(
        &caller,
        &["compose", "-f", "../project/compose.yaml", "up", "-d"],
    );
    assert!(!failed.status.success(), "{failed:?}");
    assert!(failed.stdout.is_empty(), "{failed:?}");
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("No such file or directory"),
        "{failed:?}"
    );
    assert_eq!(
        fs::read(project.join("compose.yaml")).unwrap(),
        config_before
    );
    assert_eq!(
        fs::read(project.join("base.env")).unwrap(),
        b"BASE=kept\nVALUE=base\nORDER=first\n"
    );
    for root in [&project, &caller] {
        assert!(!root.join("store").exists());
        assert!(!root.join("sessions").exists());
    }
}

#[test]
fn compose_config_project_variables_and_service_selection_match_compose() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("defaultname");
    fs::create_dir(&project).unwrap();
    let services = r#"
services:
  api:
    image: "${COMPOSE_PROJECT_NAME}/api:dev"
    depends_on: [db, cache]
  db: {image: postgres:16, volumes: ["data:/data"]}
  cache: {image: redis:7}
  worker: {image: busybox, depends_on: [cache], volumes: ["jobs:/queue"]}
volumes: {data: {}, jobs: {}}
"#;
    for (name, flags, expected) in [
        ("", &[][..], "defaultname"),
        ("name: ${PVISOR_COMPOSE_TEST_TAG:-shop}", &[], "shop"),
        ("name: shop", &["-p", "selected"], "selected"),
    ] {
        fs::write(project.join("compose.yaml"), format!("{name}\n{services}")).unwrap();
        let mut args = vec!["compose"];
        args.extend_from_slice(flags);
        args.extend(["config", "--format", "json", "api"]);
        let result = call(&project, &args);
        assert!(result.status.success(), "{result:?}");
        let config: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(config["name"], expected);
        let selected = &config["services"];
        assert_eq!(selected["api"]["image"], format!("{expected}/api:dev"));
        assert!(selected.get("db").is_some() && selected.get("cache").is_some());
        assert!(selected.get("worker").is_none());
        assert_eq!(
            config["volumes"],
            serde_json::json!({"data":{"external":false}})
        );
        fs::write(project.join("export.json"), &result.stdout).unwrap();
        let reload = call(
            &project,
            &["compose", "-f", "export.json", "config", "--format", "json"],
        );
        assert_eq!(reload.stdout, result.stdout, "{reload:?}");
    }
    assert_eq!(
        call(&project, &["compose", "config", "--volumes"]).stdout,
        b"data\njobs\n"
    );
    assert_eq!(
        call(&project, &["compose", "config", "--networks"]).stdout,
        b"default\n"
    );
    let unknown = call(&project, &["compose", "config", "missing"]);
    assert!(!unknown.status.success() && unknown.stdout.is_empty());
    assert!(!project.join("store").exists());
    assert!(!project.join("sessions").exists());
}

#[test]
fn compose_optional_and_raw_environment_files_preserve_literals() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::write(
        dir.join("compose.yaml"),
        r#"
name: shop
services:
  app:
    image: busybox
    env_file:
      - base.env
      - {path: optional.env, required: false}
      - {path: raw.env, format: raw}
    environment: {OVERRIDE: explicit}
"#,
    )
    .unwrap();
    fs::write(dir.join("base.env"), "A='one # two' # comment\nB=\"$COMPOSE_PROJECT_NAME\" # comment\nC='can\\'t'\nOVERRIDE=base\n").unwrap();
    fs::write(
        dir.join("raw.env"),
        "RAW='example $HOME' # literal\nOVERRIDE=file\n",
    )
    .unwrap();
    let result = call(dir, &["compose", "config", "--format", "json"]);
    assert!(result.status.success(), "{result:?}");
    let config: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        config["services"]["app"]["environment"],
        serde_json::json!({
            "A": "one # two", "B": "shop", "C": "can't",
            "RAW": "'example $$HOME' # literal", "OVERRIDE": "explicit"
        })
    );
    fs::write(dir.join("optional.env"), "INVALID='unterminated\n").unwrap();
    let bad = call(dir, &["compose", "config", "-q"]);
    assert!(
        !bad.status.success() && String::from_utf8_lossy(&bad.stderr).contains("optional.env"),
        "{bad:?}"
    );
    assert!(!dir.join("store").exists());
}
