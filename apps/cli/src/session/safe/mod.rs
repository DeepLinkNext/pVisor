//! Safe defaults for the resolved program, executor and Gateway routes.
mod files;

use super::config::{command_name, network_driver};
use pvisor::{FilesystemMode, GatewayMode, OverlayFsSettings, OverlayNetPolicy, RunConfig};
use pvisor_core::network::NetworkAccessRule;

pub(super) fn apply(config: &mut RunConfig) {
    config.run.profile = pvisor_core::RunProfile::Safe;
    config.run.pass_env.clear();
    config.filesystem = FilesystemMode::Sandbox;
    let overlay = config
        .overlayfs
        .get_or_insert_with(OverlayFsSettings::default);
    files::append(&mut overlay.access);

    let program = command_name(&config.run.command);
    let gateway_routes =
        config.gateway.mode == GatewayMode::Capture && !config.gateway.routes.is_empty();
    let hosts: &[&str] = if gateway_routes {
        &[]
    } else {
        match program {
            // Preserve the shell workflow's existing OpenAI grants. Explicit
            // --overlaynet-* overrides still take precedence after the preset.
            Some("codex" | "bash" | "sh" | "zsh" | "fish") => {
                &["api.openai.com", "chatgpt.com", "ab.chatgpt.com"]
            }
            Some("claude") => &["api.anthropic.com"],
            Some("gemini") => &["generativelanguage.googleapis.com"],
            // API-key OpenAI endpoints: https://zcode.z.ai/cn/docs/configuration
            // ZCode 872ad960de7e rewrites Anthropic endpoints to the shared
            // zcode.z.ai gateway; do not grant that gateway or object storage.
            Some("zcode") => &["api.z.ai", "open.bigmodel.cn"],
            _ => &[],
        }
    };
    let network = &mut config.overlaynet;
    network.mode = network_driver(config.run.executor);
    // Replace positive grants, retaining configured denials and bandwidth limits.
    network.policy = if hosts.is_empty() {
        OverlayNetPolicy::Deny
    } else {
        OverlayNetPolicy::Allowlist
    };
    network.allow.clear();
    network.rules = hosts
        .iter()
        .map(|host| NetworkAccessRule {
            host: (*host).into(),
            ports: vec![443],
            transports: Vec::new(),
            allow_private_ips: false,
        })
        .collect();
}
