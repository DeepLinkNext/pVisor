//! Pure Session lifecycle and policy contracts. Owners provide leases and persistence.
use crate::{
    FileAccessPolicy, NetworkAccessRule, NetworkBandwidthLimit, NetworkCapability,
    NetworkDefaultAction,
};
use serde::{Deserialize, Serialize};

/// One Session identity and its current phase. The adapter retains native
/// resources, storage leases and the selected generation. A shim task uses
/// single-process ordering because it cannot cold restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLifecycle<Phase = SessionState> {
    /// Logical identity, stable across executions of the same Session.
    #[serde(rename = "run_id")]
    pub id: String,
    /// Last confirmed phase under the owner's execution fence.
    pub state: Phase,
}

impl<Phase> SessionLifecycle<Phase> {
    /// Bind the selected identity and observed phase without doing I/O.
    pub fn new(id: String, state: Phase) -> Self {
        Self { id, state }
    }
}

impl SessionLifecycle {
    /// Admit one fresh task before binding control endpoints. Rejections have no effect.
    pub fn start_task(&mut self, id: &crate::SessionId) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.id.is_empty() && self.id == id.as_str() && self.state == SessionState::Created,
            "task does not match the pending Session"
        );
        self.state = SessionState::Starting;
        Ok(())
    }

    /// Apply one container observation, preserving the current phase on error.
    pub fn container(&mut self, change: ContainerTransition) -> anyhow::Result<SessionState> {
        anyhow::ensure!(!self.id.is_empty(), "missing container Session identity");
        self.state = self.state.container_transition(change)?;
        Ok(self.state)
    }
}

/// Durable Session phase. A live VM pause is not a durable suspension.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// A persistent instance exists without an admitted Execution.
    Created,
    /// A cold Execution was admitted but has not acknowledged readiness.
    Starting,
    /// The Session owner is retaining resources while waiting to restart.
    Restarting,
    /// The selected Execution owns live execution.
    Running,
    /// Suspension was admitted; native termination is not yet confirmed.
    Suspending,
    /// A completion receipt grants continuation from the sealed head.
    Suspended,
    /// A successor was admitted but has not confirmed startup.
    Restoring,
    /// Execution ended or continuation rights were explicitly withdrawn.
    Terminal,
    /// An admitted outcome lacks sufficient completion evidence.
    Unknown,
}

impl std::fmt::Display for SessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Created => "created",
            Self::Starting => "starting",
            Self::Restarting => "restarting",
            Self::Running => "running",
            Self::Suspending => "suspending",
            Self::Suspended => "suspended",
            Self::Restoring => "restoring",
            Self::Terminal => "terminal",
            Self::Unknown => "unknown",
        })
    }
}

/// Events admitted by a container owner after checking its generation and lease.
#[derive(Clone, Copy, Debug)]
pub enum ContainerTransition {
    /// Explicit cold start with a new owner.
    Start,
    /// Replacement after proving the old owner is gone.
    ReplaceAbandoned,
    /// The current guest acknowledged launch.
    Ready,
    /// Observed exit, including an exit before readiness.
    Exit(i32),
    /// Retain the supervisor while waiting to retry.
    Backoff,
    /// New generation of the same supervisor.
    Retry,
    /// Stop during retry backoff.
    CancelRetry,
}

impl SessionState {
    /// Check phase ordering only. Never grants control or proves completion.
    pub fn container_transition(self, change: ContainerTransition) -> anyhow::Result<Self> {
        use ContainerTransition::*;
        use SessionState::*;
        Ok(match (self, change) {
            (Created | Terminal, Start)
            | (Starting | Running | Restarting, ReplaceAbandoned)
            | (Restarting, Retry) => Starting,
            (Starting, Ready) => Running,
            (Starting | Running, Exit(_)) | (Restarting, CancelRetry) => Terminal,
            (Terminal, Backoff) => Restarting,
            _ => anyhow::bail!("invalid container transition {change:?} from {self}"),
        })
    }
}

/// Single process inside a Session. Unlike a restartable container, a stopped
/// process cannot be admitted again. Used for both init and attached execs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionProcess {
    /// Created, possibly with a preallocated PID.
    Created,
    /// A start acknowledgement was received.
    Running,
    /// The first exit notification was received.
    Stopped,
}

impl SessionProcess {
    /// Record start once. A late acknowledgement cannot revive a stopped process.
    pub fn start(&mut self) -> bool {
        if *self != Self::Created {
            return false;
        }
        *self = Self::Running;
        true
    }

    /// Record exit even before startup. Repeats must not replace the first result.
    pub fn stop(&mut self) -> bool {
        if *self == Self::Stopped {
            return false;
        }
        *self = Self::Stopped;
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyScope {
    User,
    Workspace,
    Session,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkPolicyLayer {
    /// Unmatched targets are denied unless this layer explicitly defaults to allow.
    pub default_action: Option<NetworkDefaultAction>,
    pub allow: Vec<NetworkAccessRule>,
    pub deny: Vec<NetworkAccessRule>,
    pub limits: Vec<NetworkBandwidthLimit>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyLayer {
    pub network: Option<NetworkPolicyLayer>,
    pub filesystem: Option<FileAccessPolicy>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionPolicies {
    pub session: PolicyLayer,
    pub workspace: PolicyLayer,
    pub user: PolicyLayer,
}
impl SessionPolicies {
    pub fn scopes(&self) -> [(PolicyScope, &PolicyLayer); 3] {
        [
            (PolicyScope::Session, &self.session),
            (PolicyScope::Workspace, &self.workspace),
            (PolicyScope::User, &self.user),
        ]
    }
    pub fn network(&self, fallback: NetworkCapability) -> NetworkCapability {
        let mut layers: Vec<_> = self
            .scopes()
            .into_iter()
            .filter_map(|(scope, layer)| layer.network.clone().map(|policy| (scope, policy)))
            .collect();
        let mut base = fallback;
        while let NetworkCapability::Scoped {
            layers: inherited,
            fallback,
        } = base
        {
            for (scope, policy) in inherited {
                if !layers.iter().any(|(existing, _)| *existing == scope) {
                    layers.push((scope, policy));
                }
            }
            base = *fallback;
        }
        layers.sort_by_key(|(scope, _)| std::cmp::Reverse(*scope));
        if layers.is_empty() {
            base
        } else {
            NetworkCapability::Scoped {
                layers,
                fallback: Box::new(base),
            }
        }
    }
    pub fn filesystem(&self, fallback: &FileAccessPolicy) -> FileAccessPolicy {
        FileAccessPolicy::layered(
            self.scopes().into_iter().filter_map(|(scope, layer)| {
                layer.filesystem.as_ref().map(|policy| (scope, policy))
            }),
            fallback,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_admission_is_bound_to_identity_and_single_use() {
        let mut session = SessionLifecycle::new("owner".into(), SessionState::Created);
        assert!(session.start_task(&crate::SessionId::new("other")).is_err());
        assert_eq!(session.state, SessionState::Created);
        let id = crate::SessionId::new("owner");
        session.start_task(&id).unwrap();
        assert!(session.start_task(&id).is_err());
        assert_eq!(session.state, SessionState::Starting);
    }

    #[test]
    fn session_profiles_reject_out_of_order_acknowledgements() {
        use ContainerTransition::*;
        let starting = SessionState::Created.container_transition(Start).unwrap();
        let ended = starting.container_transition(Exit(7)).unwrap();
        assert_eq!(ended, SessionState::Terminal);
        assert!(ended.container_transition(Ready).is_err());
        assert!(ended.container_transition(Retry).is_err());
        assert!(SessionState::Unknown.container_transition(Start).is_err());
        let retry = ended.container_transition(Backoff).unwrap();
        assert_eq!(retry.container_transition(Retry).unwrap(), starting);
        assert_eq!(retry.container_transition(CancelRetry).unwrap(), ended);
        let mut child = SessionProcess::Created;
        assert!(child.stop());
        assert!(!child.start());
        assert!(!child.stop());
    }
    use crate::{
        FileAccessDecision, NetworkAccessRequest, NetworkConfig, NetworkPolicy, NetworkTransport,
        PolicyControlController,
    };
    fn rule(host: &str, ports: Vec<u16>) -> NetworkAccessRule {
        NetworkAccessRule {
            host: host.into(),
            ports,
            transports: Vec::new(),
            allow_private_ips: false,
        }
    }
    #[test]
    fn scoped_policies_intersect_constraints_and_preserve_serialization() {
        let mut policies = SessionPolicies::default();
        policies.user.network = Some(NetworkPolicyLayer {
            allow: vec![rule("session.example", vec![443])],
            ..Default::default()
        });
        policies.workspace.network = Some(NetworkPolicyLayer {
            allow: vec![
                rule("workspace.example", vec![443]),
                rule("session.example", vec![443]),
            ],
            ..Default::default()
        });
        policies.session.network = Some(NetworkPolicyLayer {
            allow: vec![rule("session.example", vec![443])],
            deny: vec![rule("workspace.example", vec![])],
            ..Default::default()
        });
        policies.user.filesystem =
            Some(FileAccessPolicy::new(vec!["secret/**".into()], vec![]).unwrap());
        policies.workspace.filesystem = Some(
            FileAccessPolicy::new_with_allow(
                vec![],
                vec![],
                vec![],
                vec!["secret/workspace".into()],
            )
            .unwrap(),
        );
        policies.session.filesystem = Some(
            FileAccessPolicy::new_with_allow(
                vec!["secret/workspace".into()],
                vec![],
                vec![],
                vec!["secret/session".into()],
            )
            .unwrap(),
        );
        let restored: SessionPolicies =
            serde_json::from_value(serde_json::to_value(&policies).unwrap()).unwrap();
        assert_eq!(policies, restored);
        let compiled = restored.network(NetworkCapability::Ambient);
        assert_eq!(restored.network(compiled.clone()), compiled);

        let policy = NetworkPolicy::compile(&NetworkConfig {
            capability: Some(restored.network(NetworkCapability::Ambient)),
            ..Default::default()
        })
        .unwrap();
        let mut request = NetworkAccessRequest {
            session_id: None,
            execution_id: None,
            host: "session.example".into(),
            port: Some(443),
            transport: NetworkTransport::TcpTunnel,
            resolved_ip: Some("8.8.8.8".parse().unwrap()),
        };
        assert!(policy.authorize(&PolicyControlController, &request).is_ok());
        request.port = Some(80);
        assert!(
            policy
                .authorize(&PolicyControlController, &request)
                .is_err()
        );
        request.port = Some(443);
        request.resolved_ip = Some("127.0.0.1".parse().unwrap());
        assert!(
            policy
                .authorize(&PolicyControlController, &request)
                .is_err()
        );
        request.resolved_ip = None;
        request.host = "workspace.example".into();
        assert!(
            policy
                .authorize(&PolicyControlController, &request)
                .is_err()
        );
        request.host = "other.example".into();
        assert!(
            policy
                .authorize(&PolicyControlController, &request)
                .is_err()
        );
        let files = restored.filesystem(&Default::default());
        assert_eq!(
            files.authorize(std::path::Path::new("secret/session")),
            FileAccessDecision::Deny
        );
        assert_eq!(
            files.authorize(std::path::Path::new("secret/workspace")),
            FileAccessDecision::Deny
        );
        assert_eq!(
            files.authorize(std::path::Path::new("secret/other")),
            FileAccessDecision::Deny
        );
        assert_eq!(
            files.matched_rule_ids(std::path::Path::new("secret/session")),
            ["user.fs.deny.0"]
        );
        assert_eq!(
            files
                .prefixed("home/me")
                .unwrap()
                .authorize(std::path::Path::new("home/me/secret/session")),
            FileAccessDecision::Deny
        );
        let mut inherited = restored.clone();
        inherited.session = Default::default();
        assert_eq!(
            inherited
                .filesystem(&Default::default())
                .authorize(std::path::Path::new("secret/workspace")),
            FileAccessDecision::Deny
        );
    }

    #[test]
    fn filesystem_recomposition_preserves_untouched_scopes_and_rule_ids() {
        let mut original = SessionPolicies::default();
        original.workspace.filesystem =
            Some(FileAccessPolicy::new(vec![], vec!["notes".into()]).unwrap());
        let base = original.filesystem(&Default::default());
        assert_eq!(SessionPolicies::default().filesystem(&base), base);

        let mut next = SessionPolicies::default();
        next.session.filesystem =
            Some(FileAccessPolicy::new(vec!["secret".into()], vec![]).unwrap());
        let merged = next.filesystem(&base);
        let bytes = serde_json::to_vec(&merged).unwrap();
        let restored = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(next.filesystem(&restored), merged);
        assert_eq!(restored.rules().len(), 2);
        assert_eq!(
            restored.authorize("notes".as_ref()),
            FileAccessDecision::Warn
        );
        assert_eq!(
            restored.matched_rule_ids("notes".as_ref()),
            ["workspace.fs.warn.0"]
        );
        assert!(restored.denied("secret".as_ref()));
        next.workspace.filesystem = Some(FileAccessPolicy::default());
        assert_eq!(next.filesystem(&merged).rules().len(), 1);
    }

    #[test]
    fn scoped_network_never_widens_other_layers_or_fallback() {
        let mut policies = SessionPolicies::default();
        policies.workspace.network = Some(NetworkPolicyLayer {
            allow: vec![rule("api.example", vec![443])],
            ..Default::default()
        });
        let compile = |policies: &SessionPolicies, fallback| {
            NetworkPolicy::compile(&NetworkConfig {
                capability: Some(policies.network(fallback)),
                ..Default::default()
            })
            .unwrap()
        };
        let mut request = NetworkAccessRequest {
            session_id: None,
            execution_id: None,
            host: "evil.example".into(),
            port: Some(443),
            transport: NetworkTransport::TcpTunnel,
            resolved_ip: None,
        };
        assert!(
            compile(&policies, NetworkCapability::Ambient)
                .preflight(&request)
                .is_err()
        );
        request.host = "api.example".into();
        assert!(
            compile(&policies, NetworkCapability::Ambient)
                .preflight(&request)
                .is_ok()
        );
        assert!(
            compile(&policies, NetworkCapability::Deny)
                .preflight(&request)
                .is_err()
        );
        policies.user.network = Some(NetworkPolicyLayer {
            default_action: Some(NetworkDefaultAction::Allow),
            deny: vec![rule("api.example", vec![])],
            ..Default::default()
        });
        policies.session.network = policies.workspace.network.clone();
        let policy = compile(&policies, NetworkCapability::Ambient);
        assert_eq!(
            policy.preflight(&request),
            Err(crate::network::DenyReason::ExplicitDeny)
        );
        assert!(policy.one_time_grant(&request).is_err());
        policies.user.network.as_mut().unwrap().deny.clear();
        policies.user.network.as_mut().unwrap().allow = vec![rule("api.example", vec![80])];
        assert!(
            compile(&policies, NetworkCapability::Ambient)
                .preflight(&request)
                .is_err()
        );
        request.host = "approved.example".into();
        let granted = compile(&policies, NetworkCapability::Ambient)
            .one_time_grant(&request)
            .unwrap();
        assert!(granted.preflight(&request).is_ok());
        request.host = "evil.example".into();
        assert!(granted.preflight(&request).is_err());
        request.host = "approved.example".into();
        request.resolved_ip = Some("127.0.0.1".parse().unwrap());
        assert!(granted.preflight(&request).is_err());
    }

    #[test]
    fn file_restrictions_and_bandwidth_limits_stack_across_scopes() {
        let mut policies = SessionPolicies::default();
        policies.user.filesystem = Some(
            FileAccessPolicy::new_with_ask(
                vec!["secret".into()],
                vec!["approval".into()],
                vec!["warning".into()],
            )
            .unwrap(),
        );
        policies.workspace.filesystem = Some(
            FileAccessPolicy::new_with_allow(
                vec![],
                vec![],
                vec![],
                vec!["secret".into(), "approval".into(), "warning".into()],
            )
            .unwrap(),
        );
        policies.session.filesystem = policies.workspace.filesystem.clone();
        let files = policies.filesystem(&Default::default());
        for (path, decision, id) in [
            ("secret", FileAccessDecision::Deny, "user.fs.deny.0"),
            ("approval", FileAccessDecision::Ask, "user.fs.ask.0"),
            ("warning", FileAccessDecision::Warn, "user.fs.warn.0"),
        ] {
            assert_eq!(files.authorize(std::path::Path::new(path)), decision);
            assert_eq!(files.matched_rule_ids(std::path::Path::new(path)), [id]);
            assert_eq!(
                serde_json::from_value::<FileAccessPolicy>(serde_json::to_value(&files).unwrap())
                    .unwrap()
                    .authorize(std::path::Path::new(path)),
                decision
            );
        }
        for (layer, rate) in [
            (&mut policies.session, 100),
            (&mut policies.workspace, 200),
            (&mut policies.user, 300),
        ] {
            layer.network = Some(NetworkPolicyLayer {
                default_action: Some(NetworkDefaultAction::Allow),
                limits: vec![NetworkBandwidthLimit {
                    host: None,
                    port: None,
                    bytes_per_second: rate,
                }],
                ..Default::default()
            });
        }
        let policy = NetworkPolicy::compile(&NetworkConfig {
            capability: Some(policies.network(NetworkCapability::Ambient)),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            policy.matching_limits("api.example", Some(443), &[]).len(),
            3
        );
    }
}
