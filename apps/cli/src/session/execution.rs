//! Shared runtime wiring, owner notifications and cancellation for managed Sessions.
use crate::host::owner;
use pvisor::{OverlayHint, PVisor, PVisorConfig, SessionConfig};
use pvisor_core::ExecutionState;
use std::path::Path;

pub(super) fn builder(
    config: &SessionConfig,
    storage: &Path,
    overlay: OverlayHint,
    agent_defaults: bool,
) -> anyhow::Result<pvisor::PVisorBuilder> {
    #[allow(unused_mut)]
    let mut drivers = PVisorConfig::from_session_config(config, storage, overlay)?;
    #[cfg(feature = "gateway")]
    if agent_defaults && let Some(gateway) = &mut drivers.gateway {
        gateway.client_args = Some(pvisor_gateway::injection::client_gateway_config_args);
    }
    #[cfg(not(feature = "gateway"))]
    let _ = agent_defaults;
    let mut builder = PVisor::builder()
        .config(drivers)
        .storage(storage)
        .on_executor_output(notify_executor_output);
    if let Some(path) = &config.vm.control_socket {
        builder = builder.control_socket(path);
    }
    Ok(builder)
}

pub(super) fn announce(handle: &pvisor::ExecutionHandle) {
    if let Some(owner) = owner::current() {
        owner.observe_execution(handle);
    }
    if handle.execution().status().execution.executor.kind
        == pvisor_core::ExecutorKind::VirtualMachine
    {
        let session = handle.session_id();
        eprintln!(
            "VM controls: pvisor status {session}; pvisor suspend {session} --vm-pause; pvisor resume {session}"
        );
    }
}

// Session publishes its final status only after driver teardown. Observe the
// typed executor outcome at the CLI boundary first, so a terminal signal arms
// service-owned escalation even if subsequent driver cleanup never returns.
pub(crate) fn notify_executor_output(output: &pvisor::ExecutorOutput) {
    let Some(owner) = owner::current() else {
        return;
    };
    if output.state.is_terminal() {
        owner.executor_finished();
    }
    if output
        .failure
        .as_ref()
        .is_some_and(|f| f.kind == pvisor_core::ExecutionFailureKind::ProcessExit)
        && let Some(signal) = output.executor_observations.termination_signal
        && [libc::SIGINT, libc::SIGTERM, libc::SIGHUP].contains(&signal)
    {
        owner.cancel(signal);
    }
    if output.state == ExecutionState::Cancelled {
        owner.begin_cleanup();
    }
}

pub(super) async fn wait(
    managed: pvisor::session_service::RunningSession,
) -> anyhow::Result<pvisor_core::ExecutionResult> {
    let result = managed.wait_with(wait_cli_run).await?;
    if result.state == pvisor_core::ExecutionState::Cancelled
        && let Some(owner) = owner::current()
    {
        owner.cancel(libc::SIGTERM);
    }
    Ok(result)
}

async fn wait_cli_run(
    handle: pvisor::ExecutionHandle,
) -> anyhow::Result<pvisor_core::ExecutionResult> {
    let cancellation = handle.execution().cancellation();
    let wait = handle.wait();
    tokio::pin!(wait);
    tokio::select! {
        result = &mut wait => Ok(result?),
        _ = cancellation.cancelled() => {
            if let Some(owner) = owner::current() {
                owner.cancel(libc::SIGTERM);
                owner.begin_cleanup();
            }
            Ok(wait.await?)
        }
        _ = delegated_shutdown_signal() => {
            if let Some(owner) = owner::current() {
                owner.begin_cleanup();
            }
            cancellation.cancel();
            Ok(wait.await?)
        }
    }
}

async fn delegated_shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};

    if let Some(owner) = owner::current() {
        owner.cancelled().await;
        return;
    }
    let mut terminate = match signal(SignalKind::terminate()) {
        Ok(signal) => signal,
        Err(error) => {
            eprintln!("cannot install SIGTERM handler: {error}");
            return;
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pvisor::{Executor, OverlayNetMode, OverlayNetPolicy};
    use pvisor_core::SessionSpec;
    use std::sync::Arc;
    #[test]
    fn runtime_builder_passes_resolved_network_and_proxy_to_executor_planning() {
        use pvisor_core::{CapabilityDimension, CapabilityEnforcementPlan, NetworkCapability};

        #[derive(Default)]
        struct RequestPlan(std::sync::Mutex<Vec<CapabilityEnforcementPlan>>);
        #[async_trait::async_trait]
        impl Executor for RequestPlan {
            fn descriptor(&self) -> pvisor_core::ExecutorPlan {
                pvisor::ProcessExecutor::default().descriptor()
            }
            fn capability_plan(
                &self,
                spec: &SessionSpec,
                proxy: bool,
            ) -> CapabilityEnforcementPlan {
                assert_eq!(spec.session_id.as_str(), "network-plan");
                let mut plan = CapabilityEnforcementPlan::default();
                if matches!(spec.capabilities.network, NetworkCapability::Deny) {
                    plan = plan.planned(CapabilityDimension::Network, "request-deny");
                }
                if proxy {
                    plan = plan.planned(CapabilityDimension::Models, "request-proxy");
                }
                self.0.lock().unwrap().push(plan.clone());
                plan
            }
            async fn execute(&self, _: &pvisor::ExecutionContext) -> pvisor::ExecutorOutput {
                unreachable!("planning must not execute the workload")
            }
        }
        let root = tempfile::tempdir().unwrap();
        for policy in [OverlayNetPolicy::Public, OverlayNetPolicy::Deny] {
            for proxy in [false, true] {
                let mut config = SessionConfig::default();
                config.overlaynet.mode = if proxy {
                    OverlayNetMode::Proxy
                } else {
                    OverlayNetMode::Off
                };
                config.overlaynet.policy = policy;
                let executor = Arc::new(RequestPlan::default());
                let visor = builder(&config, root.path(), OverlayHint::default(), true)
                    .unwrap()
                    .executor(executor.clone())
                    .build();
                visor
                    .resolve_operation(SessionSpec::process("network-plan", "test", "true"))
                    .unwrap();
                let mut expected = CapabilityEnforcementPlan::default();
                if policy == OverlayNetPolicy::Deny {
                    expected = expected.planned(CapabilityDimension::Network, "request-deny");
                }
                if proxy {
                    expected = expected.planned(CapabilityDimension::Models, "request-proxy");
                }
                assert_eq!(*executor.0.lock().unwrap(), [expected]);
            }
        }
    }
}
