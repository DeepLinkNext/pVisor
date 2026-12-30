use pvisor::{NetworkDriverConfig, OverlayNetMode, PVisor};
use pvisor_core::{
    EnforcementPlanLevel, NetworkAccessRule, NetworkBandwidthLimit, NetworkCapability,
    NetworkConfig, NetworkDefaultAction, NetworkMode, NetworkPolicyLayer, SessionSpec,
};
use rstest::rstest;

fn proxy(config: NetworkConfig) -> PVisor {
    PVisor::builder()
        .network(NetworkDriverConfig::new(OverlayNetMode::Proxy, config))
        .build()
}

fn request(capability: NetworkCapability) -> SessionSpec {
    let mut spec = SessionSpec::process("network-preview", "agent", "true");
    spec.capabilities.network = capability;
    spec
}

fn check_preview(
    runtime: &PVisor,
    spec: SessionSpec,
    marker: &str,
    action: &str,
) -> pvisor::ImplantPlan {
    let plan = runtime.plan_for(&spec);
    let operation = runtime.resolve_operation(spec).unwrap();
    let network = operation
        .rules
        .iter()
        .find(|r| r.id == "net.aggregate")
        .unwrap();
    assert_eq!(network.action, action);
    assert_eq!(
        network.enforcement_plan.level,
        EnforcementPlanLevel::Cooperative
    );
    assert_eq!(plan.env["PVISOR_NETWORK_POLICY"], marker);
    assert_eq!(plan.env["PVISOR_OVERLAYNET_STRENGTH"], "cooperative");
    assert!(!plan.env.contains_key("HTTP_PROXY"));
    plan
}

#[rstest]
#[case::offline_overrides_ambient(NetworkMode::NoNetwork, NetworkCapability::Ambient, "deny", true)]
#[case::offline_deny(NetworkMode::NoNetwork, NetworkCapability::Deny, "deny", false)]
#[case::public_ambient(NetworkMode::Public, NetworkCapability::Ambient, "ambient", false)]
#[case::public_overrides_deny(NetworkMode::Public, NetworkCapability::Deny, "ambient", true)]
fn proxy_preview_matches_operation(
    #[case] mode: NetworkMode,
    #[case] requested: NetworkCapability,
    #[case] expected: &str,
    #[case] changed: bool,
) {
    let runtime = proxy(NetworkConfig {
        mode,
        ..Default::default()
    });
    let plan = check_preview(&runtime, request(requested), expected, expected);
    assert_eq!(plan.notes.iter().any(|n| n.contains("overridden")), changed);
}

#[test]
fn scoped_request_precedes_driver_and_context_requires_a_driver() {
    let layer = NetworkPolicyLayer {
        default_action: Some(NetworkDefaultAction::Deny),
        ..Default::default()
    };
    let mut spec = request(NetworkCapability::Ambient);
    spec.policies.session.network = Some(layer);
    let runtime = proxy(NetworkConfig::default());
    check_preview(&runtime, spec.clone(), "scoped", "policy");
    let scoped = spec.policies.network(NetworkCapability::Deny);
    check_preview(&runtime, request(scoped), "scoped", "policy");
    let error = PVisor::new().resolve_operation(spec).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("requires a configured network driver")
    );
}

#[test]
fn preview_does_not_replace_fallible_policy_validation() {
    let runtime = proxy(NetworkConfig {
        limits: vec![NetworkBandwidthLimit {
            host: None,
            port: None,
            bytes_per_second: 0,
        }],
        ..Default::default()
    });
    let spec = request(NetworkCapability::Deny);
    assert_eq!(
        runtime.plan_for(&spec).env["PVISOR_NETWORK_POLICY"],
        "default-allow"
    );
    let error = runtime.resolve_operation(spec).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("bandwidth limit must be greater than zero")
    );
}

#[test]
fn structured_markers_preserve_rules_and_limits() {
    let rule = |host: &str| NetworkAccessRule {
        host: host.into(),
        ports: vec![443],
        transports: vec![],
        allow_private_ips: false,
    };
    let allow = vec![rule("api.example.com")];
    let deny = vec![rule("blocked.example.com")];
    let limits = vec![NetworkBandwidthLimit {
        host: None,
        port: None,
        bytes_per_second: 4096,
    }];
    let runtime = proxy(NetworkConfig {
        mode: NetworkMode::Allowlist,
        allowed_hosts: vec!["legacy.example.com".into()],
        rules: allow.clone(),
        ..Default::default()
    });
    let plan = check_preview(
        &runtime,
        request(NetworkCapability::Ambient),
        "allowlist",
        "policy",
    );
    assert_eq!(plan.env["PVISOR_NETWORK_ALLOWLIST"], "legacy.example.com");
    assert_eq!(
        plan.env["PVISOR_NETWORK_RULES"],
        serde_json::to_string(&allow).unwrap()
    );
    for (mode, label) in [
        (NetworkMode::Public, "default-allow"),
        (NetworkMode::Allowlist, "default-deny"),
    ] {
        let runtime = proxy(NetworkConfig {
            mode,
            rules: allow.clone(),
            deny_rules: deny.clone(),
            limits: limits.clone(),
            ..Default::default()
        });
        let plan = check_preview(&runtime, request(NetworkCapability::Deny), label, "policy");
        assert_eq!(
            plan.env["PVISOR_NETWORK_RULES"],
            serde_json::to_string(&allow).unwrap()
        );
        assert_eq!(
            plan.env["PVISOR_NETWORK_DENY"],
            serde_json::to_string(&deny).unwrap()
        );
        assert_eq!(
            plan.env["PVISOR_NETWORK_LIMITS"],
            serde_json::to_string(&limits).unwrap()
        );
        assert!(!plan.env.contains_key("PVISOR_NETWORK_ALLOWLIST"));
    }
}

#[rstest]
#[case::default_allow(NetworkDefaultAction::Allow, "allow")]
#[case::default_deny(NetworkDefaultAction::Deny, "deny")]
fn policy_is_not_reinterpreted_as_transport_defaults(
    #[case] default_action: NetworkDefaultAction,
    #[case] action: &str,
    #[values(false, true)] limited: bool,
) {
    let runtime = PVisor::new();
    let rule = NetworkAccessRule {
        host: "api.example.com".into(),
        ports: vec![443],
        transports: vec![],
        allow_private_ips: false,
    };
    let spec = request(NetworkCapability::Policy {
        default_action,
        allow: vec![rule.clone()],
        deny: vec![],
        limits: limited
            .then_some(NetworkBandwidthLimit {
                host: None,
                port: None,
                bytes_per_second: 100,
            })
            .into_iter()
            .collect(),
    });
    let plan = runtime.plan_for(&spec);
    assert_eq!(
        plan.env["PVISOR_NETWORK_POLICY"],
        format!("default-{action}")
    );
    let operation = runtime.resolve_operation(spec).unwrap();
    let decision = |id| operation.rules.iter().find(|r| r.id == id).unwrap();
    assert_eq!(decision("net.default").action, action);
    assert_eq!(
        decision("net.allow.rule.0").target,
        serde_json::to_string(&rule).unwrap()
    );
}

#[cfg(feature = "gateway")]
#[test]
fn gateway_policy_is_the_fallback_when_no_driver_is_configured() {
    let mut gateway = pvisor_gateway::config::ProxyConfig::from_toml_str(
        r#"listen = "127.0.0.1:19081"
admin_listen = "127.0.0.1:19876"
agent_id = "test"
models = []"#,
    )
    .unwrap();
    gateway.network.mode = NetworkMode::NoNetwork;
    let runtime = PVisor::builder()
        .gateway(pvisor::GatewayDriverConfig::new(gateway))
        .build();
    check_preview(
        &runtime,
        request(NetworkCapability::Ambient),
        "deny",
        "deny",
    );
}
