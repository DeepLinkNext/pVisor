use std::{net::TcpListener, process::Command};

use pvisor::{ExecutionBundle, SessionConfig};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn only_run_dir(run_home: &std::path::Path) -> std::path::PathBuf {
    let runs = std::fs::read_dir(run_home)
        .expect("list Run Home")
        .map(|entry| entry.expect("read Run Home entry").path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("run-"))
        })
        .collect::<Vec<_>>();
    assert_eq!(runs.len(), 1, "expected exactly one Run directory");
    runs.into_iter().next().unwrap()
}

#[test]
#[cfg(unix)]
fn result_file_exports_plain_run_result_for_ordinary_spawn() {
    for (exit_code, destination) in [(0, "result.json"), (7, "new-parent/result.json")] {
        let temporary = tempfile::tempdir().unwrap();
        let runs = temporary.path().join("runs");
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(temporary.path())
            .env("HOME", temporary.path())
            .env("XDG_CONFIG_HOME", temporary.path().join("config"))
            .env("PVISOR_RUN_HOME", &runs)
            .args([
                "spawn",
                "--no-agent-defaults",
                "--filesystem",
                "host",
                "--overlaynet",
                "off",
                "--stdio",
                "capture",
                "--result-file",
                destination,
                "--",
                "/bin/sh",
                "-c",
                "printf 'once\\n' >> effects; printf 'stdout\\n'; printf 'stderr\\n' >&2; exit \"$1\"",
                "result-fixture",
            ])
            .arg(exit_code.to_string())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(exit_code),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result_path = temporary.path().join(destination);
        let result: pvisor_core::ExecutionResult = serde_json::from_slice(
            &std::fs::read(&result_path).expect("ordinary spawn must publish its requested result"),
        )
        .expect("ordinary result-file contains a plain Core ExecutionResult");
        let run = only_run_dir(&runs);
        let record = pvisor::ExecutionRecord::read(&run).unwrap();
        let bundle = ExecutionBundle::read(&run).unwrap();
        assert!(run.join("completion.json").is_file());
        assert_eq!(result.session_id.as_str(), record.session_id);
        assert_eq!(result.session_id.as_str(), bundle.execution.session_id);
        assert_eq!(result.execution_id.as_str(), bundle.execution.execution_id);
        assert_eq!(result.state, bundle.execution.state);
        assert_eq!(
            result.state,
            if exit_code == 0 {
                pvisor_core::ExecutionState::Completed
            } else {
                pvisor_core::ExecutionState::Failed
            }
        );
        assert_eq!(result.exit_code, Some(exit_code));
        assert_eq!(result.exit_code, bundle.execution.exit_code);
        assert_eq!(result.output.stdout.as_deref(), Some("stdout\n"));
        assert_eq!(result.output.stderr.as_deref(), Some("stderr\n"));
        assert_eq!(
            std::fs::read(temporary.path().join("effects")).unwrap(),
            b"once\n"
        );
        assert_eq!(
            std::fs::metadata(result_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
#[cfg(unix)]
fn result_file_write_failure_preserves_completed_workload() {
    let temporary = tempfile::tempdir().unwrap();
    let runs = temporary.path().join("runs");
    let blocked_parent = temporary.path().join("blocked-parent");
    std::fs::write(&blocked_parent, b"existing file\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .current_dir(temporary.path())
        .env("HOME", temporary.path())
        .env("XDG_CONFIG_HOME", temporary.path().join("config"))
        .env("PVISOR_RUN_HOME", &runs)
        .args([
            "spawn",
            "--no-agent-defaults",
            "--filesystem",
            "host",
            "--overlaynet",
            "off",
            "--result-file",
            "blocked-parent/result.json",
            "--",
            "/bin/sh",
            "-c",
            "printf 'once\\n' >> effects",
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "result publication must fail after the workload completes: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let run = only_run_dir(&runs);
    let record = pvisor::ExecutionRecord::read(&run).unwrap();
    let bundle = ExecutionBundle::read(&run).unwrap();
    assert!(run.join("completion.json").is_file());
    assert_eq!(bundle.execution.session_id, record.session_id);
    assert_eq!(
        bundle.execution.state,
        pvisor_core::ExecutionState::Completed
    );
    assert_eq!(bundle.execution.exit_code, Some(0));
    assert!(bundle.execution.failure.is_none());
    assert_eq!(
        std::fs::read(temporary.path().join("effects")).unwrap(),
        b"once\n"
    );
    assert_eq!(std::fs::read(blocked_parent).unwrap(), b"existing file\n");
}

#[test]
#[cfg(unix)]
fn prepared_spec_rejects_execution_overrides_before_reading_inputs() {
    let cases: &[(&[&str], &str)] = &[
        (&["--mem", "256MiB"], "cannot override --memory"),
        (&["--gateway-mode", "off"], "cannot override --gateway-mode"),
        (&["--config", "run.toml"], "mutually exclusive"),
        (&["--", "true"], "a command cannot be combined"),
    ];
    for prefix in [&["spawn"][..], &["run"]] {
        for (options, expected) in cases {
            let temporary = tempfile::tempdir().unwrap();
            let root = temporary.path();
            let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
                .current_dir(root)
                .env("PVISOR_RUN_HOME", root.join("runs"))
                .args(prefix)
                .args([
                    "--spec",
                    "absent.json",
                    "--result-file",
                    "result.json",
                    "--stage",
                    "stage",
                ])
                .args(*options)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                output.status.code(),
                Some(1),
                "{prefix:?} {options:?}: {stderr}"
            );
            assert!(output.stdout.is_empty(), "{prefix:?} {options:?}");
            assert!(
                stderr.contains("--spec") && stderr.contains(expected),
                "{prefix:?} {options:?}: {stderr}"
            );
            assert!(!stderr.contains("absent.json"), "{stderr}");
            assert!(root.read_dir().unwrap().next().is_none());
        }
    }
}

#[test]
#[cfg(unix)]
fn result_file_preserves_prepared_spec_envelope() {
    let temporary = tempfile::tempdir().unwrap();
    let spec =
        pvisor_core::SessionSpec::process("prepared-result-envelope", "test", "/usr/bin/true");
    let spec_path = temporary.path().join("spec.json");
    std::fs::write(&spec_path, serde_json::to_vec(&spec).unwrap()).unwrap();
    let result_path = temporary.path().join("result.json");
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .current_dir(temporary.path())
        .env("HOME", temporary.path())
        .env("XDG_CONFIG_HOME", temporary.path().join("config"))
        .env("PVISOR_RUN_HOME", temporary.path().join("runs"))
        .args(["spawn", "--spec"])
        .arg(&spec_path)
        .arg("--result-file")
        .arg(&result_path)
        .arg("--stage")
        .arg(temporary.path().join("stage"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = std::fs::read(result_path).unwrap();
    let mut envelope: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(envelope.as_object().unwrap().len(), 1);
    assert_eq!(envelope["result"]["run_id"], "prepared-result-envelope");
    envelope["agentctl"] = serde_json::json!({});
    assert!(serde_json::from_value::<pvisor::DelegatedSessionOutput>(envelope).is_err());
    let result: pvisor::DelegatedSessionOutput = serde_json::from_slice(&output).unwrap();
    assert_eq!(
        result.result.session_id.as_str(),
        "prepared-result-envelope"
    );
    assert_eq!(result.result.state, pvisor_core::ExecutionState::Completed);
    assert_eq!(result.result.exit_code, Some(0));
}

#[test]
#[cfg(target_os = "macos")]
fn unsupported_memory_limit_preserves_observed_file_size_limit() {
    let temporary = tempfile::tempdir().unwrap();
    let runs = temporary.path().join("runs");
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .current_dir(temporary.path())
        .env("PVISOR_RUN_HOME", &runs)
        .args([
            "spawn",
            "--memory",
            "256MiB",
            "--max-file-size",
            "1MiB",
            "--",
            "/usr/bin/true",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bundle = ExecutionBundle::read(&only_run_dir(&runs)).unwrap();
    assert_eq!(bundle.resources.requested.memory_bytes, Some(268435456));
    assert_eq!(bundle.resources.effective.memory_bytes, None);
    assert_eq!(bundle.resources.effective.file_size_bytes, Some(1048576));
    assert!(
        bundle
            .resources
            .mechanisms
            .iter()
            .any(|mechanism| mechanism == "posix-rlimit")
    );
    assert!(
        bundle
            .resources
            .limitations
            .iter()
            .any(|limitation| limitation.contains("RLIMIT_AS"))
    );
    assert!(
        !bundle
            .executor_observations
            .enforcement
            .is_enforced(pvisor_core::CapabilityDimension::Resources)
    );
}

#[test]
#[cfg(target_os = "linux")]
fn safe_preset_reaches_the_run_and_reports_its_limits() {
    let temporary = tempfile::Builder::new()
        .prefix("pvsafe")
        .tempdir_in("/tmp")
        .unwrap();
    let run_home = temporary.path().join("runs");
    let stage = temporary.path().join("stage");
    let workspace = temporary.path().join("workspace");
    std::fs::create_dir_all(workspace.join(".ssh")).unwrap();
    std::fs::write(workspace.join(".ssh/id_ed25519"), "dummy-private-key").unwrap();
    std::fs::write(workspace.join(".env"), "warn-only-fixture").unwrap();
    std::os::unix::fs::symlink(".ssh/id_ed25519", workspace.join("alias")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["spawn", "--safe", "--stage"])
        .arg(&stage)
        .args([
            "--",
            "/bin/sh",
            "-c",
            "test ! -e .ssh/id_ed25519 && ! cat .ssh/id_ed25519 && ! cat alias && cat .env",
        ])
        .current_dir(&workspace)
        .env("PVISOR_RUN_HOME", &run_home)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    #[cfg(target_os = "linux")]
    if !output.status.success()
        && stderr.lines().any(|line| {
            line == "Error: required sandbox unavailable: Linux rootless namespaces must be enabled"
        })
    {
        // Preserve the refusal's no-publication assertion, but do not turn
        // missing runtime coverage into a passing test through early return.
        assert!(!stage.join("run-bundle.json").exists());
    }
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("CLI > safe preset > config > defaults"));
    assert!(stderr.contains("sensitive file access warning"), "{stderr}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("dummy-private-key"));
    assert!(String::from_utf8_lossy(&output.stdout).contains("warn-only-fixture"));
    assert!(stderr.contains("cannot distinguish inference"));
    let bundle = ExecutionBundle::read(&stage).unwrap();
    assert!(bundle.safety.safe_profile_requested);
    assert!(
        bundle
            .filesystem
            .as_ref()
            .unwrap()
            .access_policy
            .deny()
            .contains(&"**/.ssh".into())
    );
    assert_eq!(bundle.network.policy["mode"], "allowlist");
    assert!(matches!(
        bundle.execution.executor.unwrap().isolation,
        pvisor_core::IsolationKind::HostProcess
            | pvisor_core::IsolationKind::RootlessProcess
            | pvisor_core::IsolationKind::SandboxedProcess
    ));
}

#[test]
fn network_run_uses_the_current_workspace_and_external_run_home() {
    let temporary = tempfile::Builder::new()
        .prefix("pv")
        .tempdir_in("/tmp")
        .expect("create short temporary run root");
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve a loopback port");
    let listen = listener.local_addr().unwrap().to_string();
    let run_home = temporary.path().join("runs");
    drop(listener);
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["spawn", "--overlaynet-listen"])
        .arg(&listen)
        .args(["--overlaynet-deny-all", "--", "/usr/bin/true"])
        .env("PVISOR_RUN_HOME", &run_home)
        .output()
        .expect("execute network-only pvisor without an explicit workspace");
    assert!(
        output.status.success(),
        "pvisor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run_dir = only_run_dir(&run_home);

    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(run_dir.join("run.json")).expect("read finalized Run record"),
    )
    .expect("decode finalized Run record");
    assert_eq!(record["state"], "completed");
    assert_eq!(record["command"][0], "/usr/bin/true");
    let bundle = ExecutionBundle::read(&run_dir).expect("read generated Run Bundle");
    assert_eq!(bundle.execution.exit_code, Some(0));
    assert!(bundle.network.interception.is_some());
    let capture = bundle
        .artifacts
        .iter()
        .find(|artifact| artifact.kind == "network-capture")
        .expect("proxy must publish its final counters even without traffic");
    assert_eq!(
        capture.path,
        run_dir.canonicalize().unwrap().join("run.json")
    );
    let counters = &record["network_interception_metrics"];
    assert_eq!(counters["requests_seen"], 0);
    assert_eq!(
        *counters,
        serde_json::to_value(bundle.network.intercepted.unwrap()).unwrap()
    );
    assert!(!run_dir.join(".capture/events.trace.jsonl").exists());
    assert!(!run_dir.read_dir().unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".jsonl")
    }));
}

#[test]
fn toml_and_cli_share_one_run_configuration() {
    let temporary = tempfile::tempdir().expect("create CLI fixture");
    let workspace = temporary.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let run_home = temporary.path().join("runs");
    let config_path = temporary.path().join("run.toml");

    let mut config = SessionConfig::default();
    config.task.agent = "from-toml".into();
    config.task.command = vec!["/usr/bin/false".into()];
    std::fs::write(&config_path, toml::to_string_pretty(&config).unwrap()).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["spawn", "--config"])
        .arg(&config_path)
        .args(["--name", "from-cli", "--", "/usr/bin/true"])
        .current_dir(&workspace)
        .env("PVISOR_RUN_HOME", &run_home)
        .output()
        .expect("execute pvisor from TOML plus CLI overrides");
    assert!(
        output.status.success(),
        "pvisor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run_dir = only_run_dir(&run_home);
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(run_dir.join("run.json")).unwrap()).unwrap();
    assert_eq!(record["agent"], "from-cli");
    assert_eq!(record["command"][0], "/usr/bin/true");
    assert_eq!(record["stage_dir"], serde_json::Value::Null);

    assert_eq!(
        record["workspace"],
        workspace.canonicalize().unwrap().display().to_string()
    );
    let bundle = ExecutionBundle::read(&run_dir).expect("read generated Run Bundle");
    assert_eq!(bundle.execution.session_id, record["run_id"]);
    assert_eq!(bundle.execution.agent, "from-cli");
    assert!(!bundle.safety.safe_profile_requested);

    let review = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["status", "--review", "--json"])
        .arg(&workspace)
        .env("PVISOR_RUN_HOME", &run_home)
        .output()
        .expect("review generated Run Bundle");
    assert!(
        review.status.success(),
        "pvisor status --review failed: {}",
        String::from_utf8_lossy(&review.stderr)
    );
    let reviewed: serde_json::Value = serde_json::from_slice(&review.stdout).unwrap();
    assert_eq!(
        reviewed["schema_version"],
        pvisor::EXECUTION_BUNDLE_SCHEMA_VERSION
    );
    assert_eq!(reviewed["run"]["agent"], "from-cli");
}

#[test]
fn one_workspace_accepts_multiple_independent_runs() {
    let temporary = tempfile::tempdir().expect("create CLI fixture");
    let workspace = temporary.path().join("workspace");
    let run_home = temporary.path().join("runs");
    std::fs::create_dir(&workspace).unwrap();

    for _ in 0..2 {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .args(["spawn", "--", "/usr/bin/true"])
            .current_dir(&workspace)
            .env("PVISOR_RUN_HOME", &run_home)
            .output()
            .expect("execute pVisor Run");
        assert!(
            output.status.success(),
            "pvisor failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let records = std::fs::read_dir(&run_home)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("run.json").is_file())
        .count();
    assert_eq!(records, 2);

    let status = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["status"])
        .current_dir(&workspace)
        .env("PVISOR_RUN_HOME", &run_home)
        .output()
        .expect("resolve latest Run from reusable workspace");
    assert!(
        status.status.success(),
        "status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    let review = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["status", "--review", "last"])
        .current_dir(&workspace)
        .env("PVISOR_RUN_HOME", &run_home)
        .output()
        .expect("resolve last Run in reusable workspace");
    assert!(
        review.status.success(),
        "review failed: {}",
        String::from_utf8_lossy(&review.stderr)
    );
}

#[test]
fn current_directory_selects_the_host_process_working_directory() {
    let temporary = tempfile::tempdir().expect("create CLI fixture");
    let workspace = temporary.path().join("workspace");
    let run_home = temporary.path().join("runs");
    std::fs::create_dir(&workspace).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["spawn", "--", "/bin/pwd"])
        .current_dir(&workspace)
        .env("PVISOR_RUN_HOME", &run_home)
        .output()
        .expect("execute pVisor in selected workspace");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        workspace.canonicalize().unwrap().display().to_string()
    );
}

#[test]
fn removed_record_table_cannot_be_silently_ignored() {
    assert!(toml::from_str::<SessionConfig>("[record]\ndestination = '/tmp/events'").is_err());
    assert!(
        !toml::to_string(&SessionConfig::default())
            .unwrap()
            .contains("[record]")
    );
}

#[rstest::rstest]
#[case::executor("[run]\nexecutor = 'container'")]
#[case::settings("[container]\nruntime = 'runc'")]
#[case::mounts("[[container.mounts]]\nsource = '/tmp'\ntarget = '/work'")]
fn retired_native_oci_never_selects_a_fallback(#[case] source: &str) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("task.toml");
    std::fs::write(&path, source).unwrap();
    assert!(SessionConfig::from_file(&path).is_err());
    for entry in ["run", "spawn"] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("PVISOR_RUN_HOME", root.path().join("runs"))
            .env("PVISOR_DOCKER_HOME", root.path().join("docker"))
            .args([entry, "--config", "task.toml", "--", "touch", "launched"])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{entry}: {output:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }
}

#[test]
fn spawn_help_accepts_aliases_and_optional_values_but_rejects_invalid_input() {
    for (options, code) in [
        (&["--mem", "256MiB"][..], 0),
        (&["--gateway-mode", "route", "--overlaynet"], 0),
        (&["--gateway-mode", "capture"], 2),
        (&["--executor", "host"], 125),
        (&["--no-such-option"], 125),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .arg("spawn")
            .args(options)
            .arg("--help")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{options:?}: {output:?}");
        if code == 0 {
            assert!(String::from_utf8_lossy(&output.stdout).contains("Usage:"));
            assert!(output.stderr.is_empty());
        } else {
            assert!(output.stdout.is_empty());
            assert!(!output.stderr.is_empty());
        }
    }
}

fn advertised_run_options() -> std::collections::BTreeSet<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["run", "--help"])
        .output()
        .expect("render pvisor run --help");
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    let options = help
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '-')
        .filter(|token| token.starts_with("--") && token.len() > 2)
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
    for anchor in ["--config", "--spec", "--stage", "--workspace-stage"] {
        assert!(
            options.contains(anchor),
            "help scraping is broken: {anchor} is missing from {options:?}"
        );
    }
    options
}

#[test]
fn removed_run_options_stay_off_the_cli_surface() {
    // `run` takes a trailing var arg that allows hyphen values, so an unknown
    // `--flag` joins the Agent command instead of failing to parse. Exit codes
    // cannot distinguish supported options from trailing command arguments;
    // the rendered option list can.
    let advertised = advertised_run_options();
    for option in [
        "--session",
        "--workspace",
        "--record-format",
        "--record-destination",
        "--overlayfs-mode",
        "--overlayfs-lower",
        "--run-spec",
        "--no-config",
        "--filesystem-backend",
        "--filesystem-max-size",
        "--run-home",
        "--agent",
        "--host-rootfs",
        "--max-file-size-bytes",
        "--timeout-ms",
        "--max-cpu-time-ms",
        "--overlaynet-mode",
        "--overlayfs-base",
        "--overlayfs-target",
    ] {
        assert!(
            !advertised.contains(option),
            "`pvisor run --help` advertises the removed option {option} again"
        );
    }
}

#[cfg(unix)]
#[test]
fn retired_task_options_fail_before_loading_config_or_launching() {
    let root = tempfile::tempdir().unwrap();
    let binary = env!("CARGO_BIN_EXE_pvisor");
    let output = Command::new(binary)
        .arg("--capabilities")
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("PVISOR_RUN_HOME", root.path().join("runs"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(root.path().read_dir().unwrap().next().is_none());
    let capabilities: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(capabilities["operation"], "capabilities");
    assert_eq!(capabilities["schema_version"], 1);
    let task = capabilities["task"].as_array().unwrap();
    for flag in [
        "--executor=vm",
        "--executor=host",
        "--executor=container",
        "--gateway-debug",
        "--gateway-level",
        "--gateway-route",
        "--vm-ram-compression",
        "--vm-cold-ram-compression",
        "--vm-ram-dedup=false",
        "--vm-node-socket",
        "--vm-snapshot-filesystem-pool",
        "--container-image",
        "--container-rootfs",
        "--container-runtime",
        "--container-network",
        "--container-user",
        "--container-platform",
        "--container-mount",
        "--container-read-only-rootfs",
        "--container-workdir",
        "--overlaynet-policy",
        "--overlaynet-rule",
    ] {
        let name = flag.split('=').next().unwrap();
        assert!(!task.iter().any(|item| item == name), "{name}");
        for entry in [
            &["run"][..],
            &["spawn"],
            &["run", "--config", "absent.toml"],
        ] {
            let output = Command::new(binary)
                .current_dir(root.path())
                .env("PVISOR_RUN_HOME", root.path().join("runs"))
                .args(entry)
                .args([flag, "--", "touch", "unexpected"])
                .output()
                .unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(125), "{entry:?} {flag}: {error}");
            assert!(
                error.contains(name) && error.contains("run --config FILE"),
                "{error}"
            );
            assert!(root.path().read_dir().unwrap().next().is_none());
        }
    }
}

#[test]
#[cfg(unix)]
fn run_refuses_mixed_inputs_before_reading_a_config_or_preparing_a_target() {
    for args in [
        "run --config absent.toml @host touch effect",
        "run --config absent.toml alpine echo",
        "run --network none --config=absent.toml",
        "run --config absent.toml --restart no",
        "run --workspace-stage stage --config absent.toml",
        "run --safe alpine",
        "run --stage stage @root true",
        "run --vm @host echo",
        "container run --config absent.toml",
        "container run --spec absent.json --result-file result",
    ] {
        let root = tempfile::tempdir().unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("PVISOR_RUN_HOME", root.path().join("runs"))
            .env("PVISOR_DOCKER_HOME", root.path().join("docker"))
            .env("PVISOR_IMAGE_STORE", root.path().join("images"))
            .args(args.split_whitespace())
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("--config") && !error.contains("absent."),
            "{args}: {error}"
        );
        assert!(root.path().read_dir().unwrap().next().is_none(), "{args}");
    }
}

#[test]
fn retired_record_destination_is_rejected_before_launch() {
    let dir = tempfile::tempdir().unwrap();
    let recording = dir.path().join("recording");
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["run", "--record-destination"])
        .arg(&recording)
        .args(["--", "/bin/sh", "-c", "touch invoked"])
        .current_dir(dir.path())
        .env("PVISOR_RUN_HOME", dir.path().join("runs"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--record-destination"));
    assert!(!recording.exists());
    assert!(!dir.path().join("invoked").exists());
}
