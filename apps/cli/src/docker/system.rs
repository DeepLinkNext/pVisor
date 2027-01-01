//! Local runtime metadata. pVisor does not speak the Docker Engine API.
use super::format::Format;
use anyhow::Result;
use clap::{Args, Subcommand};
use pvisor::docker::{Container, Store};
use serde_json::json;
use std::env::consts::{ARCH, OS};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const CLIENT_OS: &str = if cfg!(target_os = "macos") {
    "darwin"
} else {
    OS
};
const CLIENT_ARCH: &str = if cfg!(target_arch = "x86_64") {
    "amd64"
} else if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    ARCH
};

#[derive(Debug, Args)]
pub(crate) struct Output {
    /// Format output as json or with a field template.
    #[arg(short = 'f', long)]
    format: Option<String>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SystemCommand {
    /// Display local runtime and container information.
    Info(Output),
}

pub(super) fn version(args: Output) -> Result<i32> {
    if let Some(format) = args.format {
        let version = json!({
            "Client": { "Version": VERSION, "Os": CLIENT_OS, "Arch": CLIENT_ARCH },
            "Server": null
        });
        println!("{}", Format::parse(&format)?.render(&version)?);
    } else {
        println!("Client: pVisor\n Version:    {VERSION}\n OS/Arch:    {CLIENT_OS}/{CLIENT_ARCH}");
    }
    Ok(0)
}

pub(super) fn info(args: Output) -> Result<i32> {
    let format = args.format.as_deref().map(Format::parse).transpose()?;
    let (containers, images) = Store::existing_inventory()?;
    let mut running = 0;
    let mut paused = 0;
    let mut stopped = 0;
    for container in &containers {
        let state = match container {
            Container::Image(instance) => instance.state.as_str(),
            Container::Staged(stage) => stage.observe()?.state,
        };
        match state {
            "running" | "restarting" => running += 1,
            "paused" => paused += 1,
            "created" | "exited" | "dead" => stopped += 1,
            _ => {}
        }
    }
    let total = containers.len();
    let other = total - running - paused - stopped;
    if let Some(format) = format {
        let info = json!({
            "ClientInfo": { "Version": VERSION },
            "OSType": CLIENT_OS, "Architecture": ARCH,
            "Containers": total, "ContainersRunning": running, "ContainersPaused": paused,
            "ContainersStopped": stopped, "Images": images,
            "Pvisor": { "ContainersOther": other },
        });
        println!("{}", format.render(&info)?);
    } else {
        println!("Client: pVisor\n Version:    {VERSION}\n\nLocal runtime:");
        println!(
            " Containers: {total}\n  Running: {running}\n  Paused: {paused}\n  Stopped: {stopped}"
        );
        if other != 0 {
            println!("  Other: {other}");
        }
        println!(" Images: {images}\n OSType: {CLIENT_OS}\n Architecture: {ARCH}");
    }
    Ok(0)
}
