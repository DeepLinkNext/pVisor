use super::super::config::{command_name, network_driver};
use pvisor::{GatewayMode, OverlayNetPolicy, RunConfig};
use pvisor_core::network::NetworkAccessRule;

fn agent_hosts(program: Option<&str>) -> &'static [&'static str] {
    match program {
        Some("codex" | "bash" | "sh" | "zsh" | "fish") => {
            &["api.openai.com", "chatgpt.com", "ab.chatgpt.com"]
        }
        Some("claude") => &["api.anthropic.com"],
        Some("gemini") => &["generativelanguage.googleapis.com"],
        _ => &[],
    }
}

pub(super) fn apply(config: &mut RunConfig, agent_defaults: bool) {
    let gateway_routes =
        config.gateway.mode == GatewayMode::Capture && !config.gateway.routes.is_empty();
    let hosts = if agent_defaults && !gateway_routes {
        agent_hosts(command_name(&config.run.command))
    } else {
        &[]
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
