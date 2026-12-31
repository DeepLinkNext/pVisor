//! Command-line frontend for pVisor. Embed `pvisor` for runtime and Session APIs.
#![deny(missing_docs)]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

#[cfg(unix)]
mod agent;
pub mod api;
mod application;
#[cfg(not(windows))]
mod cli;
#[cfg(windows)]
#[path = "windows.rs"]
mod cli;
#[cfg(unix)]
mod codex;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod companions;
mod container_args;
#[cfg(unix)]
mod daemon;
#[cfg(unix)]
mod docker;
mod doctor;
#[cfg(all(test, unix))]
#[path = "../../../tests/execution_fixture.rs"]
mod execution_fixture;
mod help;
#[cfg(unix)]
mod host;
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "../../shared/installation.rs"]
mod installation;
#[path = "../../shared/options.rs"]
mod options;
#[cfg(unix)]
mod sandbox_validation;
#[cfg(unix)]
mod session;
mod terminal;
mod vm_check;
// Parse the actual Windows frontend on Unix test hosts as well. This does not
// run WHP or substitute a fake container store for hardware acceptance.
#[cfg(all(
    test,
    not(windows),
    not(all(target_os = "macos", target_arch = "x86_64"))
))]
#[path = "windows.rs"]
#[allow(dead_code)]
mod windows_cli_tests;
