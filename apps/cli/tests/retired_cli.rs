#![cfg(unix)]

use std::process::Command;

#[test]
fn retired_commands_and_options_fail_before_launch() {
    for (args, hint) in [
        (&["feature", "list", "--json"][..], "vm.observe_vcpu_waits"),
        (&["help", "feature"], "retired"),
        (&["vm-check", "--json"], "doctor --json"),
        (&["help", "vm-check"], "doctor --json"),
        (
            &["spawn", "--feature", "vm-vcpu-observe", "--", "true"],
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
                "--executor",
                "container",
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
        assert!(!output.status.success(), "{args:?}");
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
