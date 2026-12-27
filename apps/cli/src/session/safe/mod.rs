//! Apply defaults before explicit overrides; check mandatory controls afterwards.
mod files;
mod network;

use pvisor::{FilesystemMode, OverlayNetMode, RunConfig, RunExecutorKind};

pub(super) fn apply_defaults(config: &mut RunConfig, agent_defaults: bool) {
    config.run.pass_env.clear();
    files::apply(config);
    network::apply(config, agent_defaults);
}

pub(super) fn validate(config: &RunConfig) -> anyhow::Result<()> {
    anyhow::ensure!(
        config.filesystem == FilesystemMode::Sandbox,
        "--safe requires --filesystem sandbox; host filesystem access cannot satisfy the safe profile"
    );
    anyhow::ensure!(
        config.run.executor != RunExecutorKind::Container,
        "--safe does not yet support the container executor; select host/VM"
    );
    anyhow::ensure!(
        config.overlaynet.mode != OverlayNetMode::Off,
        "--safe requires OverlayNet and cannot be combined with --overlaynet off"
    );
    Ok(())
}
