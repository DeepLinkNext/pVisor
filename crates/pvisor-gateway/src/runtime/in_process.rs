//! In-process Gateway for one pVisor Execution (no forked daemon).

use pvisor_overlaynet::api::InterceptionObservation;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::config::ProxyConfig;
use pvisor_core::{ControlController, PolicyControlController};
use pvisor_overlaynet::api::{BandwidthRegistry, InterceptionMetrics, InterceptionSnapshot};
use tokio::sync::oneshot;

/// Owns the Gateway listeners and stops the worker on shutdown or drop.
pub struct InProcessGateway {
    shutdown_tx: Option<oneshot::Sender<()>>,
    join: Option<JoinHandle<Result<()>>>,
    /// Bound HTTP proxy and model endpoint, including the resolved port.
    pub listen: String,
    /// Bound status endpoint, including the resolved port.
    pub admin_listen: String,
    interception_metrics: InterceptionMetrics,
}

/// Execution-scoped network services shared by Gateway and other interception
/// drivers owned by pVisor.
#[derive(Clone)]
pub struct InProcessRuntime {
    /// Host-owned Run identity. Client headers identify only sub-sessions.
    pub root_session_id: Option<String>,
    /// Execution-local model Gateway credential, kept in memory and never snapshotted.
    /// When set, SDK requests must supply it as Bearer, x-api-key or x-goog-api-key;
    /// Gateway consumes it before upstream forwarding. Plain proxy traffic is unchanged.
    pub client_token: Option<String>,
    pub controller: Arc<dyn ControlController>,
    pub interception_metrics: InterceptionMetrics,
    pub bandwidth_registry: BandwidthRegistry,
    /// Resolved-address constraints for the owning execution; use VmEgress for VMs.
    pub resolved_address_policy: pvisor_core::network::ResolvedAddressPolicy,
    pub execution_id: Option<String>,
    /// Disable LLM dispatch for pVisor runs that only need the network proxy.
    pub gateway_enabled: bool,
    pub model_wait: Option<Arc<dyn crate::model_wait::ModelWaitLifecycle>>,
    /// Optional bounded lifecycle notifications. Full or closed channels never block delivery.
    pub model_events: Option<tokio::sync::mpsc::Sender<crate::ModelEvent>>,
}

impl Default for InProcessRuntime {
    fn default() -> Self {
        Self::with_controller(Arc::new(PolicyControlController))
    }
}

impl InProcessRuntime {
    pub(crate) fn with_controller(controller: Arc<dyn ControlController>) -> Self {
        Self {
            root_session_id: None,
            client_token: None,
            controller,
            interception_metrics: InterceptionMetrics::default(),
            bandwidth_registry: BandwidthRegistry::default(),
            resolved_address_policy:
                pvisor_core::network::ResolvedAddressPolicy::HostConnectorAliases,
            execution_id: None,
            gateway_enabled: true,
            model_wait: None,
            model_events: None,
        }
    }
}

impl InProcessGateway {
    /// Bind both listeners using the default controller, without filesystem state.
    pub fn start(config: ProxyConfig) -> Result<Self> {
        Self::start_with_runtime(config, InProcessRuntime::default())
    }

    /// Start a dedicated worker. Returns an error if policy validation, listener
    /// binding or worker startup fails, or readiness takes more than five seconds.
    pub fn start_with_runtime(config: ProxyConfig, runtime: InProcessRuntime) -> Result<Self> {
        let listen = config.listen.clone();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let interception_metrics = runtime.interception_metrics.clone();

        let join = std::thread::Builder::new()
            .name("pvisor-gateway".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context("tokio runtime")?;
                rt.block_on(crate::gateway::serve_with_runtime(
                    config,
                    runtime,
                    Some(Box::new(move |listen, admin_listen| {
                        let _ = ready_tx.send((listen.to_string(), admin_listen.to_string()));
                    })),
                    async {
                        let _ = shutdown_rx.await;
                    },
                ))
            })
            .context("spawn in-process Gateway")?;

        let (listen, admin_listen) = match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(addresses) => addresses,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                join.join()
                    .map_err(|_| anyhow::anyhow!("in-process Gateway thread panicked"))??;
                anyhow::bail!("Gateway exited before becoming ready on http://{listen}");
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                anyhow::bail!("Gateway did not become ready on http://{listen}");
            }
        };

        Ok(Self {
            shutdown_tx: Some(shutdown_tx),
            join: Some(join),
            listen,
            admin_listen,
            interception_metrics,
        })
    }

    /// Read aggregate traffic counters without stopping the worker.
    pub fn interception_snapshot(&self) -> InterceptionSnapshot {
        self.interception_metrics.snapshot()
    }

    /// Stop accepting work and join the worker, propagating any worker error.
    pub fn shutdown(mut self) -> Result<()> {
        self.shutdown_inner()
    }

    fn shutdown_inner(&mut self) -> Result<()> {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let Some(join) = self.join.take() else {
            return Ok(());
        };
        join.join()
            .map_err(|_| anyhow::anyhow!("in-process Gateway thread panicked"))??;
        Ok(())
    }
}

impl Drop for InProcessGateway {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown_inner() {
            tracing::warn!(%error, "failed to stop in-process Gateway during drop");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_reports_listener_errors_without_waiting_for_a_probe_timeout() {
        let config: ProxyConfig =
            toml::from_str("listen = 'invalid-address'\nmodels = []").unwrap();
        let error = InProcessGateway::start(config)
            .err()
            .expect("invalid address should fail startup");
        assert!(
            error
                .to_string()
                .contains("invalid overlaynet listen address")
        );
    }
}
