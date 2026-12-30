use super::super::config::network_driver;
use pvisor::{OverlayNetPolicy, SessionConfig};
use pvisor_core::network::NetworkAccessRule;

pub(super) fn apply(config: &mut SessionConfig, grants: Vec<NetworkAccessRule>) {
    let network = &mut config.overlaynet;
    network.mode = network_driver(config.task.executor);
    // Replace positive grants, retaining configured denials and bandwidth limits.
    network.policy = if grants.is_empty() {
        OverlayNetPolicy::Deny
    } else {
        OverlayNetPolicy::Allowlist
    };
    network.allow.clear();
    network.rules = grants;
}

#[cfg(test)]
mod tests {
    use super::*;
    use pvisor_core::network::NetworkBandwidthLimit;

    #[test]
    fn empty_grants_replace_allows_but_preserve_restrictions() {
        let mut config = SessionConfig::default();
        config.task.command = vec!["sh".into()];
        let rule = NetworkAccessRule {
            host: "blocked.example".into(),
            ports: vec![443],
            transports: Vec::new(),
            allow_private_ips: false,
        };
        let limit = NetworkBandwidthLimit {
            host: None,
            port: None,
            bytes_per_second: 1024,
        };
        config.overlaynet.allow.push("old.example".into());
        config.overlaynet.rules.push(rule.clone());
        config.overlaynet.deny.push(rule.clone());
        config.overlaynet.limits.push(limit.clone());

        apply(&mut config, Vec::new());

        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
        assert!(config.overlaynet.allow.is_empty());
        assert!(config.overlaynet.rules.is_empty());
        assert_eq!(config.overlaynet.deny, [rule]);
        assert_eq!(config.overlaynet.limits, [limit]);
    }
}
