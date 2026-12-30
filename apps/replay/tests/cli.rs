//! Process contracts of the independently built replay executable.
#![cfg(feature = "cli")]
use std::process::Command;

#[test]
#[cfg(unix)]
fn standalone_help_and_parse_errors_need_no_core_executable() -> anyhow::Result<()> {
    let binary = env!("CARGO_BIN_EXE_pvisor-replay");
    let output = Command::new(binary).arg("--help").output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let help = std::str::from_utf8(&output.stdout)?;
    assert!(help.contains("Usage: pvisor-replay"));
    assert!(help.contains("pvisor-replay --request request.json"));

    let output = Command::new(binary).arg("--not-a-pvisor-option").output()?;
    assert_eq!(output.status.code(), Some(125), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(std::str::from_utf8(&output.stderr)?.contains("unexpected argument"));
    Ok(())
}

#[test]
#[cfg(not(unix))]
fn replay_reports_unsupported_without_starting_work() -> anyhow::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor-replay"))
        .arg("--help")
        .output()?;
    assert!(!output.status.success());
    assert!(std::str::from_utf8(&output.stderr)?.contains("unsupported on this platform"));
    Ok(())
}
