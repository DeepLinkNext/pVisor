//! First-party discovery is inert; dispatch preserves argv and exit.
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[cfg(target_os = "linux")]
#[rstest::rstest]
#[case::implicit(None, "local Image Pack pool")]
#[case::explicit(Some("server"), "PVISOR_CACHE_SERVER")]
fn doctor_explains_long_cache_paths_without_opening_storage(
    #[case] backend: Option<&str>,
    #[case] expected: &str,
) {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("c".repeat(120));
    for json in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pvisor"));
        cmd.arg("doctor")
            .env_clear()
            .env("HOME", root.path())
            .env("XDG_CACHE_HOME", &cache);
        if let Some(value) = backend {
            cmd.env("PVISOR_CACHE_BACKEND", value);
        }
        if json {
            cmd.arg("--json");
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        let report = if json {
            serde_json::from_str::<serde_json::Value>(&text).unwrap()["cache_warning"]
                .as_str()
                .unwrap()
                .to_owned()
        } else {
            text
        };
        assert!(report.contains(expected), "{report}");
        assert!(!cache.exists());
    }
}

#[test]
fn doctor_reports_local_evidence_without_creating_a_store_or_task() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(args)
            .current_dir(temp.path())
            .env("PATH", "")
            .env("HOME", temp.path())
            .env("TMPDIR", scratch.path())
            .env("PVISOR_RUN_HOME", temp.path().join("runs"))
            .env("PVISOR_DOCKER_HOME", temp.path().join("docker"))
            .env("PVISOR_IMAGE_STORE", temp.path().join("images"))
            .env("PVISOR_DAEMON_HOME", temp.path().join("daemon"))
            .env("PVISOR_STARTUP_PROFILE", "1")
            .output()
            .unwrap()
    };
    let output = invoke(&["doctor", "--json"]);
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["operation"], "doctor");
    assert_eq!(report["cli_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        report["host_checks_passed"],
        report["checks"]
            .as_object()
            .unwrap()
            .values()
            .all(|check| check["status"] == "available")
    );
    assert_eq!(report["platform"], std::env::consts::OS);
    assert_eq!(report["architecture"], std::env::consts::ARCH);
    assert_eq!(report["vm"]["operation"], "vm-check");
    assert_eq!(report["vm"]["boot_verified"], false);
    assert!(report["vm"]["can_create_vm"].is_boolean());
    assert!(report["vm"]["firmware"].is_string());
    let strict = invoke(&["doctor", "--check-vm", "--json"]);
    assert!(strict.stderr.is_empty(), "{strict:?}");
    let checked: serde_json::Value = serde_json::from_slice(&strict.stdout).unwrap();
    let vm = &checked["vm"];
    let passed = vm["can_create_vm"] == true
        && matches!(
            vm["firmware"].as_str(),
            Some("embedded" | "bundled_unloaded")
        );
    assert_eq!(strict.status.code(), Some(i32::from(!passed)));
    assert_eq!(vm["boot_verified"], false);
    for name in [
        "owner_executable",
        "sandbox_scratch",
        "fuse",
        "filesystem_namespaces",
        "network_namespaces",
    ] {
        let check = &report["checks"][name];
        assert!(!check["reason"].as_str().unwrap().is_empty());
        let status = check["status"].as_str().unwrap();
        if !cfg!(target_os = "linux") && name != "owner_executable" {
            assert_eq!(status, "unsupported");
        } else {
            assert!(matches!(status, "available" | "unavailable" | "unknown"));
        }
    }
    for mode in ["host", "root", "image", "staged_bind"] {
        assert!(!report["next_steps"][mode].as_str().unwrap().is_empty());
    }
    let text = invoke(&["doctor"]);
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.find("VM (").unwrap() < text.find("@host:").unwrap(),
        "{text}"
    );
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        assert!(text.contains("pvisor run --help"), "{text}");
        assert!(!text.contains("fuse: unsupported"), "{text}");
        let help = invoke(&["run", "--help"]);
        assert!(help.status.success());
        let help = String::from_utf8(help.stdout).unwrap();
        for step in [
            "run --workspace-stage ../stage-vm --network none alpine:3.20",
            "review ../stage-vm --diff",
            "apply ../stage-vm -i --path result.txt",
            "drop -i ../stage-vm",
        ] {
            assert!(help.contains(step), "{help}");
        }
    }
    for label in [
        "CLI: ",
        "Local prerequisites only",
        "firmware",
        "@host",
        "@root",
        "IMAGE",
        ":stage",
    ] {
        assert!(text.contains(label), "{text}");
    }
    assert_eq!(temp.path().read_dir().unwrap().count(), 0);
    assert_eq!(scratch.path().read_dir().unwrap().count(), 0);
}

#[test]
#[cfg(target_os = "linux")]
fn doctor_refuses_when_all_scratch_locations_are_projected() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["doctor", "--json"])
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .env("XDG_STATE_HOME", "/tmp")
        .env("TMPDIR", dir.path())
        .env("XDG_RUNTIME_DIR", dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["checks"]["sandbox_scratch"]["status"], "unavailable");
    assert_eq!(report["host_checks_passed"], false);
    assert!(
        report["next_steps"]["host"]
            .as_str()
            .unwrap()
            .contains("TMPDIR")
    );
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn doctor_help_and_argument_errors_are_informational() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(args)
            .output()
            .unwrap()
    };
    let help = run(&["doctor", "--help"]);
    assert!(help.status.success());
    assert_eq!(help.stdout, run(&["help", "doctor"]).stdout);
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("pvisor doctor --json"));
    assert!(help.contains("Exit 0"));
    assert_eq!(run(&["doctor", "--unknown"]).status.code(), Some(125));
    assert_eq!(run(&["doctor", "alpine"]).status.code(), Some(2));
}

#[test]
fn owner_requires_non_writable_installation_ancestors() {
    let temporary = tempfile::tempdir().unwrap();
    let cellar = temporary.path().join("Cellar");
    let installation = cellar.join("pvisor/0.3.0/libexec");
    fs::create_dir_all(&installation).unwrap();
    let kernel = installation.join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let sessions = temporary.path().join("sessions");
    fs::write(
        temporary.path().join("host.toml"),
        "[run]\nexecutor = 'host'\n",
    )
    .unwrap();
    let run = || {
        Command::new(&kernel)
            .args([
                "run",
                "--config",
                "host.toml",
                "--no-agent-defaults",
                "--",
                "/bin/echo",
                "hello",
            ])
            .current_dir(temporary.path())
            .env("PVISOR_RUN_HOME", &sessions)
            .output()
            .unwrap()
    };
    for mode in [0o775, 0o777] {
        fs::set_permissions(&cellar, fs::Permissions::from_mode(mode)).unwrap();
        let doctor = Command::new(&kernel)
            .args(["doctor", "--json"])
            .env("PVISOR_RUN_HOME", &sessions)
            .output()
            .unwrap();
        assert!(doctor.status.success());
        let report: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
        let owner = &report["checks"]["owner_executable"];
        assert_eq!(owner["status"], "unavailable");
        assert!(
            owner["reason"]
                .as_str()
                .unwrap()
                .contains("unsafe owner executable ancestor")
        );
        #[cfg(target_os = "linux")]
        for probe in ["filesystem_namespaces", "network_namespaces"] {
            assert_eq!(report["checks"][probe]["status"], "unknown");
        }
        let output = run();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        for hint in [
            "unsafe owner executable ancestor",
            "no new workload",
            "owner uid",
            "mode",
            "UID mapping",
        ] {
            assert!(error.contains(hint), "{error}");
        }
        assert!(
            !sessions.exists(),
            "untrusted installation admitted a Session"
        );
    }
    fs::set_permissions(&cellar, fs::Permissions::from_mode(0o755)).unwrap();
    let output = run();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"hello\n");
}

#[test]
fn linked_frontend_dispatches_companions_from_the_real_installation() {
    use std::os::unix::fs::symlink;

    let temporary = tempfile::tempdir().unwrap();
    let installation = temporary.path().join("libexec");
    let links = temporary.path().join("bin");
    fs::create_dir(&installation).unwrap();
    fs::create_dir(&links).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), installation.join("pvisor")).unwrap();
    let kernel = links.join("pvisor");
    symlink(installation.join("pvisor"), &kernel).unwrap();
    for name in ["agent", "replay"] {
        let filename = format!("pvisor-{name}");
        let companion = installation.join(&filename);
        fs::write(&companion, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 42\n").unwrap();
        fs::set_permissions(&companion, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&companion, links.join(filename)).unwrap();
        for args in [vec![name, "--help"], vec!["help", name]] {
            let output = Command::new(&kernel).args(&args).output().unwrap();
            assert_eq!(
                output.status.code(),
                Some(42),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.stdout, b"--help\n");
        }
    }
}

#[test]
fn container_workflows_do_not_require_session_terminology() {
    for name in [
        "run", "ps", "inspect", "status", "review", "apply", "drop", "export", "rm", "spawn",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args([name, "--help"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{name}: {output:?}");
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(!help.contains("Session"), "{name}: {help}");
    }
}

#[test]
fn container_run_and_session_spawn_have_distinct_help_and_argument_contracts() {
    let temporary = tempfile::tempdir().unwrap();
    for (name, expected, absent) in [
        ("run", "--platform", "--safe"),
        ("spawn", "--safe", "--platform"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args([name, "--help"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(help.contains(expected), "{help}");
        assert!(!help.contains(absent), "{help}");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["run", "--safe", "--", "/bin/true"])
        .env("PVISOR_RUN_HOME", temporary.path().join("sessions"))
        .env("PVISOR_DOCKER_HOME", temporary.path().join("containers"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unexpected argument"));
    assert!(!temporary.path().join("sessions").exists());
    assert!(!temporary.path().join("containers").exists());
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["images", "-q"])
        .env("PVISOR_DOCKER_HOME", temporary.path().join("containers"))
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}

#[test]
fn discovery_is_inert_and_dispatch_preserves_arguments_and_exit() {
    let temporary = tempfile::tempdir().unwrap();
    let kernel = temporary.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let marker = temporary.path().join("executed");
    let plugin = temporary.path().join("pvisor-replay");
    fs::write(
        &plugin,
        format!(
            "#!/bin/sh\n: > '{}'\nprintf '%s\\n' \"$@\"\nexit 42\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&plugin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::copy(&plugin, temporary.path().join("pvisor-agent")).unwrap();
    let list = Command::new(&kernel)
        .arg("--help")
        .env("PATH", temporary.path())
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let help = String::from_utf8_lossy(&list.stdout);
    assert_eq!(command_names(&help, "Coding agents"), ["agent", "onboard"]);
    assert_eq!(command_names(&help, "Optional integrations"), ["replay"]);
    assert!(help.find("State management:").unwrap() < help.find("Optional integrations:").unwrap());
    assert!(help.find("Optional integrations:").unwrap() < help.find("Infrastructure:").unwrap());
    assert!(!help.contains("\n  extensions "), "{help}");
    assert!(!marker.exists(), "discovery executed the extension");
    let invalid = Command::new(&kernel)
        .args(["help", "replay", "missing"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("unrecognized subcommand 'missing'"));
    assert!(!marker.exists(), "invalid help started replay");
    for (args, expected) in [
        (vec!["help", "agent", "codex"], "help\ncodex\n"),
        (
            vec!["agent", "codex", "--", "--help"],
            "codex\n--\n--help\n",
        ),
        (
            vec!["agent", "delegate", "codex", "task with spaces"],
            "delegate\ncodex\ntask with spaces\n",
        ),
    ] {
        let output = Command::new(&kernel).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(42));
        assert_eq!(output.stdout, expected.as_bytes());
    }
    let output = Command::new(&kernel)
        .args(["replay", "space argument", "--literal", ""])
        .env("PATH", format!("{}:/bin", temporary.path().display()))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(42));
    assert_eq!(output.stdout, b"space argument\n--literal\n\n");
    assert!(marker.exists());
}

#[test]
fn daemon_is_builtin_and_never_executes_a_sibling() {
    let temporary = tempfile::tempdir().unwrap();
    let kernel = temporary.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let marker = temporary.path().join("executed");
    let companion = temporary.path().join("pvisor-daemon");
    fs::write(
        &companion,
        format!(
            "#!/bin/sh\n: > '{}'\nprintf '%s\\n' \"$@\"\nexit 42\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&companion, fs::Permissions::from_mode(0o755)).unwrap();
    let help = Command::new(&kernel).arg("--help").output().unwrap();
    assert!(help.status.success());
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(command_names(&text, "Infrastructure").contains(&"daemon"));
    assert!(!text.contains("Optional integrations:"));
    assert!(!text.contains("\n  replay "));
    assert!(!marker.exists());
    let state = temporary.path().join("space argument");
    for args in [
        vec!["daemon", "--help"],
        vec!["help", "daemon"],
        vec!["help", "image", "publish"],
        vec!["help", "daemon", "stop"],
        vec![
            "daemon",
            "start",
            "--memory-pool",
            "--state",
            "space argument",
            "--help",
        ],
        vec!["image", "publish", "--help"],
    ] {
        let output = Command::new(&kernel)
            .args(&args)
            .current_dir(temporary.path())
            .env("PVISOR_DAEMON_HOME", &state)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(!output.stdout.is_empty());
    }
    for command in ["status", "stop"] {
        let output = Command::new(&kernel)
            .args(["daemon", command, "--state"])
            .arg(&state)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert_ne!(output.status.code(), Some(42));
    }
    assert!(!marker.exists() && !state.exists());
}

fn assert_rejected_without_storage(args: &[&str], code: i32, diagnostic: &str) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(args)
        .current_dir(root)
        .env("HOME", root)
        .env("PVISOR_DAEMON_HOME", root.join("daemon"))
        .env("PVISOR_IMAGE_STORE", root.join("images"))
        .env("PVISOR_DOCKER_HOME", root.join("docker"))
        .env("PVISOR_RUN_HOME", root.join("runs"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
    assert!(output.stdout.is_empty(), "{args:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.starts_with(diagnostic), "{args:?}: {error}");
    assert!(root.read_dir().unwrap().next().is_none(), "{args:?}");
}

#[test]
fn unknown_daemon_and_image_arguments_leave_storage_untouched() {
    for name in ["serve", "image"] {
        assert_rejected_without_storage(
            &["daemon", name, "--help"],
            2,
            &format!("error: unrecognized subcommand '{name}'"),
        );
    }
    assert_rejected_without_storage(
        &["image", "prepare", "--name", "base", "--image", "ubuntu"],
        2,
        "error: unknown command: pvisor image prepare",
    );
    assert_rejected_without_storage(
        &["daemon", "start", "--cache"],
        125,
        "error: unexpected argument '--cache'",
    );
    assert_rejected_without_storage(
        &["daemon", "start", "--sandbox", "--cgroup-root", "/groups"],
        125,
        "error: unexpected argument '--sandbox'",
    );
}

#[test]
fn retired_catalog_selection_cannot_read_or_create_a_store() {
    for args in [
        &["pull", "test"][..],
        &["push", "test"],
        &["inspect", "test"],
        &["images"],
        &["image", "pull", "test"],
        &["image", "push", "test"],
        &["image", "ls"],
        &["image", "inspect", "test"],
        &["image", "publish", "test", "--to", "file:///unused"],
        &[
            "daemon",
            "start",
            "--sandbox-server",
            "--sandbox-image",
            "test",
            "--cgroup-root",
            "/groups",
        ],
    ] {
        assert_rejected_without_storage(
            &[args, &["--images-dir", "retired"]].concat(),
            125,
            if args[0] == "daemon" {
                "error: unexpected argument '--images-dir'"
            } else {
                "error: unknown flag: --images-dir"
            },
        );
    }
}

#[test]
fn daemon_help_lists_only_lifecycle_commands_and_selects_services_at_start() {
    let help = |command: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .arg("daemon")
            .args(command)
            .arg("--help")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let overview = help(&[]);
    assert_eq!(
        command_names(&overview, "Available Commands"),
        ["start", "status", "stop"]
    );
    for internal in [
        "cache-worker",
        "native-supervisor",
        "resolve-memory-pool",
        "user-service",
    ] {
        assert!(!overview.contains(internal), "{overview}");
    }
    let start = help(&["start"]);
    for flag in [
        "--cache-server",
        "--pressure-server",
        "--sandbox-server",
        "--memory-pool",
    ] {
        assert!(start.contains(flag), "{start}");
    }
    assert!(!start.contains("--warm-pool"), "{start}");
    for name in ["start", "status", "stop"] {
        let text = help(&[name]);
        assert!(text.contains("Absolute private manager directory"));
        assert!(!text.contains("--state .pvisor"));
    }
    assert!(start.contains("--pressure-config pressure.json"));
}

fn pool_endpoint(root: &std::path::Path) -> std::os::unix::net::UnixListener {
    let socket = root.join("control.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600)).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn wait_for_resolver(
    listener: &std::os::unix::net::UnixListener,
    child: &mut std::process::Child,
) -> std::os::unix::net::UnixStream {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let request: serde_json::Value =
                    pvisor::host_transport::read_host_frame_sync(&mut stream).unwrap();
                assert_eq!(request["operation"], "status");
                assert_eq!(request["protocol"], 1);
                // The resolver is a child of the frontend, not the Session owner.
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_io()
                    .build()
                    .unwrap();
                let _guard = runtime.enter();
                let cloned = stream.try_clone().unwrap();
                cloned.set_nonblocking(true).unwrap();
                let resolver = tokio::net::UnixStream::from_std(cloned)
                    .unwrap()
                    .peer_cred()
                    .unwrap()
                    .pid()
                    .unwrap();
                stream.set_nonblocking(false).unwrap();
                let ps = Command::new("ps")
                    .args(["-p", &resolver.to_string(), "-o", "ppid="])
                    .output()
                    .unwrap();
                assert_eq!(
                    String::from_utf8_lossy(&ps.stdout).trim(),
                    child.id().to_string()
                );
                return stream;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => panic!("accept resolver: {e}"),
        }
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            use std::io::Read;
            let mut error = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut error)
                .unwrap();
            panic!("resolver did not connect: {error}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn automatic_pool_selection_reaches_daemon_for_sessions_and_containers_and_propagates_errors() {
    let temporary = tempfile::tempdir().unwrap();
    let kernel = temporary.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let state = temporary.path().canonicalize().unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let listener = pool_endpoint(&state);
    for args in [
        vec!["run", "--memory-pool", "auto", "unused-image"],
        vec!["run", "-M", "unused-image"],
        vec!["spawn", "--vm", "-M", "--rootfs", "/", "--", "/bin/true"],
        vec![
            "spawn",
            "--vm",
            "--vm-memory-pool",
            "auto",
            "--rootfs",
            "/",
            "--",
            "/bin/true",
        ],
    ] {
        let mut child = Command::new(&kernel)
            .args(args)
            .env("PVISOR_DAEMON_HOME", &state)
            .env("PVISOR_DOCKER_HOME", temporary.path().join("containers"))
            .env("PVISOR_RUN_HOME", temporary.path().join("sessions"))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut resolver = wait_for_resolver(&listener, &mut child);
        pvisor::host_transport::write_host_frame_sync(
            &mut resolver,
            &serde_json::json!({"Err":"pool-unavailable-canary"}),
        )
        .unwrap();
        drop(resolver);
        let output = child.wait_with_output().unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("pool-unavailable-canary"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    // Explicit sockets must fail closed without starting an owner.
    let socket = temporary.path().join("missing.sock");
    let output = Command::new(&kernel)
        .args(["run", "--memory-pool"])
        .arg(socket)
        .arg("unused-image")
        .env("PVISOR_DAEMON_HOME", &state)
        .env("PVISOR_DOCKER_HOME", temporary.path().join("containers"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let output = Command::new(&kernel)
        .args(["images", "-q"])
        .env("PVISOR_DAEMON_HOME", &state)
        .env("PVISOR_DOCKER_HOME", temporary.path().join("containers"))
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn session_pool_startup_remains_cancellable_while_the_resolver_waits() {
    use std::time::{Duration, Instant};
    let temporary = tempfile::tempdir().unwrap();
    let binary = temporary.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &binary).unwrap();
    let state = temporary.path().canonicalize().unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let listener = pool_endpoint(&state);
    let mut child = Command::new(binary)
        .env("PVISOR_DAEMON_HOME", &state)
        .args(["spawn", "--vm", "-M", "--rootfs", "/", "--", "/bin/true"])
        .env("PVISOR_RUN_HOME", temporary.path().join("sessions"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let resolver = wait_for_resolver(&listener, &mut child);
    // The child is still ours and has not been reaped, so its PID cannot recycle.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut finished = false;
    while Instant::now() < deadline {
        if child.try_wait().unwrap().is_some() {
            finished = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !finished {
        let _ = child.kill();
    }
    drop(resolver);
    let output = child.wait_with_output().unwrap();
    assert!(finished, "cancellation waited for resolver startup");
    assert_eq!(
        output.status.code(),
        Some(130),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn command_names<'a>(help: &'a str, heading: &str) -> Vec<&'a str> {
    let (_, commands) = help.split_once(&format!("\n{heading}:\n")).expect(help);
    let (commands, _) = commands.split_once("\n\n").expect(help);
    let names: Vec<_> = commands
        .lines()
        .map(|line| {
            let mut fields = line.split_whitespace();
            let name = fields.next().expect(help);
            assert!(
                fields.next().is_some(),
                "missing description for {name}: {help}"
            );
            name
        })
        .collect();
    if heading != "Common Commands" {
        assert!(names.windows(2).all(|pair| pair[0] < pair[1]), "{help}");
    }
    names
}

#[test]
fn help_exposes_aliases_examples_and_sorted_long_options() {
    let invoke = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    for (group, action, aliases) in [
        ("container", "ls", "list, ps"),
        ("container", "rm", "remove"),
        ("image", "ls", "list"),
        ("image", "push", "publish"),
        ("image", "rm", "remove"),
        ("network", "ls", "list"),
        ("network", "rm", "remove"),
        ("volume", "ls", "list"),
        ("volume", "rm", "remove"),
    ] {
        let group_help = invoke(&[group, "--help"]);
        assert!(
            group_help.lines().any(|line| line
                .trim_start()
                .starts_with(&format!("{action} ({aliases}) "))),
            "{group_help}"
        );
        assert!(!group_help.contains("[aliases:"));
        let help = invoke(&[group, action, "--help"]);
        let mut names = vec![format!("pvisor {group} {action}")];
        names.extend(
            aliases
                .split(", ")
                .map(|alias| format!("pvisor {group} {alias}")),
        );
        let short = match (group, action) {
            ("container", "ls") => Some("ps"),
            ("container", "rm") => Some("rm"),
            ("image", "ls") => Some("images"),
            ("image", "push") => Some("push"),
            ("image", "rm") => Some("rmi"),
            _ => None,
        };
        if let Some(short) = short {
            names.push(format!("pvisor {short}"));
            assert!(invoke(&[short, "--help"]).contains(&names.join(", ")));
        }
        assert!(help.contains(&format!("\nAliases:\n  {}\n", names.join(", "))));
        assert!(help.contains(&format!("\nExamples:\n  pvisor {group} {action}")));
        for alias in aliases.split(", ") {
            assert_eq!(invoke(&["help", group, alias]), help);
        }
    }
    assert_eq!(
        invoke(&["help", "container", "run", "--help"]),
        invoke(&["container", "run", "--help"])
    );
    assert_eq!(
        invoke(&["--help", "container", "run"]),
        invoke(&["container", "run", "--help"])
    );
    let help = invoke(&["run", "--help"]);
    assert!(help.find("Usage:").unwrap() < help.find("live host root").unwrap());
    assert!(help.contains(":stage requires Linux"));
    assert!(help.contains("[aliases: --net]"));
    let options: Vec<_> = help
        .split_once("\nOptions:\n")
        .unwrap()
        .1
        .lines()
        .take_while(|line| line.is_empty() || line.starts_with(' '))
        .filter(|line| line.trim_start().starts_with('-'))
        .filter_map(|line| line.split_whitespace().find(|s| s.starts_with("--")))
        .collect();
    assert!(options.contains(&"--workdir") && options.contains(&"--help"));
    assert!(options.windows(2).all(|p| p[0] < p[1]), "{options:?}");
    assert_eq!(invoke(&["help", "--help"]), invoke(&["help", "help"]));
    assert_eq!(
        invoke(&["container", "help", "--help"]),
        invoke(&["help", "container", "help"])
    );
}

#[test]
fn lazy_image_help_keeps_publication_and_catalog_workflows_visible() {
    let help = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let group = help(&["image", "--help"]);
    assert!(group.lines().all(|line| line.len() < 80), "{group}");
    assert!(!group.contains("\n\n\n"), "{group}");
    assert!(group.contains("pinned lazy image") && !group.contains("--feature"));
    assert!(group.contains("pvisor image publish alpine:3.20 --to file:///tmp/p"));
    assert!(group.contains("pvisor image pull alpine:lazy --from \"$SOURCE\""));
    for prefix in [vec![], vec!["image"]] {
        let pull = help(&[prefix.as_slice(), &["pull", "--help"]].concat());
        let push = help(&[prefix.as_slice(), &["push", "--help"]].concat());
        assert!(pull.contains("on-demand file reads"));
        assert!(pull.contains("--from \"$SOURCE\" --refresh"));
        assert!(!pull.contains("--images-dir") && !push.contains("--images-dir"));
        assert!(push.contains("<IMAGE> --to <URI>"));
        assert!(push.contains("source, image_handle, digest and platform"));
    }
    let inspect = help(&["image", "inspect", "--help"]);
    assert!(inspect.contains("{{.Pvisor.Source}}"));
    assert!(!inspect.contains("--images-dir") && !inspect.contains("--files"));
    assert!(help(&["inspect", "--help"]).contains("--files"));
    assert!(!help(&["container", "inspect", "--help"]).contains("--files"));
    assert!(!help(&["container", "kill", "--help"]).contains("--session"));
    assert!(!help(&["container", "exec", "--help"]).contains("--session"));
    assert!(!help(&["container", "run", "--help"]).contains("--session"));
    for name in ["run", "kill", "exec"] {
        assert!(!help(&[name, "--help"]).contains("--session"));
    }
    assert!(help(&["run", "--help"]).contains("--config"));
    assert!(help(&["image", "publish", "--help"]).contains("<IMAGE> --to <URI>"));
}

#[test]
fn unknown_flags_and_invalid_values_have_distinct_exit_codes() {
    for (args, expected) in [
        (vec!["ps", "--unknown"], 125),
        (vec!["volume", "list", "-Z"], 125),
        (vec!["help", "--unknown"], 125),
        (vec!["container", "stop", "-t", "-2", "web"], 2),
        (vec!["logs"], 2),
        (vec!["logs", "one", "two"], 2),
        (vec!["help", "container", "unknown"], 2),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(expected), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn command_groups_have_sorted_descriptions_and_matching_help_routes() {
    for (group, expected) in [
        ("builder", "help prune"),
        (
            "checkpoint",
            "create delete gc help import-base list show verify verify-base",
        ),
        (
            "compose",
            "build config down exec help logs port ps pull restart run start stop up",
        ),
        (
            "container",
            "attach branch cp exec exists export help inspect kill logs ls offload port restart resume rm run start stop wait",
        ),
        (
            "image",
            "build df exists help inspect ls owners prune prune-staging pull push rm stats tag untag verify",
        ),
        ("network", "create help inspect ls rm"),
        ("system", "help info"),
        ("volume", "create help inspect ls rm"),
    ] {
        let read = |args: [&str; 2]| {
            let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success() && output.stderr.is_empty(),
                "{output:?}"
            );
            String::from_utf8(output.stdout).unwrap()
        };
        let help = read([group, "--help"]);
        assert_eq!(help, read(["help", group]));
        let heading = if group == "checkpoint" {
            assert!(
                help.contains("Usage:\n  pvisor checkpoint <COMMAND>"),
                "{help}"
            );
            "Available Commands"
        } else {
            let options = if group == "compose" { " [OPTIONS]" } else { "" };
            assert!(
                help.starts_with(&format!("Usage:  pvisor {group}{options} COMMAND\n")),
                "{help}"
            );
            assert!(help.contains(&format!("Run 'pvisor {group} COMMAND --help'")));
            let bare = Command::new(env!("CARGO_BIN_EXE_pvisor"))
                .arg(group)
                .output()
                .unwrap();
            assert!(bare.status.success() && bare.stdout.is_empty(), "{bare:?}");
            assert_eq!(bare.stderr, help.as_bytes(), "{group}");
            "Commands"
        };
        assert_eq!(help.contains("\nOptions:\n"), group == "compose", "{help}");
        assert_eq!(command_names(&help, heading).join(" "), expected, "{group}");
    }
}

#[test]
fn kernel_help_discovers_commands() {
    let installation = tempfile::tempdir().unwrap();
    let kernel = installation.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let output = Command::new(&kernel).env("PATH", "").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(!help.contains("\n  env "));
    assert!(help.contains("Run containers and agents in independent environments"));
    assert!(output.stderr.is_empty());
    assert!(!help.contains("--vm-"), "{help}");
    assert!(help.starts_with("Usage:  pvisor [OPTIONS] COMMAND\n"));
    assert!(
        help.find("pvisor doctor --check-vm").unwrap() < help.find("Common Commands:").unwrap()
    );
    assert!(help.contains("pvisor run --rm --network none alpine:3.20 echo hello"));
    assert!(help.contains("pvisor onboard --demo"));
    assert!(help.contains("-v, --version") && help.contains("--capabilities"));
    assert_eq!(
        command_names(&help, "Common Commands").join(" "),
        "run exec ps build pull images version info"
    );
    assert_eq!(
        command_names(&help, "Management Commands").join(" "),
        "builder compose container image network system volume"
    );
    assert_eq!(
        command_names(&help, "Commands").join(" "),
        "attach cp export help inspect kill logs port push restart rm rmi start stop tag untag wait"
    );
    assert_eq!(command_names(&help, "Coding agents"), ["onboard"]);
    assert_eq!(
        command_names(&help, "Core changes"),
        ["apply", "drop", "history", "review"]
    );
    assert_eq!(
        command_names(&help, "State management"),
        ["checkpoint", "fork", "resume", "status", "suspend"]
    );
    if help.contains("Optional integrations:") {
        assert_eq!(command_names(&help, "Optional integrations"), ["replay"]);
    }
    assert_eq!(command_names(&help, "Infrastructure"), ["daemon", "doctor"]);
    assert!(!help.contains("Legacy entry points") && !help.contains("spawn"));
    let positions = [
        "Common Commands:",
        "Management Commands:",
        "\nCommands:",
        "Coding agents:",
        "Core changes:",
        "State management:",
        "Infrastructure:",
        "Global Options:",
        "Examples:",
    ]
    .map(|heading| help.find(heading).expect(&help));
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{help}");
    for name in ["memory-pool", "cache"] {
        assert!(!help.contains(&format!("\n  {name} ")), "{help}");
    }
    for heading in [
        "Available Commands:",
        "Tools:",
        "Changes:",
        "Checkpoints:",
        "Sessions:",
        "Filesystems:",
        "Services:",
        "Trajectories:",
    ] {
        assert!(!help.contains(heading), "{help}");
    }
    for args in [vec!["--help"], vec!["-h"], vec!["help"]] {
        let output = Command::new(&kernel).args(args).output().unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty(), "{:?}", output.stderr);
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(text, help);
    }
}

#[test]
fn explicit_spawn_executes_a_task() {
    for option in ["--gateway-stream-markdown", "--unknown-pvisor-option"] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(["spawn", option, "--", "/bin/true"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(125));
        assert!(String::from_utf8_lossy(&output.stderr).contains("unexpected argument"));
    }

    let help_command = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["help", "help"])
        .output()
        .unwrap();
    assert!(help_command.status.success());
    assert!(String::from_utf8_lossy(&help_command.stdout).contains("Usage: pvisor help"));

    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["spawn", "--", "/bin/sh", "-c", "printf kernel-dispatched"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("kernel-dispatched"));
}

#[test]
fn explicit_host_execution_remains_available() {
    let temporary = tempfile::tempdir().unwrap();
    let kernel = temporary.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let config = temporary.path().join("host.toml");
    fs::write(&config, "[run]\nexecutor = 'host'\n").unwrap();
    let output = Command::new(&kernel)
        .args(["run", "--config"])
        .arg(config)
        .args([
            "--no-agent-defaults",
            "--",
            "/bin/sh",
            "-c",
            "printf explicit-workload",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("explicit-workload"));
}

#[test]
fn isolated_core_keeps_session_commands_and_runs_without_extensions() {
    let temporary = tempfile::tempdir().unwrap();
    let kernel = temporary.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let output = Command::new(&kernel)
        .env("PATH", temporary.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    for name in [
        "daemon", "run", "build", "status", "kill", "pull", "images", "rmi", "exec", "ps", "start",
        "stop", "rm", "logs", "inspect", "fork", "apply", "drop", "help", "push",
    ] {
        assert!(help.contains(&format!("\n  {name} ")), "{help}");
    }
    for name in ["env", "memory-pool", "tui", "replay", "cache", "spawn"] {
        assert!(!help.contains(&format!("\n  {name} ")), "{help}");
    }
    let config = temporary.path().join("host.toml");
    fs::write(&config, "[run]\nexecutor = 'host'\n").unwrap();
    let output = Command::new(&kernel)
        .args(["run", "--config"])
        .arg(config)
        .args(["--", "/bin/sh", "-c", "printf standalone-kernel"])
        .env("PATH", temporary.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("standalone-kernel"));
    let marker = temporary.path().join("shadowed");
    let plugin = temporary.path().join("pvisor-status");
    fs::write(
        &plugin,
        format!("#!/bin/sh\n: > '{}'\nexit 42\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&plugin, fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new(&kernel)
        .args(["status", "--help"])
        .env("PATH", temporary.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!marker.exists(), "extension shadowed a core command");
}

#[test]
fn path_cannot_supply_companions_and_unknown_commands_are_not_discovered() {
    let installation = tempfile::tempdir().unwrap();
    let untrusted = tempfile::tempdir().unwrap();
    let kernel = installation.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let invoke = |args: &[&str]| {
        Command::new(&kernel)
            .current_dir(installation.path())
            .env("HOME", installation.path())
            .env("PVISOR_RUN_HOME", installation.path().join("runs"))
            .env("PATH", untrusted.path())
            .args(args)
            .output()
            .unwrap()
    };
    let unknown = ["probe", "cache", "memory-pool", "cluster", "worker"];
    for name in ["agent", "replay", "tui"].into_iter().chain(unknown) {
        let file = format!("pvisor-{name}");
        let path = untrusted.path().join(&file);
        fs::write(&path, "#!/bin/sh\n: > executed\nexit 42\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        if unknown.contains(&name) {
            fs::copy(path, installation.path().join(file)).unwrap();
        }
    }
    for args in [["help", "replay"], ["help", "agent"], ["agent", "codex"]] {
        let output = invoke(&args);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("companion is not installed"));
    }
    for args in [
        ["help", "tui"],
        ["help", "probe"],
        ["help", "cache"],
        ["cache", "--help"],
        ["help", "memory-pool"],
        ["memory-pool", "--help"],
    ] {
        let output = invoke(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(
            diagnostic.contains("unknown command: pvisor "),
            "{diagnostic}"
        );
        assert!(diagnostic.contains("Run 'pvisor --help'"), "{diagnostic}");
    }
    for args in [&[][..], &["--help"], &["-h"], &["help"]] {
        let output = invoke(args);
        assert!(output.status.success());
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(!help.contains("Extensions:"), "{help}");
        for name in ["tui", "extensions"].into_iter().chain(unknown) {
            assert!(!help.contains(&format!("\n  {name} ")), "{help}");
        }
    }
    assert!(!installation.path().join("runs").exists());
    assert!(!installation.path().join("executed").exists());
}

#[test]
fn unregistered_names_fail_closed_and_explicit_spawn_preserves_workload_arguments() {
    let temporary = tempfile::tempdir().unwrap();
    let kernel = temporary.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    for name in [
        "docker",
        "snapshot",
        "extensions",
        "cluster",
        "worker",
        "memory-pool",
        "env",
        "ir",
        "trace",
        "session",
    ] {
        let workload = temporary.path().join(name);
        fs::write(&workload, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 42\n").unwrap();
        fs::set_permissions(&workload, fs::Permissions::from_mode(0o755)).unwrap();
        let root = tempfile::tempdir().unwrap();
        let invoke = |args: &[&str]| {
            Command::new(&kernel)
                .args(args)
                .current_dir(root.path())
                .env("HOME", root.path())
                .env("PVISOR_RUN_HOME", root.path().join("runs"))
                .env("PATH", temporary.path())
                .output()
                .unwrap()
        };
        let output = invoke(&[name, "space argument", "--literal", ""]);
        assert_eq!(output.status.code(), Some(2), "{name}: {output:?}");
        assert!(output.stdout.is_empty(), "{name}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains(&format!("unknown command: pvisor {name}")),
            "{error}"
        );
        assert!(root.path().read_dir().unwrap().next().is_none(), "{name}");
        let output = invoke(&["spawn", name, "space argument", "--literal", ""]);
        assert_eq!(output.status.code(), Some(42), "{name}: {output:?}");
        assert_eq!(output.stdout, b"space argument\n--literal\n\n", "{name}");
    }
}
