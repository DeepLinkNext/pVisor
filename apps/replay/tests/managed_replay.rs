//! Installed companion dispatch must preserve the managed Session contract.
#![cfg(all(unix, feature = "cli"))]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn all_inputs_reject_an_unknown_agent_before_launch() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("config.toml"),
        "[replay]\nagent='missing'\ntrajectory='input'\nafter_step=1\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("request.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema_version": pvisor_replay::api::REQUEST_SCHEMA_VERSION,
            "agent":{"type":"missing"}, "trajectory":"input", "after_step":1,
            "workspace":".", "state_dir":"state", "output_dir":"output"
        }))
        .unwrap(),
    )
    .unwrap();
    for args in [
        &[
            "--agent",
            "missing",
            "--trajectory",
            "input",
            "--after-step",
            "1",
        ][..],
        &[
            "--safe",
            "--agent",
            "missing",
            "--trajectory",
            "input",
            "--after-step",
            "1",
        ],
        &["--config", "config.toml"],
        &["--request", "request.json"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor-replay"))
            .args(args)
            .current_dir(root.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(11), "{args:?}");
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["failure"]["category"], "unsupported_agent");
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
}

#[test]
fn installed_replay_dispatches_run_config_preserves_safe_and_returns_the_outer_status() {
    let root = tempfile::tempdir().unwrap();
    let replay = root.path().join("pvisor-replay");
    std::fs::copy(env!("CARGO_BIN_EXE_pvisor-replay"), &replay).unwrap();
    let core = root.path().join("pvisor");
    std::fs::write(
        &core,
        r#"#!/bin/sh
printf '%s\n' "$@" > "$0.args"
test "$1" = run || exit 64
test "$2" = --config || exit 65
cp "$3" "$0.config"
exit 37
"#,
    )
    .unwrap();
    std::fs::set_permissions(&core, std::fs::Permissions::from_mode(0o700)).unwrap();
    let links = root.path().join("bin");
    std::fs::create_dir(&links).unwrap();
    let linked_replay = links.join("pvisor-replay");
    std::os::unix::fs::symlink(&replay, &linked_replay).unwrap();
    std::os::unix::fs::symlink(&core, links.join("pvisor")).unwrap();
    for (launcher, safe) in [&replay, &linked_replay]
        .into_iter()
        .flat_map(|launcher| [false, true].map(|safe| (launcher, safe)))
    {
        let config = root.path().join("replay.toml");
        std::fs::write(
            &config,
            format!(
                r#"
[replay]
agent = "claude-code"
trajectory = "/input/session.jsonl"
after_step = 0
agent_entrypoint = "/usr/bin/false"
[run]
timeout_ms = 1234
safe = {safe}
"#
            ),
        )
        .unwrap();
        let status = Command::new(launcher)
            .args(["--config"])
            .arg(config)
            .current_dir(root.path())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(37));
        let args = std::fs::read_to_string(core.with_extension("args")).unwrap();
        assert_eq!(args.lines().next(), Some("run"));
        assert_eq!(args.lines().any(|arg| arg == "--safe"), safe);
        let resolved: pvisor::SessionConfig =
            toml::from_str(&std::fs::read_to_string(core.with_extension("config")).unwrap())
                .unwrap();
        assert_eq!(
            resolved.task.profile == pvisor_core::ExecutionProfile::Safe,
            safe
        );
        assert_eq!(resolved.task.timeout_ms, Some(1234));
        assert!(resolved.task.command.iter().any(|arg| arg == "replay"));
    }
    // Do not fall back to PATH or follow a replaced sibling executable.
    std::fs::remove_file(&core).unwrap();
    std::os::unix::fs::symlink(links.join("other"), &core).unwrap();
    std::fs::write(links.join("other"), "#!/bin/sh\nexit 37\n").unwrap();
    std::fs::set_permissions(links.join("other"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new(&replay)
        .arg("--config")
        .arg(root.path().join("replay.toml"))
        .env("PATH", &links)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let failure: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(failure["failure"]["category"], "configuration_error");
}
