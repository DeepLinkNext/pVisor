//! Resource authorization policies and single-request decisions.

use crate::execution::*;
pub use crate::execution::{AccessEffect as ControlEffect, AccessReason as ControlReason};
use ipnet::IpNet;
use std::net::IpAddr;
use std::str::FromStr;

/// A controller's decision for one request, not evidence of an external effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlDecision {
    /// Requested access effect. The caller still owns enforcement.
    pub effect: ControlEffect,
    /// Reason matching the request's resource and effect.
    pub reason: ControlReason,
}

impl ControlDecision {
    /// Allow access; [`ControlRequest::decide`] checks the reason before dispatch.
    pub fn allowed(reason: ControlReason) -> Self {
        Self {
            effect: ControlEffect::Allow,
            reason,
        }
    }

    /// Deny access without dispatching an operation.
    pub fn denied(reason: ControlReason) -> Self {
        Self {
            effect: ControlEffect::Deny,
            reason,
        }
    }

    /// Inspect the effect of a validated decision.
    pub fn is_allowed(&self) -> bool {
        self.effect == ControlEffect::Allow
    }
}

pub enum ControlRequest<'a> {
    Network {
        policy: &'a NetworkGuard,
        request: &'a NetworkAccessRequest,
    },
    Model {
        policy: &'a ModelAccessPolicy,
        request: &'a ModelCallRequest,
    },
}

pub trait ControlController: Send + Sync {
    /// Return one decision without performing the requested action.
    fn authorize(&self, request: ControlRequest<'_>) -> ControlDecision;
}

impl ControlRequest<'_> {
    /// Reject contradictory or cross-resource answers from injected controllers.
    pub fn decide(self, controller: &dyn ControlController) -> anyhow::Result<ControlDecision> {
        use ControlReason::*;
        let model = matches!(self, Self::Model { .. });
        let decision = controller.authorize(self);
        let valid = match decision.reason {
            ModelAllowed => model && decision.is_allowed(),
            ModelNotAllowed | ProviderNotAllowed => model && !decision.is_allowed(),
            AmbientNetwork | TrustedLocal | NetworkAllowList => !model && decision.is_allowed(),
            ExplicitlyDenied => !decision.is_allowed(),
            NetworkDenied
            | NetworkAllowListEmpty
            | HostNotAllowed
            | PortNotAllowed
            | TransportNotAllowed
            | ResolvedAddressNotAllowed => !model && !decision.is_allowed(),
        };
        anyhow::ensure!(valid, "controller returned invalid authorization decision");
        Ok(decision)
    }
}

#[derive(Debug, Default)]
pub struct PolicyControlController;

impl ControlController for PolicyControlController {
    fn authorize(&self, request: ControlRequest<'_>) -> ControlDecision {
        match request {
            ControlRequest::Network { policy, request } => authorize_network(policy, request),
            ControlRequest::Model { policy, request } => authorize_model(policy, request),
        }
    }
}

fn authorize_network(policy: &NetworkGuard, request: &NetworkAccessRequest) -> ControlDecision {
    let host = NetworkHost::new(&request.host);
    authorize_network_with_host(policy, request, &host)
}

fn authorize_network_with_host(
    policy: &NetworkGuard,
    request: &NetworkAccessRequest,
    host: &NetworkHost,
) -> ControlDecision {
    if policy.denied(request, host) {
        return ControlDecision::denied(ControlReason::ExplicitlyDenied);
    }
    if let Some(fallback) = &policy.fallback {
        for (_, guard) in &policy.scopes {
            let decision = authorize_network_with_host(guard, request, host);
            if !decision.is_allowed() {
                return decision;
            }
        }
        let decision = authorize_network_with_host(fallback, request, host);
        return if decision.is_allowed() && !policy.scopes.is_empty() {
            ControlDecision::allowed(ControlReason::NetworkAllowList)
        } else {
            decision
        };
    }
    if policy.is_trusted(host) {
        return ControlDecision::allowed(ControlReason::TrustedLocal);
    }
    match policy.capability() {
        NetworkCapability::Scoped { .. } => unreachable!("selected guard is a leaf"),
        NetworkCapability::Ambient => ControlDecision::allowed(ControlReason::AmbientNetwork),
        NetworkCapability::Deny => ControlDecision::denied(ControlReason::NetworkDenied),
        // A resolution-only match does not constrain an otherwise ambient host.
        NetworkCapability::Policy {
            default_action: NetworkDefaultAction::Allow,
            ..
        } if !host.matches_any(&policy.rules) => {
            ControlDecision::allowed(ControlReason::AmbientNetwork)
        }
        NetworkCapability::AllowList { .. } | NetworkCapability::Policy { .. } => {
            policy.authorize_rules(request, host)
        }
    }
}

fn authorize_model(policy: &ModelAccessPolicy, request: &ModelCallRequest) -> ControlDecision {
    let model_allowed = policy.allowed_models.iter().any(|pattern| {
        model_matches(pattern, &request.client_model)
            || model_matches(pattern, &request.upstream_model)
    });
    if !model_allowed {
        return ControlDecision::denied(ControlReason::ModelNotAllowed);
    }
    if !policy.allowed_providers.is_empty()
        && !policy
            .allowed_providers
            .iter()
            .any(|provider| provider.eq_ignore_ascii_case(&request.provider))
    {
        return ControlDecision::denied(ControlReason::ProviderNotAllowed);
    }
    ControlDecision::allowed(ControlReason::ModelAllowed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkHostRule {
    Exact(String),
    WildcardSuffix(String),
    Ip(IpAddr),
    Cidr(IpNet),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkRule {
    pub host: NetworkHostRule,
    pub ports: Vec<u16>,
    pub transports: Vec<NetworkTransport>,
    pub allow_private_ips: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NetworkMatchFailure {
    Empty,
    Host,
    Port,
    Transport,
    ResolvedAddress,
}

// One normalized host and IP parse per evaluation, shared by all rules/scopes.
struct NetworkHost {
    name: String,
    ip: Option<IpAddr>,
}

impl NetworkHost {
    fn new(host: &str) -> Self {
        let name = normalize_host(host);
        let ip = name.parse().ok();
        Self { name, ip }
    }

    fn matches_any(&self, rules: &[NetworkRule]) -> bool {
        rules.iter().any(|rule| rule.matches_host(self, None))
    }
}

#[derive(Debug, Clone)]
pub struct NetworkGuard {
    capability: NetworkCapability,
    rules: Vec<NetworkRule>,
    deny_rules: Vec<NetworkRule>,
    trusted_hosts: Vec<String>,
    scopes: Vec<(crate::PolicyScope, NetworkGuard)>,
    fallback: Option<Box<NetworkGuard>>,
}

impl NetworkGuard {
    pub fn compile(
        capability: NetworkCapability,
        trusted_hosts: impl IntoIterator<Item = String>,
    ) -> anyhow::Result<Self> {
        let trusted_hosts: Vec<String> = trusted_hosts.into_iter().collect();
        let (scopes, fallback) = if let NetworkCapability::Scoped { layers, fallback } = &capability
        {
            let mut scopes = layers
                .iter()
                .map(|(scope, layer)| {
                    let guard = Self::compile(
                        NetworkCapability::Policy {
                            default_action: layer
                                .default_action
                                .unwrap_or(NetworkDefaultAction::Deny),
                            allow: layer.allow.clone(),
                            deny: layer.deny.clone(),
                            limits: layer.limits.clone(),
                        },
                        trusted_hosts.clone(),
                    )?;
                    Ok((*scope, guard))
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            scopes.sort_by_key(|(scope, _)| std::cmp::Reverse(*scope));
            anyhow::ensure!(
                !scopes.windows(2).any(|pair| pair[0].0 == pair[1].0),
                "network policy has duplicate scopes"
            );
            anyhow::ensure!(
                !matches!(**fallback, NetworkCapability::Scoped { .. }),
                "network policy fallback must be a leaf"
            );
            (
                scopes,
                Some(Box::new(Self::compile(
                    (**fallback).clone(),
                    trusted_hosts.clone(),
                )?)),
            )
        } else {
            (Vec::new(), None)
        };
        let rules = match &capability {
            NetworkCapability::AllowList { hosts, rules } => {
                let mut compiled = hosts
                    .iter()
                    .map(|host| parse_network_rule(host))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                compiled.extend(
                    rules
                        .iter()
                        .map(compile_network_rule)
                        .collect::<anyhow::Result<Vec<_>>>()?,
                );
                compiled
            }
            NetworkCapability::Policy { allow, .. } => allow
                .iter()
                .map(compile_network_rule)
                .collect::<anyhow::Result<Vec<_>>>()?,
            _ => Vec::new(),
        };
        let deny_rules = match &capability {
            NetworkCapability::Policy { deny, .. } => deny
                .iter()
                .map(compile_network_rule)
                .collect::<anyhow::Result<Vec<_>>>()?,
            _ => Vec::new(),
        };
        Ok(Self {
            scopes,
            fallback,
            capability,
            rules,
            deny_rules,
            trusted_hosts: trusted_hosts
                .into_iter()
                .map(|host| normalize_host(&host))
                .collect(),
        })
    }

    pub fn capability(&self) -> &NetworkCapability {
        &self.capability
    }

    pub fn rules(&self) -> &[NetworkRule] {
        &self.rules
    }

    fn authorize_rules(
        &self,
        request: &NetworkAccessRequest,
        host: &NetworkHost,
    ) -> ControlDecision {
        let reason = match evaluate_rules(&self.rules, request, host, true) {
            Ok(()) => return ControlDecision::allowed(ControlReason::NetworkAllowList),
            Err(NetworkMatchFailure::Empty) => ControlReason::NetworkAllowListEmpty,
            Err(NetworkMatchFailure::Host) => ControlReason::HostNotAllowed,
            Err(NetworkMatchFailure::Port) => ControlReason::PortNotAllowed,
            Err(NetworkMatchFailure::Transport) => ControlReason::TransportNotAllowed,
            Err(NetworkMatchFailure::ResolvedAddress) => ControlReason::ResolvedAddressNotAllowed,
        };
        ControlDecision::denied(reason)
    }

    fn denied(&self, request: &NetworkAccessRequest, host: &NetworkHost) -> bool {
        evaluate_rules(&self.deny_rules, request, host, false).is_ok()
            || self
                .scopes
                .iter()
                .any(|(_, guard)| guard.denied(request, host))
            || self
                .fallback
                .as_ref()
                .is_some_and(|guard| guard.denied(request, host))
    }

    fn is_trusted(&self, host: &NetworkHost) -> bool {
        self.trusted_hosts
            .iter()
            .any(|trusted| trusted == &host.name)
    }
}

fn evaluate_rules(
    rules: &[NetworkRule],
    request: &NetworkAccessRequest,
    host: &NetworkHost,
    enforce_resolved_address_safety: bool,
) -> Result<(), NetworkMatchFailure> {
    if rules.is_empty() {
        return Err(NetworkMatchFailure::Empty);
    }
    let mut host_matched = false;
    let mut port_matched = false;
    let mut transport_matched = false;
    for rule in rules {
        if !rule.matches_host(host, request.resolved_ip) {
            continue;
        }
        host_matched = true;
        if !rule.matches_port(request.port) {
            continue;
        }
        port_matched = true;
        if !rule.matches_transport(request.transport) {
            continue;
        }
        transport_matched = true;
        if !enforce_resolved_address_safety || rule.allows_resolved_address(request.resolved_ip) {
            return Ok(());
        }
    }
    // Preserve the furthest matching stage across rules for denial diagnostics.
    Err(if !host_matched {
        if request.resolved_ip.is_some() {
            NetworkMatchFailure::ResolvedAddress
        } else {
            NetworkMatchFailure::Host
        }
    } else if !port_matched {
        NetworkMatchFailure::Port
    } else if !transport_matched {
        NetworkMatchFailure::Transport
    } else {
        NetworkMatchFailure::ResolvedAddress
    })
}

impl NetworkRule {
    fn matches_host(&self, host: &NetworkHost, resolved_ip: Option<IpAddr>) -> bool {
        match &self.host {
            NetworkHostRule::Exact(allowed) => host.name == *allowed,
            NetworkHostRule::WildcardSuffix(suffix) => {
                host.name.ends_with(suffix)
                    && host.name.len() > suffix.len()
                    && host.name.as_bytes()[host.name.len() - suffix.len() - 1] == b'.'
            }
            NetworkHostRule::Ip(_) | NetworkHostRule::Cidr(_) => host
                .ip
                .into_iter()
                .chain(resolved_ip)
                .any(|ip| self.matches_ip(ip)),
        }
    }

    fn matches_port(&self, port: Option<u16>) -> bool {
        self.ports.is_empty() || port.is_some_and(|port| self.ports.contains(&port))
    }

    fn matches_transport(&self, transport: NetworkTransport) -> bool {
        self.transports.is_empty() || self.transports.contains(&transport)
    }

    fn allows_resolved_address(&self, resolved_ip: Option<IpAddr>) -> bool {
        let Some(ip) = resolved_ip else {
            return true;
        };
        match &self.host {
            NetworkHostRule::Ip(_) | NetworkHostRule::Cidr(_) => self.matches_ip(ip),
            NetworkHostRule::Exact(_) | NetworkHostRule::WildcardSuffix(_) => {
                is_public_egress_ip(ip) || (self.allow_private_ips && is_opt_in_private_ip(ip))
            }
        }
    }

    fn matches_ip(&self, ip: IpAddr) -> bool {
        // IPv4 and its mapped IPv6 spelling reach the same destination.
        let canonical = |ip| match ip {
            IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or(IpAddr::V6(ip), IpAddr::V4),
            ip => ip,
        };
        match &self.host {
            NetworkHostRule::Ip(allowed) => canonical(ip) == canonical(*allowed),
            NetworkHostRule::Cidr(network) => {
                let ip = canonical(ip);
                network.contains(&ip)
                    || matches!(ip, IpAddr::V4(ip) if network.contains(&IpAddr::V6(ip.to_ipv6_mapped())))
            }
            _ => false,
        }
    }
}

fn is_opt_in_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return is_opt_in_private_ip(IpAddr::V4(mapped));
            }
            ip.is_loopback() || ip.segments()[0] & 0xfe00 == 0xfc00
        }
    }
}

pub fn normalize_host(host: &str) -> String {
    let mut host = host
        .trim()
        .trim_matches(|character| character == '[' || character == ']')
        .to_ascii_lowercase();
    host.truncate(host.trim_end_matches('.').len());
    host
}

pub fn parse_network_rule(raw: &str) -> anyhow::Result<NetworkRule> {
    compile_network_rule(&NetworkAccessRule {
        host: raw.to_string(),
        ports: Vec::new(),
        transports: Vec::new(),
        allow_private_ips: false,
    })
}

fn compile_network_rule(rule: &NetworkAccessRule) -> anyhow::Result<NetworkRule> {
    if rule.ports.contains(&0) {
        anyhow::bail!("network rule ports must not contain zero");
    }
    let mut ports = rule.ports.clone();
    ports.sort_unstable();
    ports.dedup();
    let mut transports = rule.transports.clone();
    transports.dedup();

    let host = parse_network_host_rule(&rule.host)?;
    Ok(NetworkRule {
        host,
        ports,
        transports,
        allow_private_ips: rule.allow_private_ips,
    })
}

fn parse_network_host_rule(raw: &str) -> anyhow::Result<NetworkHostRule> {
    let entry = raw.trim();
    if entry.is_empty() {
        anyhow::bail!("network allowlist entry must not be empty");
    }
    if entry.contains("://") || entry.contains(']') || entry.contains('[') {
        anyhow::bail!(
            "network allowlist entry `{entry}` must be a hostname, `*.suffix`, IP, or CIDR"
        );
    }
    if entry.contains('/') && IpNet::from_str(entry).is_err() {
        anyhow::bail!(
            "network allowlist entry `{entry}` must be a hostname, `*.suffix`, IP, or CIDR"
        );
    }
    if let Some((host, port)) = entry.rsplit_once(':')
        && !host.is_empty()
        && port.chars().all(|character| character.is_ascii_digit())
        && !entry.contains('/')
        && host.parse::<IpAddr>().is_err()
        && !host.contains(':')
    {
        anyhow::bail!("network allowlist entry `{entry}` must not include a port");
    }
    if let Some(suffix) = entry.strip_prefix("*.") {
        let suffix = normalize_host(suffix);
        if suffix.is_empty() || suffix.contains('*') || suffix.parse::<IpAddr>().is_ok() {
            anyhow::bail!("invalid wildcard network allowlist entry `{entry}`");
        }
        return Ok(NetworkHostRule::WildcardSuffix(suffix));
    }
    if entry.contains('*') {
        anyhow::bail!("only leading `*.suffix` host wildcards are supported");
    }
    if let Ok(network) = IpNet::from_str(entry) {
        if entry.contains('/') {
            return Ok(NetworkHostRule::Cidr(network));
        }
        return Ok(NetworkHostRule::Ip(network.addr()));
    }
    if let Ok(ip) = IpAddr::from_str(entry) {
        return Ok(NetworkHostRule::Ip(ip));
    }
    let host = normalize_host(entry);
    if host.is_empty() || host.contains(':') {
        anyhow::bail!("invalid network allowlist hostname `{entry}`");
    }
    Ok(NetworkHostRule::Exact(host))
}

pub fn host_matches(host: &str, rules: &[NetworkRule]) -> bool {
    !rules.is_empty() && NetworkHost::new(host).matches_any(rules)
}

/// Whether an address is suitable as the destination of a hostname rule
/// without an explicit private-address opt-in.
pub fn is_public_egress_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            octets[0] != 0
                && !ip.is_loopback()
                && !ip.is_private()
                && !ip.is_link_local()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && !(octets[0] == 100 && (64..=127).contains(&octets[1]))
                && !(octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
                && !(octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
                && !(octets[0] == 198 && (18..=19).contains(&octets[1]))
                && !(octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
                && !(octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
                && octets[0] < 240
        }
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return is_public_egress_ip(IpAddr::V4(mapped));
            }
            let segments = ip.segments();
            // Reject non-global unicast space before applying narrower carveouts.
            (segments[0] & 0xe000 == 0x2000)
                && !(segments[0] == 0x2001 && segments[1] <= 0x01ff)
                && !(segments[0] == 0x2001 && segments[1] == 0x0db8)
                && segments[0] != 0x2002
                && !(segments[0] == 0x3fff && segments[1] & 0xf000 == 0)
        }
    }
}

use crate::gateway::model_matches;

pub fn is_host_connector_alias(host: &str, address: IpAddr) -> bool {
    if host.parse::<IpAddr>().is_ok() {
        return false;
    }
    let IpAddr::V4(address) = address else {
        return false;
    };
    let octets = address.octets();
    octets[0] == 198 && (octets[1] == 18 || octets[1] == 19)
}

pub fn forbidden_vm_egress_address(address: IpAddr) -> bool {
    let IpAddr::V4(address) = address else {
        return true;
    };
    let [a, b, c, _] = address.octets();
    address.is_unspecified()
        || address.is_broadcast()
        || address.is_multicast()
        || address.is_link_local()
        || a == 0
        || a >= 224
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NetworkTransport;

    fn network_request(host: &str) -> NetworkAccessRequest {
        NetworkAccessRequest {
            session_id: None,
            execution_id: None,
            host: host.into(),
            port: Some(443),
            transport: NetworkTransport::TcpTunnel,
            resolved_ip: None,
        }
    }

    #[test]
    fn mixed_rules_preserve_denial_stages_without_combining_grants() {
        let rule = |host: &str, port, transport, allow_private_ips| NetworkAccessRule {
            host: host.into(),
            ports: vec![port],
            transports: vec![transport],
            allow_private_ips,
        };
        let rules = [
            rule("other.example", 443, NetworkTransport::TcpTunnel, true),
            rule("api.example.com", 8443, NetworkTransport::Https, true),
            rule("api.example.com", 443, NetworkTransport::Https, true),
            rule("api.example.com", 443, NetworkTransport::TcpTunnel, false),
            rule("api.example.com", 443, NetworkTransport::TcpTunnel, true),
        ];
        let expected = [
            ControlReason::NetworkAllowListEmpty,
            ControlReason::ResolvedAddressNotAllowed,
            ControlReason::PortNotAllowed,
            ControlReason::TransportNotAllowed,
            ControlReason::ResolvedAddressNotAllowed,
            ControlReason::NetworkAllowList,
        ];
        let mut request = network_request(" API.EXAMPLE.COM... ");
        request.resolved_ip = Some("127.0.0.1".parse().unwrap());
        for (count, reason) in expected.into_iter().enumerate() {
            for reverse in [false, true] {
                let mut rules = rules[..count].to_vec();
                if reverse {
                    rules.reverse();
                }
                for capability in [
                    NetworkCapability::AllowList {
                        hosts: vec![],
                        rules: rules.clone(),
                    },
                    NetworkCapability::Policy {
                        default_action: NetworkDefaultAction::Deny,
                        allow: rules,
                        deny: vec![],
                        limits: vec![],
                    },
                ] {
                    let guard = NetworkGuard::compile(capability, Vec::new()).unwrap();
                    let decision = authorize_network(&guard, &request);
                    assert_eq!(decision.reason, reason, "count={count}, reverse={reverse}");
                    assert_eq!(decision.is_allowed(), count == 5);
                    if count == 1 {
                        assert_eq!(
                            authorize_network(&guard, &network_request("api.example.com")).reason,
                            ControlReason::HostNotAllowed
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn normalized_hosts_keep_wildcard_boundaries_and_ip_equivalence() {
        let rules = ["*.example.com", "127.0.0.1"].map(|host| parse_network_rule(host).unwrap());
        for (host, expected) in [
            (" API.Example.COM... ", true),
            ("example.com", false),
            ("badexample.com", false),
            ("example.com.evil", false),
            (" [::FFFF:127.0.0.1] ", true),
            ("[::1]", false),
        ] {
            assert_eq!(host_matches(host, &rules), expected, "{host}");
        }
        assert!(!host_matches("api.example.com", &[]));
    }

    #[test]
    fn default_allow_restricts_logical_hosts_but_not_resolution_only_matches() {
        let guard = NetworkGuard::compile(
            NetworkCapability::Policy {
                default_action: NetworkDefaultAction::Allow,
                allow: vec![NetworkAccessRule {
                    host: "8.8.8.8".into(),
                    ports: vec![8443],
                    transports: vec![NetworkTransport::Https],
                    allow_private_ips: false,
                }],
                deny: vec![],
                limits: vec![],
            },
            Vec::new(),
        )
        .unwrap();
        let mut request = network_request("unlisted.example");
        request.resolved_ip = Some("8.8.8.8".parse().unwrap());
        assert_eq!(
            authorize_network(&guard, &request).reason,
            ControlReason::AmbientNetwork
        );
        request.host = "8.8.8.8".into();
        assert_eq!(
            authorize_network(&guard, &request).reason,
            ControlReason::PortNotAllowed
        );
    }

    #[test]
    fn network_policy_keeps_controller_restrictions_and_preflight() {
        use crate::network::{DenyReason, NetworkConfig, NetworkPolicy};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Controller {
            calls: AtomicUsize,
            decision: ControlDecision,
        }
        impl ControlController for Controller {
            fn authorize(&self, request: ControlRequest<'_>) -> ControlDecision {
                let ControlRequest::Network { request, .. } = request else {
                    panic!("expected network request");
                };
                assert_eq!(request.host, " API.EXAMPLE.COM. ");
                self.calls.fetch_add(1, Ordering::Relaxed);
                self.decision
            }
        }
        let request = network_request(" API.EXAMPLE.COM. ");
        let policy = NetworkPolicy::compile(&NetworkConfig {
            capability: Some(NetworkCapability::AllowList {
                hosts: vec!["api.example.com".into()],
                rules: vec![],
            }),
            ..Default::default()
        })
        .unwrap();
        let mut controller = Controller {
            calls: AtomicUsize::new(0),
            decision: ControlDecision::denied(ControlReason::NetworkDenied),
        };
        assert_eq!(
            policy.authorize(&controller, &request),
            Err(DenyReason::NoNetwork)
        );
        assert_eq!(controller.calls.load(Ordering::Relaxed), 1);
        controller.decision = ControlDecision::allowed(ControlReason::NetworkDenied);
        assert_eq!(
            policy.authorize(&controller, &request),
            Err(DenyReason::InvalidController)
        );
        let denied = NetworkPolicy::compile(&NetworkConfig {
            capability: Some(NetworkCapability::Deny),
            ..Default::default()
        })
        .unwrap();
        controller.decision = ControlDecision::allowed(ControlReason::AmbientNetwork);
        assert_eq!(
            denied.authorize(&controller, &request),
            Err(DenyReason::NoNetwork)
        );
        assert_eq!(controller.calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn authorization_returns_one_decision() {
        let controller = PolicyControlController;
        let guard = NetworkGuard::compile(NetworkCapability::Deny, Vec::new()).unwrap();
        let decision = controller.authorize(ControlRequest::Network {
            policy: &guard,
            request: &network_request("example.com"),
        });
        assert_eq!(
            decision,
            ControlDecision::denied(ControlReason::NetworkDenied)
        );
    }

    #[test]
    fn policy_controller_handles_network_and_model_resources() {
        let controller = PolicyControlController;
        let guard = NetworkGuard::compile(
            NetworkCapability::AllowList {
                hosts: vec!["*.example.com".into(), "10.0.0.0/8".into()],
                rules: Vec::new(),
            },
            Vec::new(),
        )
        .unwrap();
        assert!(
            controller
                .authorize(ControlRequest::Network {
                    policy: &guard,
                    request: &network_request("api.example.com"),
                })
                .is_allowed()
        );

        let policy = ModelAccessPolicy {
            allowed_models: vec!["claude-*".into()],
            allowed_providers: vec!["anthropic".into()],
        };
        let request = ModelCallRequest {
            session_id: None,
            execution_id: None,
            call_id: "call-1".into(),
            client_model: "claude-sonnet".into(),
            upstream_model: "claude-sonnet".into(),
            provider: "anthropic".into(),
            protocol: "messages".into(),
            upstream_host: "api.anthropic.com".into(),
        };
        assert!(
            controller
                .authorize(ControlRequest::Model {
                    policy: &policy,
                    request: &request,
                })
                .is_allowed()
        );
    }

    #[test]
    fn loopback_is_only_trusted_when_explicitly_configured() {
        let controller = PolicyControlController;
        let denied = NetworkGuard::compile(NetworkCapability::Deny, Vec::new()).unwrap();
        assert!(
            !controller
                .authorize(ControlRequest::Network {
                    policy: &denied,
                    request: &network_request("127.0.0.1"),
                })
                .is_allowed()
        );

        let trusted = NetworkGuard::compile(NetworkCapability::Deny, ["127.0.0.1".into()]).unwrap();
        let transition = controller.authorize(ControlRequest::Network {
            policy: &trusted,
            request: &network_request("127.0.0.1"),
        });
        assert!(transition.is_allowed());
        assert_eq!(transition.reason, ControlReason::TrustedLocal);
    }

    #[test]
    fn structured_rules_constrain_port_transport_and_resolved_address() {
        let controller = PolicyControlController;
        let guard = NetworkGuard::compile(
            NetworkCapability::AllowList {
                hosts: Vec::new(),
                rules: vec![NetworkAccessRule {
                    host: "api.example.com".into(),
                    ports: vec![443],
                    transports: vec![NetworkTransport::Https],
                    allow_private_ips: false,
                }],
            },
            Vec::new(),
        )
        .unwrap();
        let decide = |port, transport, resolved_ip| {
            controller.authorize(ControlRequest::Network {
                policy: &guard,
                request: &NetworkAccessRequest {
                    session_id: None,
                    execution_id: None,
                    host: "api.example.com".into(),
                    port: Some(port),
                    transport,
                    resolved_ip,
                },
            })
        };

        assert!(
            decide(
                443,
                NetworkTransport::Https,
                Some("93.184.216.34".parse().unwrap())
            )
            .is_allowed()
        );
        assert_eq!(
            decide(
                8443,
                NetworkTransport::Https,
                Some("93.184.216.34".parse().unwrap())
            )
            .reason,
            ControlReason::PortNotAllowed
        );
        assert_eq!(
            decide(
                443,
                NetworkTransport::TcpTunnel,
                Some("93.184.216.34".parse().unwrap())
            )
            .reason,
            ControlReason::TransportNotAllowed
        );
        assert_eq!(
            decide(
                443,
                NetworkTransport::Https,
                Some("127.0.0.1".parse().unwrap())
            )
            .reason,
            ControlReason::ResolvedAddressNotAllowed
        );
    }

    #[test]
    fn explicit_ip_and_private_opt_in_allow_private_destinations() {
        let controller = PolicyControlController;
        for rule in [
            NetworkAccessRule {
                host: "127.0.0.1".into(),
                ports: vec![8080],
                transports: vec![NetworkTransport::Http],
                allow_private_ips: false,
            },
            NetworkAccessRule {
                host: "local.example".into(),
                ports: vec![8080],
                transports: vec![NetworkTransport::Http],
                allow_private_ips: true,
            },
        ] {
            let host = rule.host.clone();
            let guard = NetworkGuard::compile(
                NetworkCapability::AllowList {
                    hosts: Vec::new(),
                    rules: vec![rule],
                },
                Vec::new(),
            )
            .unwrap();
            let transition = controller.authorize(ControlRequest::Network {
                policy: &guard,
                request: &NetworkAccessRequest {
                    session_id: None,
                    execution_id: None,
                    host,
                    port: Some(8080),
                    transport: NetworkTransport::Http,
                    resolved_ip: Some("127.0.0.1".parse().unwrap()),
                },
            });
            assert!(transition.is_allowed());
        }
    }

    #[test]
    fn address_classifier_rejects_local_and_metadata_ranges() {
        for address in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "192.0.2.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::1",
            "::ffff:127.0.0.1",
            "fc00::1",
            "fe80::1",
            "::192.0.2.1",
            "2001::1",
            "2001:db8::1",
            "2002::1",
            "3fff::1",
        ] {
            assert!(!is_public_egress_ip(address.parse().unwrap()), "{address}");
        }
        assert!(is_public_egress_ip("1.1.1.1".parse().unwrap()));
        assert!(is_public_egress_ip("8.8.8.8".parse().unwrap()));
        assert!(is_public_egress_ip("2001:4860:4860::8888".parse().unwrap()));
        assert!(is_public_egress_ip("2606:4700:4700::1111".parse().unwrap()));
    }

    #[test]
    fn private_opt_in_does_not_include_link_local_or_special_addresses() {
        assert!(is_opt_in_private_ip("10.0.0.1".parse().unwrap()));
        assert!(is_opt_in_private_ip("127.0.0.1".parse().unwrap()));
        assert!(is_opt_in_private_ip("fc00::1".parse().unwrap()));
        assert!(!is_opt_in_private_ip("169.254.169.254".parse().unwrap()));
        assert!(!is_opt_in_private_ip("224.0.0.1".parse().unwrap()));
        assert!(!is_opt_in_private_ip("fe80::1".parse().unwrap()));
    }
}
