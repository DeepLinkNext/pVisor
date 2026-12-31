//! Launch an outer Session through the adjacent trusted pvisor executable.
use crate::cli::{configuration_error, inner_replay_command};
use crate::installation::{check_executable, installation_directory};
use pvisor::{
    OverlayFsCommit, OverlayFsSettings, OverlayNetMode, OverlayNetPolicy, SessionConfig,
    TaskExecutorKind, TaskPolicy,
};
use pvisor_replay::api::{PlaybackRequest, ReplayError, ReplayToml};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

fn core_executable() -> anyhow::Result<PathBuf> {
    let path = installation_directory()?.join("pvisor");
    check_executable(&path)?;
    Ok(path)
}

pub(crate) fn run_managed(
    config: &ReplayToml,
    request: &PlaybackRequest,
) -> Result<i32, ReplayError> {
    let executable = core_executable().map_err(|error| {
        configuration_error(format!("cannot resolve the pVisor executable: {error}"))
    })?;
    let mut outer = SessionConfig::default();
    if config.task.safe {
        outer.task.profile = pvisor_core::ExecutionProfile::Safe;
    }
    outer.task.agent = format!("replay-{}", config.replay.agent);
    outer.task.executor = match config.task.executor.as_deref().unwrap_or("host") {
        "host" => TaskExecutorKind::Host,
        "container" => TaskExecutorKind::Container,
        "vm" | "kvm" => TaskExecutorKind::Vm,
        other => {
            return Err(configuration_error(format!(
                "unsupported run.executor {other:?}"
            )));
        }
    };
    outer.task.timeout_ms = config.task.timeout_ms;
    outer.task.policy = match config.task.policy.as_deref().unwrap_or("observe") {
        "observe" => TaskPolicy::Observe,
        "enforce" => TaskPolicy::Enforce,
        other => {
            return Err(configuration_error(format!(
                "unsupported run.policy {other:?}"
            )));
        }
    };
    outer.task.inherit_env = config.task.inherit_env;
    outer.task.pass_env.clone_from(&config.task.pass_env);
    outer.task.command = inner_replay_command(request, &executable)?;

    if config.overlayfs.path.is_some()
        || !config.overlayfs.compose.is_empty()
        || config.overlayfs.commit.is_some()
    {
        let mut overlay = OverlayFsSettings {
            target: config.overlayfs.path.clone(),
            compose: config.overlayfs.compose.clone(),
            ..OverlayFsSettings::default()
        };
        overlay.commit = match config.overlayfs.commit.as_deref().unwrap_or("manual") {
            "manual" => OverlayFsCommit::Manual,
            "apply" => OverlayFsCommit::Apply,
            "drop" => OverlayFsCommit::Drop,
            other => {
                return Err(configuration_error(format!(
                    "unsupported overlayfs.commit {other:?}"
                )));
            }
        };
        outer.overlayfs = Some(overlay);
    }
    if let Some(mode) = config.overlaynet.mode.as_deref() {
        outer.overlaynet.mode = match mode {
            "auto" => OverlayNetMode::Auto,
            "off" => OverlayNetMode::Off,
            "proxy" => OverlayNetMode::Proxy,
            other => {
                return Err(configuration_error(format!(
                    "unsupported overlaynet.mode {other:?}"
                )));
            }
        };
    }
    if let Some(policy) = config.overlaynet.policy.as_deref() {
        outer.overlaynet.policy = match policy {
            "public" => OverlayNetPolicy::Public,
            "deny" => OverlayNetPolicy::Deny,
            "allowlist" => OverlayNetPolicy::Allowlist,
            other => {
                return Err(configuration_error(format!(
                    "unsupported overlaynet.policy {other:?}"
                )));
            }
        };
    }
    let rendered = toml::to_string_pretty(&outer).map_err(|error| {
        configuration_error(format!("serialize managed pVisor run config: {error}"))
    })?;
    let mut file = tempfile::Builder::new()
        .prefix("pvisor-replay-managed-")
        .suffix(".toml")
        .tempfile()
        .map_err(|error| configuration_error(format!("create managed run config: {error}")))?;
    file.write_all(rendered.as_bytes())
        .map_err(|error| configuration_error(format!("write managed run config: {error}")))?;
    file.flush()
        .map_err(|error| configuration_error(format!("flush managed run config: {error}")))?;

    let mut command = Command::new(&executable);
    command.args(["spawn", "--config"]).arg(file.path());
    if config.task.safe {
        command.arg("--safe");
    }
    if let Some(workspace) = &config.replay.workspace {
        command.current_dir(workspace);
    }
    let status = command
        .status()
        .map_err(|error| configuration_error(format!("start managed pVisor replay: {error}")))?;
    Ok(status.code().unwrap_or(50))
}
