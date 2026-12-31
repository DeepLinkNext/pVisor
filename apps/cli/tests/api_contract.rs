//! Process contracts are exercised out of process, before any runtime exists.
use pvisor_cli::api::{Application, CommandLine};
#[cfg(unix)]
use std::process::Command;

#[test]
fn entry_has_uniform_process_signature() {
    let _: fn() -> anyhow::Result<()> = Application::run;
}

#[test]
#[cfg(unix)]
fn executable_preserves_help_and_parser_exit_codes() -> anyhow::Result<()> {
    let binary = env!("CARGO_BIN_EXE_pvisor");
    let output = Command::new(binary).arg("--help").output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(std::str::from_utf8(&output.stdout)?.starts_with("Usage:  pvisor [OPTIONS] COMMAND\n"));

    let output = Command::new(binary).arg("--not-a-pvisor-option").output()?;
    assert_eq!(output.status.code(), Some(125), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let diagnostic = std::str::from_utf8(&output.stderr)?;
    assert!(diagnostic.contains("unknown flag: --not-a-pvisor-option"));
    assert!(diagnostic.contains("Run 'pvisor --help'"));
    Ok(())
}
