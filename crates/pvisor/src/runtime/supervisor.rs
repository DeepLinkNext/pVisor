#[cfg(feature = "gateway")]
use super::drivers::{GatewayPrepareOpts, prepare_gateway_execution};
use super::drivers::{
    LocalNetwork, SessionDrivers, VmNetworkPrepareOpts, apply_implant, prepare_local_execution,
};
use super::implant::{ImplantPlan, OverlayHint};
#[cfg(feature = "gateway")]
use crate::GatewayDriverConfig;
use crate::{NetworkDriverConfig, OverlayNetMode};
use pvisor_core::{ControlController, PolicyControlController};
use pvisor_core::{ExecutionId, NetworkCapability, SessionSpec};
use std::path::PathBuf;
use std::sync::Arc;

fn vm_network_supported() -> bool {
    cfg!(any(
        target_os = "linux",
        all(target_os = "macos", target_arch = "aarch64")
    ))
}

fn network_config_from_capability(
    capability: &NetworkCapability,
) -> pvisor_core::network::NetworkConfig {
    use pvisor_core::NetworkDefaultAction;
    use pvisor_core::network::NetworkMode;

    match capability {
        NetworkCapability::Scoped { .. } => pvisor_core::NetworkConfig {
            capability: Some(capability.clone()),
            ..Default::default()
        },
        NetworkCapability::Ambient => pvisor_core::network::NetworkConfig::default(),
        NetworkCapability::Deny => pvisor_core::network::NetworkConfig {
            mode: NetworkMode::NoNetwork,
            ..Default::default()
        },
        NetworkCapability::AllowList { hosts, rules } => pvisor_core::network::NetworkConfig {
            mode: NetworkMode::Allowlist,
            allowed_hosts: hosts.clone(),
            rules: rules.clone(),
            ..Default::default()
        },
        NetworkCapability::Policy {
            default_action,
            allow,
            deny,
            limits,
        } => pvisor_core::network::NetworkConfig {
            // Public/Allowlist are transport settings, not a lossless encoding of Policy.
            capability: Some(capability.clone()),
            mode: match default_action {
                NetworkDefaultAction::Allow => NetworkMode::Public,
                NetworkDefaultAction::Deny => NetworkMode::Allowlist,
            },
            allowed_hosts: Vec::new(),
            rules: allow.clone(),
            deny_rules: deny.clone(),
            limits: limits.clone(),
        },
    }
}

/// Driver bindings configured by PVisorBuilder. Model waits bind per Execution.
#[derive(Clone, Default)]
pub(crate) struct RuntimeSupervisor {
    #[cfg(feature = "gateway")]
    pub(super) gateway: Option<GatewayDriverConfig>,
    #[cfg(feature = "gateway")]
    bound_model_wait: Option<Arc<dyn pvisor_gateway::model_wait::ModelWaitLifecycle>>,
    pub(super) storage: Option<PathBuf>,
    #[cfg(feature = "lsm-stage")]
    pub(super) stage_history: Option<Arc<crate::StageHistory>>,
    pub(super) overlay: OverlayHint,
    pub(super) controller: Option<Arc<dyn ControlController>>,
    pub(super) network: Option<NetworkDriverConfig>,
}

impl std::fmt::Debug for RuntimeSupervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeSupervisor")
            .field("storage", &self.storage)
            .field("overlay", &self.overlay)
            .field("network", &self.network)
            .finish_non_exhaustive()
    }
}

impl RuntimeSupervisor {
    fn controller(&self) -> Arc<dyn ControlController> {
        self.controller
            .clone()
            .unwrap_or_else(|| Arc::new(PolicyControlController))
    }

    pub(crate) fn continuation_drivers(&self, config: &mut crate::SessionConfig) {
        #[allow(unused_mut)]
        let mut network = self.network.clone().unwrap_or_default();
        #[cfg(feature = "gateway")]
        if self.network.is_none()
            && let Some(gateway) = &self.gateway
        {
            network.network = gateway.proxy.network.clone();
            network.listen = gateway.proxy.listen.clone();
        }
        config.overlaynet = crate::OverlayNetSettings {
            mode: network.mode,
            listen: network.listen,
            policy: match network.network.mode {
                pvisor_core::NetworkMode::Public => crate::OverlayNetPolicy::Public,
                pvisor_core::NetworkMode::NoNetwork => crate::OverlayNetPolicy::Deny,
                pvisor_core::NetworkMode::Allowlist => crate::OverlayNetPolicy::Allowlist,
            },
            allow: network.network.allowed_hosts,
            rules: network.network.rules,
            deny: network.network.deny_rules,
            limits: network.network.limits,
            peers: network.peers,
        };
        config.gateway = crate::GatewaySettings::default();
        #[cfg(feature = "gateway")]
        if let Some(gateway) = &self.gateway {
            config.gateway.mode = if gateway.gateway_enabled {
                crate::GatewayMode::Route
            } else {
                crate::GatewayMode::Off
            };
            config.gateway.admin_listen = gateway.proxy.admin_listen.clone();
            config.gateway.session_header = gateway.proxy.session_header.clone();
            config.gateway.routes = gateway.proxy.models.clone();
        }
    }

    pub(crate) fn write_paths(&self) -> Vec<&std::path::Path> {
        self.storage.iter().map(PathBuf::as_path).collect()
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn validate_model_wait(
        &self,
        executor: pvisor_core::ExecutorKind,
    ) -> anyhow::Result<()> {
        let Some(gateway) = &self.gateway else {
            return Ok(());
        };
        if let Some(policy) = gateway.cooperative_model_wait {
            policy.validate()?;
            anyhow::ensure!(
                gateway.gateway_enabled,
                "cooperative model wait requires enabled Gateway"
            );
            anyhow::ensure!(
                gateway.model_wait.is_none() && self.bound_model_wait.is_none(),
                "custom and built-in model waits are mutually exclusive"
            );
            anyhow::ensure!(
                executor == pvisor_core::ExecutorKind::VirtualMachine,
                "cooperative model wait requires a VM executor"
            );
        }
        Ok(())
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn bind_model_wait(
        &self,
        controls: super::execution::Execution,
    ) -> (Self, Option<Arc<super::wait_coordinator::WaitCoordinator>>) {
        let mut runtime = self.clone();
        let coordinator = self
            .gateway
            .as_ref()
            .and_then(|gateway| gateway.cooperative_model_wait)
            .map(|policy| {
                let execution_id = controls.status().execution.execution_id;
                let coordinator =
                    super::wait_coordinator::WaitCoordinator::new(Arc::new(controls), policy);
                coordinator.start_host_reads();
                runtime.bound_model_wait = Some(Arc::new(super::model_wait::ModelWaitAdapter {
                    coordinator: coordinator.clone(),
                    execution_id,
                }));
                coordinator
            });
        (runtime, coordinator)
    }
    fn network_mode(&self) -> OverlayNetMode {
        self.network
            .as_ref()
            .map_or(OverlayNetMode::Auto, |network| network.mode)
    }

    pub(crate) fn effective_network(
        &self,
        spec: &SessionSpec,
    ) -> (pvisor_core::NetworkConfig, NetworkCapability) {
        let mut config = self.resolve_network_config(spec);
        let capability = spec
            .policies
            .network(pvisor_core::network::network_capability(&config));
        config.capability = Some(capability.clone());
        (config, capability)
    }

    fn resolve_network_config(&self, spec: &SessionSpec) -> pvisor_core::NetworkConfig {
        if matches!(spec.capabilities.network, NetworkCapability::Scoped { .. }) {
            return pvisor_core::NetworkConfig {
                capability: Some(spec.capabilities.network.clone()),
                ..Default::default()
            };
        }
        self.network
            .as_ref()
            .map(|network| network.network.clone())
            .or({
                #[cfg(feature = "gateway")]
                {
                    self.gateway
                        .as_ref()
                        .map(|gateway| gateway.proxy.network.clone())
                }
                #[cfg(not(feature = "gateway"))]
                {
                    None
                }
            })
            .unwrap_or_else(|| network_config_from_capability(&spec.capabilities.network))
    }

    pub(crate) fn vm_network_is_enforcing(&self) -> bool {
        self.network_mode() == OverlayNetMode::Auto && vm_network_supported()
    }

    pub(crate) fn vm_network_is_requested(&self) -> bool {
        self.network_mode() == OverlayNetMode::Auto
    }

    pub(crate) fn proxy_network_is_configured(&self) -> bool {
        #[cfg(feature = "gateway")]
        if self.gateway.is_some() {
            return true;
        }
        self.network_mode() == OverlayNetMode::Proxy
    }

    fn validate_peers(
        &self,
        vm_network: bool,
        network: &pvisor_core::NetworkConfig,
        supervisor_limits: &[pvisor_core::NetworkBandwidthLimit],
    ) -> anyhow::Result<()> {
        let peers = self
            .network
            .as_ref()
            .and_then(|network| network.peers.as_ref());
        if let Some(peers) = peers {
            peers.validate()?;
            anyhow::ensure!(
                vm_network,
                "peer networking requires a native VM with overlaynet mode auto"
            );
            anyhow::ensure!(
                self.controller.is_none(),
                "peer networking does not support custom control controllers"
            );
            anyhow::ensure!(
                supervisor_limits.is_empty()
                    && pvisor_core::network::NetworkPolicy::compile(network)?
                        .allows_unrestricted_packets(),
                "peer networking requires unrestricted network policy without bandwidth limits"
            );
        }
        Ok(())
    }

    /// Start the admitted drivers and merge their settings into the invocation.
    pub(crate) fn prepare(
        &self,
        spec: &mut SessionSpec,
        preparation: &super::admission::ExecutionPreparation,
        supervisor_limits: &[pvisor_core::NetworkBandwidthLimit],
        vm_executor: bool,
        execution_id: &ExecutionId,
    ) -> anyhow::Result<Option<SessionDrivers>> {
        let mut overlay = OverlayHint {
            access_policy: spec.policies.filesystem(&self.overlay.access_policy),
            ..self.overlay.clone()
        };
        overlay.access_policy.bind_session(
            spec.session_id.as_str(),
            execution_id.as_str(),
            "workspace",
        );
        let network_mode = self.network_mode();
        let mut network = preparation.network.clone();
        let vm_network = vm_executor && network_mode == OverlayNetMode::Auto;
        self.validate_peers(vm_network, &network, supervisor_limits)?;
        let is_vm = preparation.executor.kind == pvisor_core::ExecutorKind::VirtualMachine;
        if is_vm && network_mode == OverlayNetMode::Proxy {
            anyhow::bail!(
                "overlaynet mode `proxy` is only valid for host execution; use `auto` for VM smoltcp networking"
            );
        }
        #[cfg(feature = "gateway")]
        if is_vm && network_mode == OverlayNetMode::Off && self.gateway.is_some() {
            anyhow::bail!(
                "overlaynet mode `off` makes the VM offline and cannot be combined with Gateway/proxy configuration"
            );
        }
        network.limits.extend_from_slice(supervisor_limits);
        let staged = !overlay.lower_dirs.is_empty()
            || overlay.stage_dir.is_some()
            || overlay.upper_dir.is_some()
            || overlay.work_dir.is_some()
            || overlay.merged_dir.is_some();
        let storage = match &self.storage {
            Some(path) => path.clone(),
            None if staged || vm_network || self.proxy_network_is_configured() => {
                super::session_service::paths::default_storage(
                    &overlay.lower_dirs,
                    spec.session_id.as_str(),
                )?
            }
            None => {
                let plan = self.plan_with_network(spec, &spec.capabilities.network);
                apply_implant(spec, &plan);
                return Ok(None);
            }
        };
        #[cfg(feature = "gateway")]
        if let Some(gateway) = &self.gateway {
            let mut gateway = gateway.clone();
            gateway.proxy.network = network;
            let session = prepare_gateway_execution(
                spec,
                preparation,
                GatewayPrepareOpts {
                    config: &gateway,
                    storage: &storage,
                    overlay_override: overlay,
                    controller: self.controller(),
                    bound_model_wait: self.bound_model_wait.clone(),
                    vm_network,
                    peers: self
                        .network
                        .as_ref()
                        .and_then(|network| network.peers.clone()),
                    execution_id,
                },
            )?;
            return Ok(Some(session));
        }

        let proxy = self
            .network
            .as_ref()
            .filter(|cfg| cfg.mode == OverlayNetMode::Proxy);
        let driver = if vm_network {
            LocalNetwork::Vm(VmNetworkPrepareOpts {
                peers: self.network.as_ref().and_then(|cfg| cfg.peers.clone()),
                network,
                controller: self.controller(),
                execution_id: execution_id.to_string(),
            })
        } else if let Some(proxy) = proxy {
            LocalNetwork::Proxy {
                listen: proxy.listen.clone(),
                network,
                controller: self.controller(),
            }
        } else {
            LocalNetwork::None
        };
        prepare_local_execution(
            spec,
            preparation,
            &storage,
            execution_id,
            staged.then_some(&overlay),
            driver,
        )
        .map(Some)
    }

    pub fn plan_for(&self, spec: &SessionSpec) -> ImplantPlan {
        let (_, network) = self.effective_network(spec);
        self.plan_with_network(spec, &network)
    }

    fn plan_with_network(&self, spec: &SessionSpec, network: &NetworkCapability) -> ImplantPlan {
        let mut plan = ImplantPlan {
            cwd: self.overlay.merged_dir.clone(),
            overlay: self.overlay.clone(),
            ..ImplantPlan::for_session(spec, network)
        };

        if self.proxy_network_is_configured() {
            plan.notes
                .push("network: in-process OverlayNet proxy configured".into());
            plan.mark_explicit_proxy();
        }
        if network != &spec.capabilities.network {
            plan.notes.push(
                "network: requested policy overridden by runtime configuration or scoped rules"
                    .into(),
            );
        }
        plan.notes.push(match network {
            NetworkCapability::Scoped { .. } => "network: session > workspace > user policy".into(),
            NetworkCapability::Ambient => "network: ambient".into(),
            NetworkCapability::Deny => {
                "network: deny requested; only intercepted proxy traffic is controlled".into()
            }
            NetworkCapability::AllowList { hosts, rules } => format!(
                "network: allowlist ({} legacy hosts, {} structured rules)",
                hosts.len(),
                rules.len()
            ),
            NetworkCapability::Policy {
                allow,
                deny,
                limits,
                ..
            } => format!(
                "network: policy ({} allow, {} deny, {} bandwidth limits)",
                allow.len(),
                deny.len(),
                limits.len()
            ),
        });

        if self.overlay.merged_dir.is_some() {
            plan.notes
                .push("filesystem: merged overlay root selected as cwd".into());
        } else {
            plan.notes
                .push("filesystem: host view (no overlay merged_dir)".into());
        }

        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "gateway")]
    use pvisor_gateway::config::ProxyConfig;

    #[cfg(feature = "gateway")]
    fn test_proxy() -> ProxyConfig {
        ProxyConfig::from_toml_str(
            r#"
listen = "127.0.0.1:19081"
admin_listen = "127.0.0.1:19876"
agent_id = "test"
models = []
"#,
        )
        .unwrap()
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn gateway_keeps_custom_wait_and_rejects_cooperative_policy_conflict() {
        #[derive(Debug)]
        struct CustomWait;
        impl pvisor_gateway::model_wait::ModelWaitLifecycle for CustomWait {
            fn reserve(
                &self,
                _: pvisor_core::ModelCallRequest,
            ) -> anyhow::Result<Box<dyn pvisor_gateway::model_wait::ModelWait>> {
                anyhow::bail!("test lifecycle must not be invoked at configuration time")
            }
        }
        let custom: Arc<dyn pvisor_gateway::model_wait::ModelWaitLifecycle> = Arc::new(CustomWait);
        let configured = GatewayDriverConfig::new(test_proxy()).model_wait(custom.clone());
        let runtime = RuntimeSupervisor {
            gateway: Some(configured.clone()),
            ..Default::default()
        };
        assert!(Arc::ptr_eq(
            runtime
                .gateway
                .as_ref()
                .unwrap()
                .model_wait
                .as_ref()
                .unwrap(),
            &custom,
        ));
        assert!(runtime.bound_model_wait.is_none());
        assert!(
            runtime
                .validate_model_wait(pvisor_core::ExecutorKind::Process)
                .is_ok()
        );
        let conflicting = RuntimeSupervisor {
            gateway: Some(
                configured.cooperative_model_wait(crate::CooperativeModelWait::default()),
            ),
            ..Default::default()
        };
        assert!(
            conflicting
                .validate_model_wait(pvisor_core::ExecutorKind::VirtualMachine)
                .unwrap_err()
                .to_string()
                .contains("custom and built-in model waits")
        );
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn cooperative_model_wait_admission_is_explicit_and_validated() {
        use pvisor_core::ExecutorKind;
        use std::time::Duration;
        let default = GatewayDriverConfig::new(test_proxy());
        assert!(default.cooperative_model_wait.is_none());
        let configured = default.cooperative_model_wait(crate::CooperativeModelWait::default());
        let runtime = RuntimeSupervisor {
            gateway: Some(configured.clone()),
            ..Default::default()
        };
        assert!(
            runtime
                .validate_model_wait(ExecutorKind::VirtualMachine)
                .is_ok()
        );
        assert!(runtime.validate_model_wait(ExecutorKind::Process).is_err());
        let disabled = RuntimeSupervisor {
            gateway: Some(configured.gateway_enabled(false)),
            ..Default::default()
        };
        assert!(
            disabled
                .validate_model_wait(ExecutorKind::VirtualMachine)
                .is_err()
        );
        for policy in [
            crate::CooperativeModelWait {
                require_guest_idle: false,
                downloads: false,
                filesystem_reads: false,
                stream_buffer: None,
                rounds: None,
                pause_after: Duration::from_millis(20),
                offload_after: Some(Duration::from_secs(1)),
            },
            crate::CooperativeModelWait {
                require_guest_idle: false,
                downloads: false,
                filesystem_reads: false,
                stream_buffer: None,
                rounds: None,
                pause_after: Duration::ZERO,
                offload_after: None,
            },
            crate::CooperativeModelWait {
                require_guest_idle: false,
                downloads: false,
                filesystem_reads: false,
                stream_buffer: None,
                rounds: None,
                pause_after: Duration::from_secs(2),
                offload_after: Some(Duration::from_secs(1)),
            },
        ] {
            let runtime = RuntimeSupervisor {
                gateway: Some(
                    GatewayDriverConfig::new(test_proxy()).cooperative_model_wait(policy),
                ),
                ..Default::default()
            };
            assert!(
                runtime
                    .validate_model_wait(ExecutorKind::VirtualMachine)
                    .is_err()
            );
        }
    }

    #[test]
    fn vm_network_enforcement_requires_auto_mode_and_platform_support() {
        let mut runtime = RuntimeSupervisor::default();
        assert_eq!(runtime.vm_network_is_enforcing(), vm_network_supported());
        for mode in [OverlayNetMode::Off, OverlayNetMode::Proxy] {
            runtime.network = Some(NetworkDriverConfig::new(mode, Default::default()));
            assert!(!runtime.vm_network_is_enforcing());
        }
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn explicit_network_config_is_the_execution_policy_source() {
        let mut proxy = test_proxy();
        proxy.network.mode = pvisor_core::network::NetworkMode::Public;
        let supervisor = RuntimeSupervisor {
            gateway: Some(GatewayDriverConfig::new(proxy)),
            network: Some(NetworkDriverConfig::new(
                OverlayNetMode::Proxy,
                pvisor_core::network::NetworkConfig {
                    mode: pvisor_core::network::NetworkMode::NoNetwork,
                    ..Default::default()
                },
            )),
            ..Default::default()
        };
        let spec = SessionSpec::process("configured-policy", "test", "true");

        let network = supervisor.resolve_network_config(&spec);

        assert_eq!(
            pvisor_core::network::network_capability(&network),
            NetworkCapability::Deny
        );
    }

    #[test]
    fn absent_network_config_preserves_the_run_spec_policy() {
        let supervisor = RuntimeSupervisor::default();
        let mut spec = SessionSpec::process("spec-policy", "test", "true");
        spec.capabilities.network = NetworkCapability::Deny;

        let network = supervisor.resolve_network_config(&spec);

        assert_eq!(
            pvisor_core::network::network_capability(&network),
            NetworkCapability::Deny
        );
    }

    #[rstest::rstest]
    fn volatile_execution_keeps_the_admitted_policy() -> anyhow::Result<()> {
        let mut spec = SessionSpec::process("volatile", "test", "true");
        spec.capabilities.network = NetworkCapability::Deny;
        let mut admitted = crate::PVisor::new().resolve_session(spec)?;
        let supervisor = RuntimeSupervisor {
            network: Some(NetworkDriverConfig::new(
                OverlayNetMode::Auto,
                pvisor_core::network::NetworkConfig {
                    mode: pvisor_core::network::NetworkMode::Public,
                    ..Default::default()
                },
            )),
            ..Default::default()
        };
        assert_ne!(
            supervisor.plan_for(&admitted.spec).env["PVISOR_NETWORK_POLICY"],
            "deny"
        );
        let drivers = supervisor.prepare(
            &mut admitted.spec,
            &admitted.preparation,
            &[],
            false,
            &ExecutionId::new("volatile"),
        )?;
        assert!(drivers.is_none());
        let process = &admitted.spec.invocation;
        assert_eq!(process.env["PVISOR_NETWORK_POLICY"], "deny");
        assert!(!process.env.contains_key("PVISOR_STORAGE"));
        Ok(())
    }

    #[test]
    fn network_capability_roundtrips_into_driver_config() {
        let cases = [
            NetworkCapability::Ambient,
            NetworkCapability::Deny,
            NetworkCapability::AllowList {
                hosts: vec!["api.example.com".into()],
                rules: Vec::new(),
            },
            NetworkCapability::Policy {
                default_action: pvisor_core::NetworkDefaultAction::Deny,
                allow: vec![pvisor_core::NetworkAccessRule {
                    host: "api.example.com".into(),
                    ports: vec![443],
                    transports: vec![pvisor_core::NetworkTransport::TcpTunnel],
                    allow_private_ips: false,
                }],
                deny: vec![pvisor_core::NetworkAccessRule {
                    host: "metadata.internal".into(),
                    ports: Vec::new(),
                    transports: Vec::new(),
                    allow_private_ips: false,
                }],
                limits: Vec::new(),
            },
        ];

        let supervisor = RuntimeSupervisor::default();
        for capability in cases {
            let mut spec = SessionSpec::process("roundtrip-policy", "test", "true");
            spec.capabilities.network = capability.clone();
            let config = supervisor.resolve_network_config(&spec);
            assert_eq!(
                pvisor_core::network::network_capability(&config),
                capability
            );
        }
    }

    #[rstest::rstest]
    fn failed_proxy_bind_publishes_failure_and_releases_storage() -> anyhow::Result<()> {
        let busy = std::net::TcpListener::bind("127.0.0.1:0")?;
        let storage = tempfile::tempdir()?;
        let supervisor = RuntimeSupervisor {
            storage: Some(storage.path().to_owned()),
            network: Some(NetworkDriverConfig {
                mode: OverlayNetMode::Proxy,
                listen: busy.local_addr()?.to_string(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut spec = SessionSpec::process("busy-proxy", "test", "true");
        let preparation = crate::PVisor::new()
            .resolve_session(spec.clone())?
            .preparation;
        let error = supervisor
            .prepare(
                &mut spec,
                &preparation,
                &[],
                false,
                &ExecutionId::new("busy"),
            )
            .err()
            .expect("occupied proxy address must reject startup");
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::AddrInUse
        );
        assert!(!crate::runtime::is_live(storage.path())?);
        let record = crate::ExecutionRecord::read(storage.path())?;
        assert_eq!(record.state, crate::ExecutionRecordState::Failed);
        assert!(record.overlaynet_listen.is_none());
        assert!(record.finished_at_unix_ms.is_some());
        Ok(())
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn gateway_bindings_do_not_record_or_rewrite_resolved_policy() {
        for enabled in [false, true] {
            check_gateway_bindings(enabled);
        }
    }

    #[cfg(feature = "gateway")]
    fn check_gateway_bindings(enabled: bool) {
        let temporary = tempfile::tempdir().unwrap();
        let proxy = ProxyConfig::from_toml_str(
            r#"
listen = "127.0.0.1:0"
admin_listen = "127.0.0.1:0"
agent_id = "bound-test"
[[models]]
name = "*"
upstream = "http://127.0.0.1:1"
api_key = "test-frozen-key"
"#,
        )
        .unwrap();
        let configured = GatewayDriverConfig::new(proxy).gateway_enabled(enabled);
        let frozen = configured.proxy.to_toml_string().unwrap();
        let supervisor = RuntimeSupervisor {
            storage: Some(temporary.path().to_path_buf()),
            gateway: Some(configured),
            ..Default::default()
        };
        let mut spec = SessionSpec::process("binding-policy", "test", "true");
        let preparation = crate::PVisor::new()
            .resolve_session(spec.clone())
            .unwrap()
            .preparation;
        let session = supervisor
            .prepare(
                &mut spec,
                &preparation,
                &[],
                false,
                &ExecutionId::new("execution-binding"),
            )
            .unwrap()
            .unwrap();
        let record = session.record();
        let actual = record.overlaynet_listen.unwrap();
        assert_ne!(actual, "127.0.0.1:0");
        assert_eq!(record.gateway_listen.as_ref(), enabled.then_some(&actual));
        assert_eq!(spec.invocation.env.contains_key("OPENAI_BASE_URL"), enabled);
        assert!(!spec.invocation.env.contains_key("PVISOR_CAPTURE_STORAGE"));
        assert!(!spec.invocation.env.contains_key("PVISOR_CAPTURE_CONFIG"));
        assert!(
            !spec
                .invocation
                .env
                .keys()
                .any(|key| key.starts_with("PVISOR_CAPTURE_"))
        );
        assert!(!temporary.path().join(".capture").exists());
        assert_eq!(
            supervisor
                .gateway
                .as_ref()
                .unwrap()
                .proxy
                .to_toml_string()
                .unwrap(),
            frozen
        );
        drop(session.teardown(false, false));
        assert!(!temporary.path().join(".capture").exists());
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn offline_vm_rejects_gateway_configuration() {
        let supervisor = RuntimeSupervisor {
            network: Some(NetworkDriverConfig::new(
                OverlayNetMode::Off,
                Default::default(),
            )),
            gateway: Some(GatewayDriverConfig::new(test_proxy())),
            ..Default::default()
        };
        let mut spec = SessionSpec::process("offline-vm", "test", "true");
        let mut preparation = crate::PVisor::new()
            .resolve_session(spec.clone())
            .unwrap()
            .preparation;
        preparation.executor.kind = pvisor_core::ExecutorKind::VirtualMachine;
        let error = match supervisor.prepare(
            &mut spec,
            &preparation,
            &[],
            true,
            &ExecutionId::new("execution-offline"),
        ) {
            Ok(_) => panic!("offline VM accepted Gateway configuration"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("mode `off` makes the VM offline")
        );
    }
}

#[cfg(test)]
mod peer_admission_tests {
    use super::*;

    fn driver() -> NetworkDriverConfig {
        NetworkDriverConfig::default().peer_network(Some(crate::PeerNetworkSettings {
            network: "test".into(),
            address: "192.0.2.11".parse().unwrap(),
            gateway: pvisor_overlaynet::api::ROUTER_IPV4,
            aliases: vec![],
        }))
    }

    #[test]
    fn peer_admission_refuses_host_restricted_policy_and_custom_controller() {
        let runtime = RuntimeSupervisor {
            network: Some(driver()),
            ..Default::default()
        };
        assert!(
            runtime
                .validate_peers(true, &Default::default(), &[])
                .is_ok()
        );
        assert!(
            runtime
                .validate_peers(false, &Default::default(), &[])
                .is_err()
        );
        let denied = pvisor_core::NetworkConfig {
            mode: pvisor_core::NetworkMode::NoNetwork,
            ..Default::default()
        };
        assert!(runtime.validate_peers(true, &denied, &[]).is_err());
        let runtime = RuntimeSupervisor {
            network: Some(driver()),
            controller: Some(Arc::new(PolicyControlController)),
            ..Default::default()
        };
        assert!(
            runtime
                .validate_peers(true, &Default::default(), &[])
                .is_err()
        );
    }
}
