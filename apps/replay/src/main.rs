//! Process entry for the standalone replay companion.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

#[cfg(unix)]
mod cli;
#[cfg(unix)]
#[path = "../../shared/installation.rs"]
mod installation;
#[cfg(unix)]
mod managed;
#[cfg(unix)]
#[path = "../../shared/options.rs"]
mod options;

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    cli::main()
}

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "pvisor-replay is unsupported on this platform",
    )
    .into())
}
