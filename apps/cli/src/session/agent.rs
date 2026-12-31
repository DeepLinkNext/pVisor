//! Command-specific grants for the legacy safe spawn preset.
use super::config::command_name;
use pvisor::{GatewayMode, SessionConfig};
use pvisor_core::network::NetworkAccessRule;

pub(super) fn network_grants(config: &SessionConfig) -> Vec<NetworkAccessRule> {
    // Routed clients reach the model through Gateway, not a direct grant.
    if config.gateway.mode == GatewayMode::Capture && !config.gateway.routes.is_empty() {
        return Vec::new();
    }
    let hosts: &[&str] = match command_name(&config.task.command) {
        Some("codex" | "bash" | "sh" | "zsh" | "fish") => {
            &["api.openai.com", "chatgpt.com", "ab.chatgpt.com"]
        }
        Some("claude") => &["api.anthropic.com"],
        Some("gemini") => &["generativelanguage.googleapis.com"],
        _ => &[],
    };
    hosts
        .iter()
        .map(|host| NetworkAccessRule {
            host: (*host).into(),
            ports: vec![443],
            transports: Vec::new(),
            allow_private_ips: false,
        })
        .collect()
}
