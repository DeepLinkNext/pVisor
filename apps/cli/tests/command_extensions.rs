//! First-party discovery is inert; dispatch preserves argv and exit.
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn doctor_reports_local_evidence_without_creating_a_store_or_task() {
    let temp = tempfile::tempdir().unwrap();
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(args)
            .current_dir(temp.path())
            .env("PATH", "")
            .env("HOME", temp.path())
            .env("TMPDIR", temp.path())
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
        assert!(text.contains("pvisor help spawn"), "{text}");
        assert!(!text.contains("fuse: unsupported"), "{text}");
        let help = invoke(&["help", "spawn"]);
        assert!(help.status.success());
        let help = String::from_utf8(help.stdout).unwrap();
        for step in [
            "spawn --vm --rootfs image=alpine:3.20 --stage ../stage-vm --overlaynet off",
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
}

#[test]
#[cfg(target_os = "linux")]
fn doctor_refuses_when_all_scratch_locations_are_projected() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["doctor", "--json"])
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", "/tmp")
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
    let run = || {
        Command::new(&kernel)
            .args(["spawn", "--executor", "host", "--", "/bin/echo", "hello"])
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
    {
        let name = "replay";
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

#[test]
fn retired_daemon_and_upstream_guest_entries_fail_before_creating_state() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    for args in [
        &["daemon", "pressure-request", "--help"][..],
        &["daemon", "pressure-serve", "--help"],
        &["daemon", "serve", "--help"],
        &["daemon", "protocol"],
        &["daemon", "registry", "--help"],
        &["daemon", "prepare-image", "--help"],
        &["daemon", "start", "--cache"],
        &["daemon", "start", "--sandbox", "--cgroup-root", "/groups"],
        &["image", "registry", "list"],
        &["image", "registry", "--help"],
        &[
            "image",
            "publish",
            "old",
            "--images-dir",
            "legacy",
            "--to",
            "file:///unused",
        ],
        &["image", "prepare", "--help"],
        &["image", "prepare", "--name", "base", "--image", "ubuntu"],
        &["image", "prepare", "--execd", "old", "--help"],
        &["image", "prepare", "--envd", "old", "--help"],
        &["image", "prepare", "--envd-version", "0.10.2", "--help"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(args)
            .current_dir(temp.path())
            .env("PVISOR_DAEMON_HOME", &state)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains(args[if args[1] == "start" { 2 } else { 1 }]),
            "{args:?}: {output:?}"
        );
        assert!(!state.exists());
        assert!(!temp.path().join(".pvisor").exists());
    }
}

#[test]
fn retired_catalog_selection_cannot_read_or_create_a_store() {
    let tmp = tempfile::tempdir().unwrap();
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
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(tmp.path())
            .env("PVISOR_DOCKER_HOME", tmp.path().join("docker"))
            .env("PVISOR_DAEMON_HOME", tmp.path().join("daemon"))
            .env("PVISOR_IMAGE_STORE", tmp.path().join("pool"))
            .args(args)
            .args(["--images-dir", "retired"])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("--images-dir"),
            "{args:?}: {output:?}"
        );
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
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
        "pressure-serve ",
        "daemon serve",
        "prepare-image",
        "pressure-request",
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
    let (_, commands) = help.split_once(&format!("{heading}:\n")).expect(help);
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
    assert!(names.windows(2).all(|pair| pair[0] < pair[1]), "{help}");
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
        assert!(help.contains(&format!("\nAliases:\n  {aliases}\n")));
        assert!(help.contains(&format!("\nExamples:\n  pvisor {group} {action}")));
        for alias in aliases.split(", ") {
            assert_eq!(invoke(&["help", group, alias]), help);
        }
    }
    assert_eq!(
        invoke(&["help", "container", "run", "--help"]),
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
    assert!(help(&["kill", "--help"]).contains("--session"));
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
            "build config down exec help logs ps pull start stop up",
        ),
        (
            "container",
            "branch cp exec help inspect kill logs ls offload restart resume rm run start stop wait",
        ),
        (
            "image",
            "build df help inspect ls prune prune-staging publish pull push rm stats verify",
        ),
        ("network", "create help inspect ls rm"),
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
        let options = if group == "compose" { " [OPTIONS]" } else { "" };
        assert!(
            help.contains(&format!("Usage:\n  pvisor {group}{options} <COMMAND>")),
            "{help}"
        );
        assert_eq!(help.contains("\nOptions:\n"), group == "compose", "{help}");
        assert_eq!(
            command_names(&help, "Available Commands").join(" "),
            expected,
            "{group}"
        );
    }
}

#[test]
fn kernel_help_discovers_commands_and_explicit_spawn_executes_a_task() {
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(!help.contains("\n  env "));
    assert!(help.contains("Run containers and agents in independent environments"));
    assert!(output.stderr.is_empty());
    assert!(!help.contains("--vm-"), "{help}");
    let docker = command_names(&help, "Docker-compatible Commands");
    assert_eq!(
        docker.join(" "),
        "build builder compose container cp exec export help image images inspect kill logs network ps pull push restart rm rmi run start stop volume wait"
    );
    assert_eq!(
        command_names(&help, "Core changes"),
        ["apply", "drop", "review"]
    );
    assert_eq!(
        command_names(&help, "State management"),
        ["checkpoint", "fork", "resume", "status", "suspend"]
    );
    if help.contains("Optional integrations:") {
        assert_eq!(command_names(&help, "Optional integrations"), ["replay"]);
    }
    assert_eq!(command_names(&help, "Infrastructure"), ["daemon", "doctor"]);
    assert_eq!(command_names(&help, "Legacy entry points"), ["spawn"]);
    let positions = [
        "Docker-compatible Commands:",
        "Core changes:",
        "State management:",
        "Infrastructure:",
        "Legacy entry points:",
        "Options:",
        "Examples:",
    ]
    .map(|heading| help.find(heading).expect(&help));
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{help}");
    for name in ["service", "memory-pool", "cache"] {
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
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty(), "{:?}", output.stderr);
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(text, help);
    }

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
fn retired_services_have_no_aliases_or_help_forwarding() {
    let temporary = tempfile::tempdir().unwrap();
    let kernel = temporary.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let marker = temporary.path().join("executed");
    for name in ["service", "memory-pool", "cluster", "worker"] {
        let companion = temporary.path().join(format!("pvisor-{name}"));
        fs::write(
            &companion,
            format!("#!/bin/sh\n: > '{}'\nexit 42\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(companion, fs::Permissions::from_mode(0o755)).unwrap();
    }
    // A PATH workload named service must not turn a retired command into a Session.
    let workload = temporary.path().join("service");
    fs::write(
        &workload,
        format!("#!/bin/sh\n: > '{}'\nexit 42\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(workload, fs::Permissions::from_mode(0o755)).unwrap();
    for args in [vec![], vec!["--help"], vec!["-h"], vec!["help"]] {
        let output = Command::new(&kernel).args(args).output().unwrap();
        assert!(output.status.success());
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(!help.contains("Extensions:"), "{help}");
        for name in ["service", "memory-pool", "cluster", "worker"] {
            assert!(!help.contains(&format!("\n  {name} ")), "{help}");
        }
    }
    let mut retired = vec![
        vec!["service"],
        vec!["service", "--help"],
        vec!["service", "-h"],
        vec!["help", "service"],
    ];
    for name in [
        "run",
        "status",
        "restart",
        "stop",
        "node",
        "daemon",
        "cache",
        "memory-pool",
        "cluster",
        "worker",
    ] {
        retired.push(vec!["service", name]);
        retired.push(vec!["service", name, "--help"]);
        retired.push(vec!["help", "service", name, "submit"]);
    }
    for args in retired {
        let output = Command::new(&kernel)
            .args(&args)
            .env("PATH", temporary.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("`pvisor service` has been retired")
        );
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    for name in ["memory-pool"] {
        for args in [vec!["help", name], vec![name, "--help"]] {
            let output = Command::new(&kernel)
                .args(&args)
                .env("PATH", temporary.path())
                .output()
                .unwrap();
            if args[0] == "help" {
                assert!(!output.status.success(), "{args:?}");
            }
            assert_ne!(output.status.code(), Some(42), "{args:?}");
        }
    }
    assert!(
        !marker.exists(),
        "a retired route executed a companion or workload"
    );
}

#[test]
fn explicit_host_execution_remains_available() {
    let temporary = tempfile::tempdir().unwrap();
    let kernel = temporary.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let output = Command::new(&kernel)
        .args([
            "spawn",
            "--executor",
            "host",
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
fn retired_cache_command_is_rejected() {
    for args in [["cache", "--help"], ["help", "cache"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("unrecognized subcommand"));
    }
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
        "daemon", "run", "build", "spawn", "status", "kill", "pull", "images", "rmi", "exec", "ps",
        "start", "stop", "rm", "logs", "inspect", "fork", "apply", "drop", "help",
    ] {
        assert!(help.contains(&format!("\n  {name} ")), "{help}");
    }
    for name in ["env", "service", "memory-pool", "tui", "replay", "cache"] {
        assert!(!help.contains(&format!("\n  {name} ")), "{help}");
    }
    let output = Command::new(&kernel)
        .args(["spawn", "/bin/sh", "-c", "printf standalone-kernel"])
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
    for name in ["replay", "tui", "probe"] {
        let path = untrusted.path().join(format!("pvisor-{name}"));
        fs::write(&path, "#!/bin/sh\nexit 42\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        let output = Command::new(&kernel)
            .args(["help", name])
            .env("PATH", untrusted.path())
            .output()
            .unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        if name == "replay" {
            assert!(error.contains("companion is not installed"), "{error}");
        } else {
            assert!(!error.contains("was removed"), "{error}");
        }
    }
    fs::copy(
        untrusted.path().join("pvisor-probe"),
        installation.path().join("pvisor-probe"),
    )
    .unwrap();
    let output = Command::new(&kernel).arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    for name in ["tui", "probe", "extensions"] {
        assert!(!help.contains(&format!("\n  {name} ")), "{help}");
    }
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
        let output = Command::new(&kernel)
            .args([name, "space argument", "--literal", ""])
            .env("PATH", temporary.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(2),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty(), "{name}");
        let output = Command::new(&kernel)
            .args(["spawn", name, "space argument", "--literal", ""])
            .current_dir(temporary.path())
            .env("PVISOR_RUN_HOME", temporary.path().join("runs"))
            .env("PATH", temporary.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(42), "{name}: {output:?}");
        assert_eq!(output.stdout, b"space argument\n--literal\n\n", "{name}");
    }
}
