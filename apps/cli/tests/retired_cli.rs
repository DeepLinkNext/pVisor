#![cfg(unix)]

use std::process::Command;

#[rstest::rstest]
#[case::name(&["--name", "demo", "--", "touch", "effect"], "run --config")]
#[case::timeout(&["--timeout", "30s", "--", "touch", "effect"], "run --config")]
#[case::memory_alias(&["--mem=1GiB", "--", "touch", "effect"], "run --config")]
#[case::run_session(&["run", "--session", "--", "touch", "effect"], "run --config")]
#[case::run_session_after_config(&["run", "--config", "absent", "--session", "--", "touch", "effect"], "--session")]
#[case::exec_session(&["exec", "--session", "last", "touch", "effect"], "--session")]
#[case::kill_session(&["kill", "--session", "last"], "--session")]
#[case::old_capability_probe(&["--session-contract"], "--session-contract")]
#[case::mixed_capability_probe(&["--capabilities", "status"], "--capabilities must be used alone")]
#[case::misplaced_capability_probe(&["ps", "--capabilities"], "--capabilities must be used alone")]
#[case::config(&["--config=unused.toml"], "run --config")]
#[case::spec(&["--spec", "unused.json", "--result-file", "result"], "run --spec")]
#[case::pull(&["pull", "image", "--username", "user", "--password", "fake-value"], "--password-stdin")]
#[case::image_pull(&["image", "pull", "--username", "user", "--password=fake-value", "image"], "--password-stdin")]
fn retired_options_refuse_before_io(#[case] args: &[&str], #[case] hint: &str) {
    let root = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("PVISOR_RUN_HOME", root.path().join("runs"))
        .env("PVISOR_DOCKER_HOME", root.path().join("docker"))
        .args(args)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(hint) && !error.contains("fake-value"),
        "{error}"
    );
    assert!(output.stdout.is_empty());
    assert!(root.path().read_dir().unwrap().next().is_none());
}

#[test]
fn codex_help_never_builds_or_runs_an_agent() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["agent", "codex", "--help"][..],
        &["agent", "codex", "-h"],
        &["help", "agent", "codex"],
        &["codex"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("PVISOR_DOCKER_HOME", root.path().join("docker"))
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if args == ["codex"] { 2 } else { 0 }),
            "{output:?}"
        );
        let help = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        assert!(
            help.contains("Usage:") && help.contains("agent codex"),
            "{help}"
        );
        assert!(!help.contains("Building "));
        assert!(root.path().read_dir().unwrap().next().is_none());
    }
}

#[test]
fn removed_spawn_options_fail_before_launch() {
    for (args, hint) in [
        (
            &["spawn", "--feature", "vm-vcpu-observe", "--", "true"][..],
            "--feature",
        ),
        (
            &[
                "spawn",
                "--feature=workload-aware-memory-offloading",
                "--",
                "true",
            ],
            "--feature",
        ),
        (
            &[
                "spawn",
                "--container-pvisor-binary",
                "/unused",
                "--",
                "true",
            ],
            "--container-pvisor-binary",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("PVISOR_RUN_HOME", root.path().join("runs"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(125), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(hint),
            "{output:?}"
        );
        assert!(root.path().read_dir().unwrap().next().is_none());
    }
}

#[test]
fn companion_help_and_literal_args_keep_forwarding_semantics() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let temp = tempfile::tempdir().unwrap();
    let kernel = temp.path().join("pvisor");
    fs::copy(env!("CARGO_BIN_EXE_pvisor"), &kernel).unwrap();
    let companion = temp.path().join("pvisor-replay");
    fs::write(&companion, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 42\n").unwrap();
    fs::set_permissions(&companion, fs::Permissions::from_mode(0o755)).unwrap();
    for args in [["help", "replay"], ["replay", "--help"]] {
        let output = Command::new(&kernel).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(42));
        assert_eq!(output.stdout, b"--help\n");
    }
    let output = Command::new(&kernel)
        .args(["replay", "--", "--feature", "guest-only"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(42));
    assert_eq!(output.stdout, b"--\n--feature\nguest-only\n");
    let rejected = Command::new(&kernel)
        .args(["--feature", "unknown", "help", "replay"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(125));
}
