//! Execution-scoped Gateway + OverlayFS session owned by pVisor.

use super::admission::ExecutionPreparation;
use super::execution::ExecutionRecordState;
use super::implant::{ImplantPlan, OverlayHint};
use super::overlay::{
    OverlayMount, OverlayRecord, StageStart, apply_overlay, discard_overlay, hint_from_record,
    lower_stack_from_config, mount_overlay_record_observed, prepare_overlay_record_mountless,
    resolve_overlay_workspace, stage_overlay_record,
};
use super::registry::{ExecutionRecord, StageLease};
use super::session_service::paths::canonical_candidate;
use anyhow::Context as _;
use pvisor_core::ControlController;
#[cfg(feature = "gateway")]
use pvisor_core::NetworkCapability;
use pvisor_core::network::{NetworkConfig, NetworkPolicy};
use pvisor_core::{ExecutionId, ExecutionState, SessionSpec};
#[cfg(feature = "gateway")]
use pvisor_gateway::injection::proxy_environment;
#[cfg(feature = "gateway")]
use pvisor_gateway::runtime::in_process::{InProcessGateway, InProcessRuntime};
use pvisor_overlayfs::api::{FilesystemMetrics, FsMetrics};
use pvisor_overlaynet::api::{
    BandwidthRegistry, EgressContext, EgressRuntime, InterceptionMetrics,
};
use pvisor_overlaynet::api::{
    EgressControl, InterceptionCoverage, InterceptionObservation, VmNetworkConfiguration,
    VmNetworkRuntime,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Live controls for one Execution: network drivers and optional overlay mount.
pub(crate) struct SessionDrivers {
    #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
    workspace_receipt: std::sync::OnceLock<std::fs::File>,
    #[cfg(feature = "lsm-stage")]
    stage_history: Option<Arc<crate::StageHistory>>,
    workspace_overlay: Option<crate::GuestOverlay>,
    proxy: Option<super::proxy::Proxy>,
    stage_size_bytes: Option<u64>,
    #[cfg(feature = "gateway")]
    gateway: Option<InProcessGateway>,
    vm_network: Option<Arc<std::sync::Mutex<Option<VmNetworkAttachment>>>>,
    network_metrics: Option<InterceptionMetrics>,
    fs_metrics: Option<FsMetrics>,
    overlay: Option<OverlayMount>,
    execution_record: ExecutionRecord,
    _lease: StageLease,
    _workspace_base: Option<Arc<super::owned_workspace::OwnedWorkspace>>,
}

impl SessionDrivers {
    fn assemble(
        spec: &SessionSpec,
        preparation: &ExecutionPreparation,
        storage: &Path,
        execution_id: &ExecutionId,
        overlay: PreparedOverlay,
        network: Option<PreparedNetwork>,
    ) -> anyhow::Result<(Self, OverlayHint)> {
        let mut record =
            initial_execution_record(spec, preparation, storage, execution_id.to_string())?;
        record.overlay = overlay.record;
        record.overlay_lowers = overlay.lowers;
        record.project_apply_scope = overlay.target_scope.or(record.project_apply_scope);
        let (vm_network, network_metrics) = match network {
            Some(network) => {
                record.network_interception = Some(if network.attachment.is_some() {
                    vm_network_profile(spec)
                } else {
                    pvisor_overlaynet::api::InterceptionProfile::explicit_proxy()
                });
                record.network_policy = Some(network.policy);
                (network.attachment, Some(network.metrics))
            }
            None => (None, None),
        };
        let session = Self {
            #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
            workspace_receipt: std::sync::OnceLock::new(),
            #[cfg(feature = "lsm-stage")]
            stage_history: preparation.stage_history.clone(),
            workspace_overlay: workspace_attachment(
                preparation,
                &overlay.hint,
                record.overlay.as_ref(),
            ),
            proxy: None,
            stage_size_bytes: preparation.stage_size_bytes,
            #[cfg(feature = "gateway")]
            gateway: None,
            vm_network,
            network_metrics,
            fs_metrics: overlay.fs_metrics,
            overlay: overlay.mount,
            execution_record: record,
            _lease: overlay.lease,
            _workspace_base: preparation.workspace_base.clone(),
        };
        Ok((session, overlay.hint))
    }

    fn write_prepared_record(&self) -> anyhow::Result<()> {
        crate::util::startup_mark_session("storage.record_write_begin", self.root_session());
        self.execution_record.write()?;
        crate::util::startup_mark_session("storage.record_write_ready", self.root_session());
        Ok(())
    }

    fn publish_implant(
        &mut self,
        spec: &mut SessionSpec,
        plan: &ImplantPlan,
    ) -> anyhow::Result<()> {
        apply_implant(spec, plan);
        let environment = &mut self.execution_record.environment;
        environment.runtime_injected_keys = plan
            .env
            .keys()
            .filter(|key| !environment.projected_keys.contains(key))
            .cloned()
            .collect();
        self.write_prepared_record()
    }

    pub(crate) fn control_metrics(&self) -> (Option<FsMetrics>, Option<InterceptionMetrics>) {
        (self.fs_metrics.clone(), self.network_metrics.clone())
    }

    fn finish_preparation(
        mut self,
        execution_id: &pvisor_core::ExecutionId,
        safe: bool,
        prepare: impl FnOnce(&mut Self) -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        let prepared = self
            .execution_record
            .initialize_apply_observation_locks()
            .and_then(|()| prepare(&mut self));
        if let Err(error) = prepared {
            let message = format!("Execution preparation failed: {error:#}");
            return match self.abort_startup(execution_id, safe, message) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(error.context(format!("startup cleanup failed: {cleanup:#}"))),
            };
        }
        Ok(self)
    }

    fn start_proxy(
        &mut self,
        spec: &mut SessionSpec,
        plan: &mut ImplantPlan,
        listen: &str,
        network: &NetworkConfig,
        controller: Arc<dyn ControlController>,
        execution_id: &pvisor_core::ExecutionId,
    ) -> anyhow::Result<()> {
        let metrics = InterceptionMetrics::default();
        let proxy = super::proxy::Proxy::start(
            listen,
            NetworkPolicy::compile(network)?,
            controller,
            metrics.clone(),
            spec.session_id.to_string(),
            execution_id.to_string(),
        )?;
        spec.metadata.insert(
            crate::executor::sandbox::SANDBOX_PROXY_KEY.into(),
            proxy.listen.clone().into(),
        );
        let url = format!("http://{}", proxy.listen);
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            plan.env.insert(key.into(), url.clone());
        }
        for key in ["NO_PROXY", "no_proxy"] {
            plan.env
                .insert(key.into(), "localhost,127.0.0.1,::1".into());
        }
        mark_proxy_network(plan);
        self.execution_record.overlaynet_listen = Some(proxy.listen.clone());
        self.execution_record.network_interception =
            Some(pvisor_overlaynet::api::InterceptionProfile::explicit_proxy());
        self.execution_record.network_policy = Some(serde_json::to_value(network)?);
        self.network_metrics = Some(metrics);
        self.proxy = Some(proxy);
        Ok(())
    }

    pub(crate) fn root_session(&self) -> &str {
        &self.execution_record.session_id
    }

    pub(crate) fn attachments(&self) -> crate::executor::ExecutionAttachments {
        crate::executor::ExecutionAttachments {
            workspace_overlay: self.workspace_overlay.clone(),
            filesystem: self
                .execution_record
                .overlay
                .as_ref()
                .map(|record| record.access_policy.clone()),
            vm_network: self.vm_network.clone(),
            workspace_base: self._workspace_base.clone(),
        }
    }
    pub(crate) fn record(&self) -> ExecutionRecord {
        self.execution_record.clone()
    }

    pub(crate) fn checkpoint_record(&self) -> Option<ExecutionRecord> {
        self.execution_record
            .overlay
            .as_ref()
            .map(|_| self.execution_record.clone())
    }

    pub(crate) fn execution_snapshot_store(&self) -> anyhow::Result<PathBuf> {
        super::session_execution::snapshot_store(
            &self.execution_record.stage_dir(),
            &self.execution_record.orchestration,
        )
    }

    #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
    pub(crate) fn prepare_workspace_receipt(
        &self,
        temporary: &Path,
    ) -> anyhow::Result<Option<PathBuf>> {
        let Some(record) = &self.execution_record.overlay else {
            return Ok(None);
        };
        if record.generation != 0 || record.auto_discard || record.target == Path::new("/") {
            return Ok(None);
        }
        // The private runner directory is gone before teardown; retain the original inode.
        let path = temporary.join("workspace-storage");
        let reader = std::fs::File::create_new(&path)?;
        anyhow::ensure!(
            self.workspace_receipt.set(reader).is_ok(),
            "workspace already launched"
        );
        Ok(Some(path))
    }

    #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
    fn finish_workspace(&mut self) -> anyhow::Result<()> {
        use crate::execution_inputs::ImageStorage;
        if let Some(file) = self.workspace_receipt.get() {
            match serde_json::from_reader(file)
                .context("missing or invalid VM workspace receipt")?
            {
                storage @ (ImageStorage::Native | ImageStorage::NativeReason(_)) => {
                    super::session_service::versions::native(&mut self.execution_record, &storage);
                }
                ImageStorage::WorkspaceWal(base) => {
                    crate::executor::vm::workspace_wal::finish(&mut self.execution_record, base)?;
                }
            }
        } else if self.workspace_overlay.is_some()
            && self
                .execution_record
                .executor
                .as_ref()
                .is_some_and(|e| e.kind == pvisor_core::ExecutorKind::VirtualMachine)
        {
            super::session_service::versions::native(
                &mut self.execution_record,
                &ImageStorage::Native,
            );
        }
        Ok(())
    }

    pub(crate) fn teardown(
        mut self,
        allow_apply: bool,
        preserve_backing: bool,
    ) -> ExecutionTeardown {
        if let Some(execution) = self.execution_record.execution_id.as_deref() {
            super::instance_control::close_inspections(
                &self.execution_record.session_id,
                execution,
            );
        }
        let mut errors = Vec::new();
        if let Some(proxy) = self.proxy.take()
            && let Err(error) = proxy.shutdown()
        {
            errors.push(format!("shutdown OverlayNet proxy: {error:#}"));
        }

        #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
        let workspace_error = self
            .finish_workspace()
            .err()
            .map(|e| format!("finish VM workspace: {e:#}"));
        #[cfg(not(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64")))]
        let workspace_error: Option<String> = None;
        let mut workspace_confirmed = workspace_error.is_none();
        let mut overlay_unmounted = true;
        if let Some(mount) = self.overlay.take() {
            match mount.unmount() {
                Ok(record) => self.execution_record.overlay = Some(record),
                Err(err) => {
                    overlay_unmounted = false;
                    errors.push(format!("unmount OverlayFS: {err:#}"));
                }
            }
        } else if let Some(error) = workspace_error {
            errors.push(error);
        } else if let Some(record) = self.execution_record.overlay.as_mut()
            && let Err(err) = stage_overlay_record(record)
        {
            workspace_confirmed = false;
            errors.push(format!("stage OverlayFS: {err:#}"));
        }
        if let Some(rec) = self.execution_record.overlay.as_mut()
            && workspace_confirmed
            && !preserve_backing
            && let Err(err) = finalize_overlay(
                rec,
                overlay_unmounted,
                allow_apply,
                self.execution_record.project_apply_scope.as_ref(),
            )
        {
            errors.push(format!("finalize OverlayFS staging: {err:#}"));
        }
        if let Some(metrics) = &self.fs_metrics {
            self.execution_record.filesystem_observation = Some(metrics.snapshot());
        }

        if let Some(metrics) = &self.network_metrics {
            self.execution_record.network_interception_metrics = Some(metrics.snapshot());
        }
        if let Some(network) = self.vm_network.take() {
            match network.lock() {
                Ok(mut attachment) => {
                    if let Some(attachment) = attachment.take() {
                        match attachment.shutdown() {
                            Ok(snapshot) => {
                                self.execution_record.network_interception_metrics = Some(snapshot)
                            }
                            Err(err) => errors.push(format!("shutdown VM OverlayNet: {err:#}")),
                        }
                    }
                }
                Err(_) => errors.push("shutdown VM OverlayNet: attachment lock poisoned".into()),
            }
        }
        #[cfg(feature = "gateway")]
        if let Some(gateway) = self.gateway.take()
            && let Err(err) = gateway.shutdown()
        {
            errors.push(format!("shutdown Gateway: {err:#}"));
        }
        self.execution_record.finished_at_unix_ms = Some(crate::util::unix_now_ms());
        ExecutionTeardown {
            workspace_confirmed,
            #[cfg(feature = "lsm-stage")]
            stage_history: self
                .stage_history
                .filter(|_| allow_apply && errors.is_empty()),
            execution_record: self.execution_record,
            stage_size_bytes: self.stage_size_bytes,
            errors,
            _lease: self._lease,
        }
    }

    /// Finalize durable state when pVisor prepared the Execution drivers but
    /// could not hand the Execution to an executor.
    ///
    /// Preparation writes a live ExecutionRecord and may start an overlay, Gateway,
    /// or VM network attachment.  A later event-publisher failure
    /// must therefore take the same teardown path as an executed Execution
    /// instead of leaving a stale `running` record behind.
    pub(crate) fn abort_startup(
        self,
        execution_id: &pvisor_core::ExecutionId,
        safe_profile_requested: bool,
        message: String,
    ) -> anyhow::Result<()> {
        let session_id = pvisor_core::SessionId::new(self.execution_record.session_id.clone());
        let started_at_unix_ms = self.execution_record.started_at_unix_ms;
        let mut teardown = self.teardown(false, false);
        let mut warnings = Vec::new();
        if let Some(error) = teardown.error_message() {
            warnings.push(format!("execution teardown after startup failure: {error}"));
        }
        let mut result = pvisor_core::ExecutionResult {
            executor_observations: Default::default(),
            session_id,
            execution_id: execution_id.clone(),
            state: ExecutionState::Failed,
            started_at_unix_ms,
            finished_at_unix_ms: crate::util::unix_now_ms(),
            exit_code: None,
            completion_error: None,
            failure: Some(pvisor_core::ExecutionFailure {
                kind: pvisor_core::ExecutionFailureKind::Infrastructure,
                message,
                retryable: true,
            }),
            output: Default::default(),
            value: None,
            metrics: Default::default(),
            artifacts: Vec::new(),
            warnings,
        };
        teardown.persist(&mut result, safe_profile_requested)?;
        teardown.complete(&result)?;
        Ok(())
    }
}

// Never mutate backing data while an overlay may still be mounted. Startup
// failures retain auto-apply effects for review because execution never began.
fn finalize_overlay(
    record: &mut OverlayRecord,
    unmounted: bool,
    allow_apply: bool,
    scope: Option<&super::session_service::ProjectApplyScope>,
) -> anyhow::Result<()> {
    if !unmounted {
        return Ok(());
    }
    if record.auto_discard {
        discard_overlay(record)?;
    } else if record.auto_apply && allow_apply {
        if let Some(scope) = scope.filter(|_| record.target != Path::new("/")) {
            let lower = record
                .baseline_lower
                .as_ref()
                .unwrap_or(&record.target)
                .clone();
            scope.apply_selected(record, &[lower], &Default::default())?;
        } else {
            apply_overlay(record)?;
        }
    }
    Ok(())
}

pub(crate) struct ExecutionTeardown {
    workspace_confirmed: bool,
    #[cfg(feature = "lsm-stage")]
    stage_history: Option<Arc<crate::StageHistory>>,
    execution_record: ExecutionRecord,
    stage_size_bytes: Option<u64>,
    errors: Vec<String>,
    // Finalization is still a mutation of the Session. Keep its exclusive ownership
    // until both the durable result and terminal events have been committed.
    _lease: StageLease,
}

impl ExecutionTeardown {
    pub(crate) fn execution_record(&self) -> &ExecutionRecord {
        &self.execution_record
    }

    pub(crate) fn error_message(&self) -> Option<String> {
        (!self.errors.is_empty()).then(|| self.errors.join("; "))
    }

    pub(crate) fn persist(
        &mut self,
        result: &mut pvisor_core::ExecutionResult,
        safe: bool,
    ) -> anyhow::Result<()> {
        let filesystem = crate::ExecutionBundle::filesystem_summary(self.execution_record())?;
        if result.state == ExecutionState::Completed
            && let Some(limit) = self.stage_size_bytes
        {
            let stage = filesystem
                .as_ref()
                .context("missing staged filesystem for overlayfs.max_size")?;
            let bytes: u128 = stage
                .changes
                .iter()
                .filter_map(|change| change.size_bytes)
                .map(u128::from)
                .sum();
            if bytes > u128::from(limit) {
                result.state = ExecutionState::Failed;
                result.executor_observations.origin = pvisor_core::Origin::Runtime;
                result.failure = Some(pvisor_core::ExecutionFailure {
                    kind: pvisor_core::ExecutionFailureKind::Workload,
                    message: format!("stage size limit exceeded: {bytes} bytes (limit {limit})"),
                    retryable: false,
                });
            }
        }
        crate::ExecutionBundle::capture_with_filesystem(
            self.execution_record(),
            result,
            safe,
            filesystem,
        )?
        .write_result(&self.execution_record().stage_dir(), result)
        .context("write durable Run Bundle failed")?;
        Ok(())
    }

    pub(crate) fn complete(
        &mut self,
        result: &pvisor_core::ExecutionResult,
    ) -> Result<(), pvisor_core::CompletionError> {
        use pvisor_core::{CompletionError, CompletionPhase, CompletionPublication};
        let failure = |phase, error: anyhow::Error| CompletionError {
            phase,
            publication: match error.downcast_ref::<crate::util::PublicationError>() {
                Some(error) if !error.published => CompletionPublication::Rejected,
                _ => CompletionPublication::Unknown,
            },
            message: format!("{error:#}"),
        };
        if !self.workspace_confirmed {
            return Err(CompletionError {
                phase: CompletionPhase::Receipt,
                publication: CompletionPublication::Rejected,
                message: "workspace publication unconfirmed; preserve the stage".into(),
            });
        }
        self.commit_state(result.state)
            .map_err(|error| failure(CompletionPhase::ExecutionProjection, error))?;
        super::completion::Completion::commit(self.execution_record(), result)
            .map_err(|error| failure(CompletionPhase::Receipt, error))?;
        #[cfg(feature = "lsm-stage")]
        if let Some(history) = &self.stage_history
            && let Err(error) = history.record(self.execution_record())
        {
            log::warn!(
                "stage history unavailable for {}: {error:#}",
                result.execution_id
            );
        }
        Ok(())
    }

    pub(crate) fn commit_state(&mut self, state: ExecutionState) -> anyhow::Result<()> {
        self.execution_record.live_control = None;
        self.execution_record.state = super::execution::record_state(state)?;
        self.execution_record.write()
    }
}

#[cfg(feature = "gateway")]
pub(crate) struct GatewayPrepareOpts<'a> {
    pub config: &'a crate::GatewayDriverConfig,
    /// Durable pVisor Session storage and default OverlayFS stage.
    pub storage: &'a Path,
    /// Extra overlay hint from CLI (overrides paths when set).
    pub overlay_override: OverlayHint,
    pub controller: Arc<dyn ControlController>,
    pub bound_model_wait: Option<Arc<dyn pvisor_gateway::model_wait::ModelWaitLifecycle>>,
    pub vm_network: bool,
    pub peers: Option<crate::PeerNetworkSettings>,
    pub execution_id: &'a ExecutionId,
}

pub(crate) enum LocalNetwork {
    None,
    Vm(VmNetworkPrepareOpts),
    Proxy {
        listen: String,
        network: NetworkConfig,
        controller: Arc<dyn ControlController>,
    },
}

#[derive(Clone)]
pub(crate) struct VmNetworkPrepareOpts {
    pub peers: Option<crate::PeerNetworkSettings>,
    pub network: NetworkConfig,
    pub controller: Arc<dyn ControlController>,
    pub execution_id: String,
}

/// Owned network backend and guest transport for one Execution. Fields stay
/// private; install the borrowed stream in a guest adapter, retain this owner
/// through guest exit, then call shutdown. Drop also stops and joins the backend.
/// Any duplicated stream must be closed before shutdown; no live control or
/// checkpoint support is implied by this attachment.
pub struct VmNetworkAttachment {
    guest_config: pvisor_init::api::NetworkConfig,
    guest_stream: std::os::unix::net::UnixStream,
    backend: pvisor_overlaynet::api::VmNetwork,
    enforcing: bool,
}

impl VmNetworkAttachment {
    /// Static guest IPv4 configuration for the transport selected by this owner.
    pub fn guest_config(&self) -> pvisor_init::api::NetworkConfig {
        self.guest_config.clone()
    }
    /// Ethernet address expected by the packet backend.
    pub fn mac_address(&self) -> [u8; 6] {
        pvisor_overlaynet::api::VmNetworkConfig::guest_mac(pvisor_overlaynet::api::GUEST_IPV4)
    }

    /// Whether this backend enforces egress at the guest transport boundary.
    /// This is not evidence that the executor installed that transport.
    pub fn is_enforcing(&self) -> bool {
        self.enforcing
    }
    /// Borrow the full-duplex guest-facing Ethernet stream. Each frame is prefixed
    /// by its four-byte big-endian byte length (excluding the prefix), 14..=65535.
    /// Reads/writes may be partial; this is not a datagram socket. Malformed framing
    /// terminates the backend. Use guest_config/mac_address for guest device setup.
    /// The caller must not retain duplicates
    /// after guest teardown or backend shutdown.
    pub fn guest_stream(&self) -> &std::os::unix::net::UnixStream {
        &self.guest_stream
    }

    /// Close the peer first so a backend blocked on socket I/O can observe EOF
    /// before we join its thread.
    /// Consume the owner and join the backend. On error the owner is still consumed.
    pub fn shutdown(self) -> anyhow::Result<pvisor_overlaynet::api::InterceptionSnapshot> {
        let Self {
            backend,
            guest_stream,
            enforcing: _,
            guest_config: _,
        } = self;
        drop(guest_stream);
        backend.shutdown()
    }
}

fn mark_proxy_network(plan: &mut ImplantPlan) {
    plan.mark_explicit_proxy();
    plan.notes.push(
        "network interception: explicit proxy (cooperative; direct sockets remain ambient)".into(),
    );
}

fn mark_vm_network(plan: &mut ImplantPlan) {
    plan.env
        .insert("PVISOR_OVERLAYNET_DRIVER".into(), "vm-smoltcp".into());
    plan.env
        .insert("PVISOR_OVERLAYNET_STRENGTH".into(), "non-bypassable".into());
    plan.notes.push(
        "network interception: libkrun virtio-net → smoltcp (non-bypassable IPv4 TCP + DNS)".into(),
    );
}

struct PreparedNetwork {
    attachment: Option<Arc<std::sync::Mutex<Option<VmNetworkAttachment>>>>,
    metrics: InterceptionMetrics,
    policy: serde_json::Value,
}

struct PreparedOverlay {
    lease: StageLease,
    mount: Option<OverlayMount>,
    fs_metrics: Option<FsMetrics>,
    hint: OverlayHint,
    record: Option<OverlayRecord>,
    lowers: Vec<std::path::PathBuf>,
    target_scope: Option<super::session_service::ProjectApplyScope>,
}

impl PreparedOverlay {
    fn storage_only(storage: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            lease: StageLease::acquire_new(storage)?,
            mount: None,
            fs_metrics: None,
            hint: OverlayHint::default(),
            record: None,
            lowers: Vec::new(),
            target_scope: None,
        })
    }
}

fn initial_execution_record(
    spec: &SessionSpec,
    preparation: &super::admission::ExecutionPreparation,
    storage: &Path,
    execution_id: String,
) -> anyhow::Result<ExecutionRecord> {
    let process = &spec.invocation;
    let command = std::iter::once(process.program.clone())
        .chain(process.args.iter().cloned())
        .collect::<Vec<_>>();
    Ok(ExecutionRecord {
        execution_id: Some(execution_id),
        schema_version: super::registry::EXECUTION_RECORD_SCHEMA_VERSION,
        completion_protocol: super::completion::VERSION,
        live_control: preparation.live_control.clone(),
        session_id: spec.session_id.as_str().to_string(),
        parent_session_id: spec.parent_session_id.as_ref().map(ToString::to_string),
        task_id: spec.task_id.clone(),
        owner_session_id: spec.session_id.as_str().to_string(),
        agent: spec.agent.name.clone(),
        pid: std::process::id(),
        command,
        executor: Some((&preparation.executor).into()),
        executor_plan: Some(preparation.executor.clone()),
        state: ExecutionRecordState::Running,
        started_at_unix_ms: crate::util::unix_now_ms(),
        finished_at_unix_ms: None,
        storage: storage.to_path_buf(),
        workspace: preparation.workspace.clone(),
        project_apply_scope: spec
            .metadata
            .get(super::session_service::PROJECT_APPLY_SCOPE_KEY)
            .map(
                |value| -> anyhow::Result<super::session_service::ProjectApplyScope> {
                    let scope: super::session_service::ProjectApplyScope =
                        serde_json::from_value(value.clone())?;
                    scope.validate()?;
                    anyhow::ensure!(
                        preparation.workspace.as_deref() == Some(scope.root.as_path()),
                        "project apply scope must match recorded workspace"
                    );
                    Ok(scope)
                },
            )
            .transpose()?,
        overlaynet_listen: None,
        network_interception: None,
        network_interception_metrics: None,
        filesystem_observation: None,
        gateway_listen: None,
        network: serde_json::to_value(&spec.capabilities.network)?,
        network_policy: None,
        environment: preparation.environment.clone(),
        resource_limits: spec.runtime.resource_limits.clone(),
        overlay: None,
        overlay_lowers: Vec::new(),
        lineage: preparation.lineage.clone(),
        orchestration: orchestration_from_spec(spec),
        operation: Some(preparation.operation.clone()),
    })
}

/// Start pVisor's configured Gateway and OverlayFS drivers, then enrich `spec`.
#[cfg(feature = "gateway")]
pub(crate) fn prepare_gateway_execution(
    spec: &mut SessionSpec,
    preparation: &super::admission::ExecutionPreparation,
    opts: GatewayPrepareOpts<'_>,
) -> anyhow::Result<SessionDrivers> {
    let config = &opts.config.proxy;
    spec.agent.name = config.agent_id.clone();
    let storage = canonical_candidate(opts.storage)?;
    let network_metrics = InterceptionMetrics::default();
    let bandwidth_registry = BandwidthRegistry::default();
    let client_token = (opts.config.gateway_enabled
        && config
            .models
            .iter()
            .any(|route| route.api_key.is_some() || route.api_key_env.is_some()))
    .then(|| format!("pvisor-local-{}", uuid::Uuid::new_v4()));
    let gateway = InProcessGateway::start_with_runtime(
        config.clone(),
        InProcessRuntime {
            root_session_id: Some(spec.session_id.to_string()),
            client_token: client_token.clone(),
            controller: Arc::clone(&opts.controller),
            interception_metrics: network_metrics.clone(),
            bandwidth_registry: bandwidth_registry.clone(),
            resolved_address_policy: if opts.vm_network {
                pvisor_core::network::ResolvedAddressPolicy::VmEgress
            } else {
                pvisor_core::network::ResolvedAddressPolicy::HostConnectorAliases
            },
            execution_id: Some(opts.execution_id.to_string()),
            gateway_enabled: opts.config.gateway_enabled,
            model_events: opts.config.model_events.clone(),
            model_wait: opts
                .bound_model_wait
                .or_else(|| opts.config.model_wait.clone()),
        },
    )?;
    spec.metadata.insert(
        crate::executor::sandbox::SANDBOX_PROXY_KEY.into(),
        gateway.listen.clone().into(),
    );

    let overlay = prepare_overlay(
        config.overlay.clone(),
        &storage,
        &opts.overlay_override,
        preparation,
        spec,
    )?;
    let vm_network = opts
        .vm_network
        .then(|| {
            start_vm_network(
                spec,
                VmNetworkPrepareOpts {
                    peers: opts.peers.clone(),
                    network: config.network.clone(),
                    controller: Arc::clone(&opts.controller),
                    execution_id: opts.execution_id.to_string(),
                },
                Some((&gateway.listen, opts.config.gateway_enabled)),
                network_metrics.clone(),
                bandwidth_registry,
            )
        })
        .transpose()?;
    let network = PreparedNetwork {
        attachment: vm_network,
        metrics: network_metrics,
        policy: serde_json::to_value(&config.network)?,
    };
    let (mut session, overlay_hint) = SessionDrivers::assemble(
        spec,
        preparation,
        &storage,
        opts.execution_id,
        overlay,
        Some(network),
    )?;
    let listen = gateway.listen.clone();
    session.execution_record.overlaynet_listen = Some(listen.clone());
    session.execution_record.gateway_listen = opts.config.gateway_enabled.then(|| listen.clone());
    session.gateway = Some(gateway);
    let safe = spec.runtime.profile == pvisor_core::ExecutionProfile::Safe;
    session.finish_preparation(opts.execution_id, safe, |session| {
        let implant = gateway_implant(
            spec,
            SessionImplantOpts {
                preparation,
                listen: &listen,
                overlay: overlay_hint,
                overlay_record: session.execution_record.overlay.as_ref(),
                run_storage: &storage,
                gateway_enabled: opts.config.gateway_enabled,
                vm_network: opts.vm_network,
                local_gateway_token: client_token.as_deref(),
            },
        );
        if opts.config.gateway_enabled
            && let Some(prefix) = opts.config.client_args
        {
            let process = &mut spec.invocation;
            process.args.splice(..0, prefix(&process.program, &listen));
        }
        session.publish_implant(spec, &implant)?;
        // A proxy-only VM still needs guest-reachable addresses.
        if opts.vm_network {
            rewrite_vm_gateway_implant(spec, &listen);
        }
        Ok(())
    })
}

pub(crate) fn prepare_local_execution(
    spec: &mut SessionSpec,
    preparation: &ExecutionPreparation,
    storage: &Path,
    execution_id: &ExecutionId,
    overlay: Option<&OverlayHint>,
    network: LocalNetwork,
) -> anyhow::Result<SessionDrivers> {
    let storage = canonical_candidate(storage)?;
    let overlay = match overlay {
        Some(hint) => {
            let prepared = prepare_overlay(Default::default(), &storage, hint, preparation, spec)?;
            anyhow::ensure!(
                prepared.record.is_some(),
                "overlay preparation requested without a target or lower directory"
            );
            prepared
        }
        None => PreparedOverlay::storage_only(&storage)?,
    };
    let (network, proxy) = match network {
        LocalNetwork::Vm(opts) => (Some(prepare_vm_network(spec, opts)?), None),
        LocalNetwork::Proxy {
            listen,
            network,
            controller,
        } => (None, Some((listen, network, controller))),
        LocalNetwork::None => (None, None),
    };
    let (session, hint) =
        SessionDrivers::assemble(spec, preparation, &storage, execution_id, overlay, network)?;
    let safe = spec.runtime.profile == pvisor_core::ExecutionProfile::Safe;
    session.finish_preparation(execution_id, safe, |session| {
        let mut plan = ImplantPlan::for_session(spec, &spec.capabilities.network);
        plan.env
            .insert("PVISOR_STORAGE".into(), storage.display().to_string());
        if let Some(record) = &session.execution_record.overlay {
            plan.cwd = overlay_cwd(spec, preparation, &hint, Some(record));
            plan.overlay = hint;
            mark_overlay(&mut plan, record);
        } else {
            plan.notes
                .push(format!("durable Session storage: {}", storage.display()));
        }
        if session.vm_network.is_some() {
            mark_vm_network(&mut plan);
        }
        if let Some((listen, network, controller)) = proxy {
            session.start_proxy(spec, &mut plan, &listen, &network, controller, execution_id)?;
        }
        session.publish_implant(spec, &plan)
    })
}

fn vm_network_profile(spec: &SessionSpec) -> pvisor_overlaynet::api::InterceptionProfile {
    let mut profile = pvisor_overlaynet::api::InterceptionProfile::vm_smoltcp();
    profile.peer_ipv4 = spec.metadata.contains_key("pvisor.network.peers");
    profile
}

fn start_vm_network(
    spec: &mut SessionSpec,
    opts: VmNetworkPrepareOpts,
    gateway: Option<(&str, bool)>,
    metrics: InterceptionMetrics,
    bandwidth_registry: BandwidthRegistry,
) -> anyhow::Result<Arc<std::sync::Mutex<Option<VmNetworkAttachment>>>> {
    let mut startup = crate::startup_profile::Span::start("storage.network");
    let policy = NetworkPolicy::compile(&opts.network)?;
    let egress = if opts.peers.is_some() {
        EgressRuntime::for_peer_network(policy, bandwidth_registry)?
    } else {
        EgressRuntime::with_bandwidth_registry(policy, opts.controller, bandwidth_registry)
    };
    let mut config = pvisor_overlaynet::api::VmNetworkConfig::new(
        egress,
        EgressContext {
            root_session_id: Some(spec.session_id.as_str().to_owned()),
            execution_id: Some(opts.execution_id),
        },
    );
    config.metrics = metrics;
    config.peer_network = opts
        .peers
        .as_ref()
        .map(crate::PeerNetworkSettings::resolve)
        .transpose()?;
    let guest_address = config
        .peer_network
        .as_ref()
        .map_or(pvisor_overlaynet::api::GUEST_IPV4, |peer| peer.address);
    let router = config
        .peer_network
        .as_ref()
        .map_or(pvisor_overlaynet::api::ROUTER_IPV4, |p| p.gateway);
    spec.metadata.insert(
        "pvisor.network.gateway_ipv4".into(),
        serde_json::to_value(router)?,
    );
    spec.metadata.remove("pvisor.network.peers");
    if let Some(peers) = &opts.peers {
        spec.metadata
            .insert("pvisor.network.peers".into(), serde_json::to_value(peers)?);
    }
    if let Some((listen, _)) = gateway {
        let host: std::net::SocketAddr = listen
            .strip_prefix("http://")
            .or_else(|| listen.strip_prefix("https://"))
            .unwrap_or(listen)
            .parse()
            .with_context(|| format!("parse Execution Gateway listen address `{listen}`"))?;
        config.gateway = Some(pvisor_overlaynet::api::VmGatewayRoute {
            guest_port: host.port(),
            host,
        });
    }
    let (transport, guest_stream) = std::os::unix::net::UnixStream::pair()?;
    transport.set_nonblocking(true)?;
    let backend = pvisor_overlaynet::api::VmNetwork::start_with_io(config, move || {
        tokio::net::UnixStream::from_std(transport)
    })?;
    spec.metadata.insert(
        "pvisor.network.driver".into(),
        serde_json::Value::String("vm-smoltcp".into()),
    );
    spec.metadata.insert(
        "pvisor.network.guest_ipv4".into(),
        serde_json::Value::String(guest_address.to_string()),
    );
    startup.success(None);
    Ok(Arc::new(std::sync::Mutex::new(Some(VmNetworkAttachment {
        guest_stream,
        backend,
        // Even a public policy is enforced at the guest's only network device:
        // the guest cannot bypass smoltcp by opening a host socket.
        enforcing: true,
        guest_config: pvisor_init::api::NetworkConfig {
            address: guest_address.octets(),
            gateway: router.octets(),
        },
    }))))
}

fn prepare_vm_network(
    spec: &mut SessionSpec,
    opts: VmNetworkPrepareOpts,
) -> anyhow::Result<PreparedNetwork> {
    let metrics = InterceptionMetrics::default();
    let policy = serde_json::to_value(&opts.network)?;
    let attachment = start_vm_network(
        spec,
        opts,
        None,
        metrics.clone(),
        BandwidthRegistry::default(),
    )?;
    Ok(PreparedNetwork {
        attachment: Some(attachment),
        metrics,
        policy,
    })
}

#[cfg(any(feature = "gateway", test))]
fn rewrite_vm_gateway_implant(spec: &mut SessionSpec, listen: &str) {
    let listen = listen.trim_end_matches('/');
    let listen_authority = listen
        .strip_prefix("http://")
        .or_else(|| listen.strip_prefix("https://"))
        .unwrap_or(listen);
    let gateway_port = listen_authority
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .expect("Gateway listen address was validated before implant rewriting");
    let router = spec
        .metadata
        .get("pvisor.network.gateway_ipv4")
        .and_then(|v| v.as_str())
        .unwrap_or("192.0.2.1")
        .to_owned();
    let virtual_base = format!("http://{router}:{gateway_port}");
    let mut source_bases = vec![
        format!("http://{listen_authority}"),
        format!("https://{listen_authority}"),
    ];
    if listen_authority.starts_with("127.0.0.1:") {
        source_bases.push(format!("http://localhost:{gateway_port}"));
        source_bases.push(format!("https://localhost:{gateway_port}"));
    } else if listen_authority.starts_with("localhost:") {
        source_bases.push(format!("http://127.0.0.1:{gateway_port}"));
        source_bases.push(format!("https://127.0.0.1:{gateway_port}"));
    }
    let process = &mut spec.invocation;
    for value in process.env.values_mut() {
        for source in &source_bases {
            if value.contains(source) {
                *value = value.replace(source, &virtual_base);
            }
        }
    }
    for argument in &mut process.args {
        for source in &source_bases {
            if argument.contains(source) {
                *argument = argument.replace(source, &virtual_base);
            }
        }
    }
    let no_proxy = format!("127.0.0.1,localhost,{router}");
    process.env.insert("NO_PROXY".into(), no_proxy.clone());
    process.env.insert("no_proxy".into(), no_proxy);
    process
        .env
        .insert("PVISOR_GATEWAY_VIRTUAL_ADDR".into(), virtual_base);
}

fn orchestration_from_spec(
    spec: &SessionSpec,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    spec.metadata
        .iter()
        .filter(|(key, _)| {
            key.starts_with("pvisor.orchestration.") || key.starts_with("pvisor.supervisor.")
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn apply_overlay_override(
    overlay_cfg: &mut pvisor_core::overlay::OverlayConfig,
    overlay_override: &OverlayHint,
) {
    if let Some(recording) = overlay_override.recording {
        overlay_cfg.recording = recording;
    }
    if let Some(durability) = overlay_override.durability {
        overlay_cfg.durability = durability;
    }
    if overlay_override != &OverlayHint::default() {
        overlay_cfg.access_policy = overlay_override.access_policy.clone();
    }
    overlay_cfg.auto_apply = overlay_override.auto_apply;
    overlay_cfg.auto_discard = overlay_override.auto_discard;
    overlay_cfg.protect_target = overlay_override.protect_target;
    if let Some(stage) = &overlay_override.stage_dir {
        overlay_cfg.stage_dir = Some(stage.display().to_string());
        overlay_cfg.enabled = true;
    }
    if let Some(merged) = &overlay_override.merged_dir {
        overlay_cfg.merged_dir = Some(merged.display().to_string());
        overlay_cfg.enabled = true;
    }
    if let Some(upper) = &overlay_override.upper_dir {
        overlay_cfg.upper_dir = Some(upper.display().to_string());
    }
    if let Some(work) = &overlay_override.work_dir {
        overlay_cfg.work_dir = Some(work.display().to_string());
    }
    if !overlay_override.lower_dirs.is_empty() {
        // The final lower is the base/apply target; preceding entries are
        // read-only compose layers ordered from highest to lowest priority.
        if overlay_cfg.target.is_none() {
            let (target, compose) = overlay_override
                .lower_dirs
                .split_last()
                .expect("non-empty lower stack");
            overlay_cfg.target = Some(target.display().to_string());
            overlay_cfg.lower_dirs = compose.iter().map(|p| p.display().to_string()).collect();
        } else {
            overlay_cfg.lower_dirs = overlay_override
                .lower_dirs
                .iter()
                .map(|p| p.display().to_string())
                .collect();
        }
        overlay_cfg.enabled = true;
    }
    if let Some(saved) = &overlay_override.execution_snapshot {
        overlay_cfg.target = Some(saved.target.display().to_string());
        overlay_cfg.lower_dirs = overlay_override
            .lower_dirs
            .iter()
            .map(|p| p.display().to_string())
            .collect();
    }
}

// Do not infer immutable from digest-looking paths, protect_target or a frozen
// baseline. Normalization may insert/replace lowers, so only an exact final
// stack can inherit the caller's explicit per-physical-layer promises.
fn validated_lower_mutability(
    hint: &OverlayHint,
    lowers: &[PathBuf],
) -> anyhow::Result<Vec<pvisor_overlay_core::LayerMutability>> {
    use pvisor_overlay_core::LayerMutability;
    if hint.lower_mutability.is_empty() {
        return Ok(vec![LayerMutability::Mutable; lowers.len()]);
    }
    anyhow::ensure!(
        hint.lower_mutability.len() == hint.lower_dirs.len(),
        "lower mutability length mismatch"
    );
    anyhow::ensure!(
        hint.lower_dirs.len() == lowers.len(),
        "lower mutability requires exact normalized lower stack"
    );
    for (declared, actual) in hint.lower_dirs.iter().zip(lowers) {
        anyhow::ensure!(
            declared.canonicalize()? == actual.canonicalize()?,
            "lower mutability cannot transfer to a replacement lower"
        );
    }
    Ok(hint.lower_mutability.clone())
}

fn prepare_overlay(
    mut config: pvisor_core::overlay::OverlayConfig,
    storage: &Path,
    declaration: &OverlayHint,
    preparation: &ExecutionPreparation,
    spec: &SessionSpec,
) -> anyhow::Result<PreparedOverlay> {
    apply_overlay_override(&mut config, declaration);
    config
        .recording
        .validate(config.durability)
        .map_err(anyhow::Error::msg)?;
    crate::util::startup_mark_session("storage.overlay_begin", spec.session_id.as_str());
    let overlay = open_overlay(&config, storage, declaration, preparation, spec)?;
    crate::util::startup_mark_session("storage.overlay_ready", spec.session_id.as_str());
    Ok(overlay)
}

fn open_overlay(
    overlay_cfg: &pvisor_core::overlay::OverlayConfig,
    storage: &Path,
    declaration: &OverlayHint,
    preparation: &super::admission::ExecutionPreparation,
    spec: &SessionSpec,
) -> anyhow::Result<PreparedOverlay> {
    let root_session = spec.session_id.as_str();
    let mountless = preparation.guest_workspace_overlay;
    let workspace_base = preparation.workspace_base.as_deref();
    let execution_snapshot = declaration.execution_snapshot.as_ref();
    let start = if execution_snapshot.is_some() {
        StageStart::ExecutionSnapshot
    } else if preparation.lineage.is_some() {
        StageStart::WorkspaceFork
    } else {
        StageStart::Fresh
    };
    if !overlay_cfg.enabled && overlay_cfg.target.is_none() {
        return PreparedOverlay::storage_only(storage);
    }
    anyhow::ensure!(
        mountless || cfg!(target_os = "linux"),
        "Host staging requires Linux FUSE; use a VM with virtio-fs"
    );
    match resolve_overlay_workspace(overlay_cfg, storage, root_session)? {
        Some(mut record) => {
            #[cfg(feature = "lsm-stage")]
            if let Some(history) = &preparation.stage_history {
                let mut resolved = hint_from_record(&record, vec![record.target.clone()]);
                resolved.durability = Some(overlay_cfg.durability);
                history.validate(&resolved, Some(storage))?;
            }
            if let Some(owner) = workspace_base {
                anyhow::ensure!(
                    mountless && execution_snapshot.is_none(),
                    "owned workspace requires a fresh native VM stage"
                );
                owner.validate_record(&record, storage)?;
            }
            let lease =
                crate::util::persistence_step(root_session, "overlay", "lease_prepare", || {
                    StageLease::acquire_new(&record.stage_dir)
                })?;
            let target_scope = if record.protect_target || execution_snapshot.is_some() {
                None
            } else {
                if start == StageStart::Fresh
                    && workspace_base.is_none()
                    && !record.target.try_exists()?
                {
                    use pvisor_core::persistence::Persistence;
                    Persistence::create_dir_all_durable(&record.target)?;
                }
                let target = record.target.canonicalize()?;
                (target != Path::new("/"))
                    .then(|| super::session_service::ProjectApplyScope::capture(&target))
                    .transpose()?
            };
            let lowers = if let Some(owner) = workspace_base {
                owner.validate_record(&record, storage)?;
                record.target = owner.target.clone();
                record.baseline_lower = Some(owner.base.root());
                vec![owner.base.root()]
            } else if let Some(saved) = execution_snapshot {
                anyhow::ensure!(mountless, "execution snapshot backing requires a native VM");
                record.target = saved.target.clone();
                record.baseline_lower = saved.baseline_lower.clone();
                record.excluded_paths = saved.excluded_paths.clone();
                overlay_cfg
                    .lower_dirs
                    .iter()
                    .map(PathBuf::from)
                    .collect::<Vec<_>>()
            } else {
                lower_stack_from_config(overlay_cfg, storage, &mut record, !mountless)?
            };
            let lower_mutability = if workspace_base.is_some() {
                vec![pvisor_overlay_core::LayerMutability::Immutable]
            } else {
                validated_lower_mutability(declaration, &lowers)?
            };
            let (mount, record, fs_metrics) = if mountless {
                (
                    None,
                    prepare_overlay_record_mountless(
                        &record,
                        &lowers,
                        super::overlay::MountlessBaseline {
                            mutability: &lower_mutability,
                            owner: workspace_base.map(|owner| &owner.base),
                        },
                        root_session,
                        start,
                        overlay_cfg.durability,
                        overlay_cfg.recording,
                    )?,
                    None,
                )
            } else {
                #[cfg(target_os = "linux")]
                let private_mount = if crate::executor::sandbox::sandbox_required(spec) {
                    let process = &spec.invocation;
                    super::overlay::private_host_mount(&mut record, process)?
                } else {
                    None
                };
                let metrics = FsMetrics::default();
                let mount = mount_overlay_record_observed(
                    &record,
                    &lowers,
                    Some(metrics.clone()),
                    &lower_mutability,
                    start,
                    overlay_cfg.durability,
                    overlay_cfg.recording,
                )?;
                #[cfg(target_os = "linux")]
                if let Some(directory) = private_mount {
                    // The live mount now removes the directory after unmount.
                    let _ = directory.keep();
                }
                let record = mount.record().clone();
                (Some(mount), record, Some(metrics))
            };
            if let Some(owner) = workspace_base {
                owner.write_receipt(&record.stage_dir)?;
            }
            super::overlay::save_lower_mutability(&record.stage_dir, &lowers, &lower_mutability)?;
            let mut hint = hint_from_record(&record, lowers.clone());
            hint.lower_mutability = lower_mutability;
            if mountless {
                hint.merged_dir = None;
            }
            Ok(PreparedOverlay {
                lease,
                mount,
                fs_metrics,
                hint,
                record: Some(record),
                lowers,
                target_scope,
            })
        }
        None => PreparedOverlay::storage_only(storage),
    }
}

fn workspace_attachment(
    preparation: &super::admission::ExecutionPreparation,
    hint: &OverlayHint,
    record: Option<&OverlayRecord>,
) -> Option<crate::GuestOverlay> {
    if !preparation.guest_workspace_overlay {
        return None;
    }
    let record = record?;
    Some(crate::GuestOverlay::from_stage(
        record,
        hint.lower_dirs.clone(),
        hint.lower_mutability.clone(),
    ))
}

#[cfg(feature = "gateway")]
struct SessionImplantOpts<'a> {
    preparation: &'a super::admission::ExecutionPreparation,
    listen: &'a str,
    overlay: OverlayHint,
    overlay_record: Option<&'a OverlayRecord>,
    run_storage: &'a Path,
    gateway_enabled: bool,
    vm_network: bool,
    local_gateway_token: Option<&'a str>,
}

#[cfg(feature = "gateway")]
fn gateway_implant(spec: &SessionSpec, opts: SessionImplantOpts<'_>) -> ImplantPlan {
    let SessionImplantOpts {
        preparation,
        listen,
        overlay,
        overlay_record,
        run_storage,
        gateway_enabled,
        vm_network,
        local_gateway_token,
    } = opts;
    let mut plan = ImplantPlan {
        cwd: overlay_cwd(spec, preparation, &overlay, overlay_record),
        overlay,
        ..ImplantPlan::for_session(spec, &spec.capabilities.network)
    };

    plan.env
        .insert("PVISOR_STORAGE".into(), run_storage.display().to_string());
    plan.notes
        .push("network service: in-process HTTP proxy started".into());

    plan.env
        .extend(proxy_environment(listen, local_gateway_token));
    if !gateway_enabled {
        for key in [
            "OPENAI_BASE_URL",
            "OPENAI_API_BASE",
            "AZURE_OPENAI_ENDPOINT",
            "ANTHROPIC_BASE_URL",
            "GEMINI_API_BASE",
        ] {
            plan.env.remove(key);
        }
    }
    plan.notes
        .push(format!("network service: proxy env → http://{listen}"));
    if vm_network {
        mark_vm_network(&mut plan);
    } else {
        mark_proxy_network(&mut plan);
    }

    let traffic = if vm_network {
        "VM"
    } else {
        "intercepted proxy"
    };
    plan.notes.push(match &spec.capabilities.network {
        NetworkCapability::Scoped { .. } => "network: session > workspace > user policy".into(),
        NetworkCapability::Ambient => "network: ambient (from Gateway config)".into(),
        NetworkCapability::Deny if vm_network => {
            "network: deny on the non-bypassable VM data plane".into()
        }
        NetworkCapability::Deny => "network: deny for traffic intercepted by the proxy".into(),
        NetworkCapability::AllowList { hosts, rules } => format!(
            "network: allowlist ({} legacy hosts, {} structured rules, applied to {traffic} traffic)",
            hosts.len(),
            rules.len()
        ),
        NetworkCapability::Policy { allow, deny, limits, .. } => format!(
            "network: policy ({} allow, {} deny, {} bandwidth limits, applied to {traffic} traffic)",
            allow.len(),
            deny.len(),
            limits.len()
        ),
    });

    if let Some(rec) = overlay_record {
        mark_overlay(&mut plan, rec);
    } else if plan.overlay.merged_dir.is_some() {
        plan.notes
            .push("filesystem: embedded overlay merged root as cwd".into());
    } else {
        plan.notes.push("filesystem: host view (no overlay)".into());
    }

    plan
}

fn mark_overlay(plan: &mut ImplantPlan, rec: &OverlayRecord) {
    plan.env.insert(
        "PVISOR_OVERLAY_TARGET".into(),
        rec.target.display().to_string(),
    );
    plan.env.insert(
        "PVISOR_OVERLAY_UPPER".into(),
        rec.upper.path().display().to_string(),
    );
    plan.env.insert(
        "PVISOR_OVERLAY_STAGE".into(),
        rec.stage_dir.display().to_string(),
    );
    plan.env.insert("PVISOR_OVERLAY_ID".into(), rec.id.clone());
    plan.notes.push(format!(
        "filesystem: overlay target={} staging={} (apply later unless auto_apply)",
        rec.target.display(),
        rec.stage_dir.display()
    ));
}

fn process_cwd(spec: &SessionSpec) -> Option<PathBuf> {
    spec.invocation
        .cwd
        .as_ref()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
}

fn overlay_cwd(
    spec: &SessionSpec,
    preparation: &super::admission::ExecutionPreparation,
    overlay: &OverlayHint,
    record: Option<&OverlayRecord>,
) -> Option<PathBuf> {
    // Only Linux binds the merged view over the original path in a private root.
    if cfg!(target_os = "linux")
        && crate::executor::sandbox::sandbox_required(spec)
        && !preparation.guest_workspace_overlay
        && overlay.merged_dir.is_some()
        && let Some(record) = record
    {
        return Some(record.target.clone());
    }
    overlay.merged_dir.clone().or_else(|| process_cwd(spec))
}

pub(super) fn apply_implant(spec: &mut SessionSpec, plan: &ImplantPlan) {
    let process = &mut spec.invocation;
    for (key, value) in &plan.env {
        process
            .env
            .entry(key.clone())
            .or_insert_with(|| value.clone());
    }
    if process.cwd.is_none()
        && let Some(cwd) = &plan.cwd
    {
        process.cwd = Some(cwd.display().to_string());
    }
    spec.metadata
        .insert("pvisor.runtime.implant".into(), plan.as_metadata_json());
}

#[cfg(test)]
mod tests {
    #[test]
    fn project_apply_contract_requires_matching_initial_workspace() {
        use crate::runtime::session_service::{PROJECT_APPLY_SCOPE_KEY, ProjectApplyScope};
        let root = tempfile::tempdir().unwrap();
        let project = root.path().canonicalize().unwrap();
        let scope = ProjectApplyScope::capture(&project).unwrap();
        for workspace in [None, Some(project.join("other")), Some(project.clone())] {
            let mut spec = pvisor_core::SessionSpec::process("scope-binding", "test", "true");
            spec.metadata.insert(
                PROJECT_APPLY_SCOPE_KEY.into(),
                serde_json::to_value(&scope).unwrap(),
            );
            if let Some(workspace) = &workspace {
                spec.metadata.insert(
                    "pvisor.workspace".into(),
                    serde_json::to_value(workspace).unwrap(),
                );
            }
            let preparation = crate::PVisor::new()
                .resolve_session(spec.clone())
                .unwrap()
                .preparation;
            let result = super::initial_execution_record(
                &spec,
                &preparation,
                root.path(),
                "execution-scope".into(),
            );
            if workspace.as_ref() == Some(&project) {
                let record = result.unwrap();
                assert_eq!(record.project_apply_scope.as_ref(), Some(&scope));
                assert_eq!(record.workspace.as_ref(), Some(&project));
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("must match recorded workspace")
                );
            }
        }
        let spec = pvisor_core::SessionSpec::process("no-scope", "test", "true");
        let preparation = crate::PVisor::new()
            .resolve_session(spec.clone())
            .unwrap()
            .preparation;
        let record = super::initial_execution_record(
            &spec,
            &preparation,
            root.path(),
            "execution-no-scope".into(),
        )
        .unwrap();
        assert!(record.project_apply_scope.is_none());
    }

    #[test]
    fn lower_promises_require_exact_final_physical_stack() {
        use pvisor_overlay_core::LayerMutability::{Immutable, Mutable};
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        for path in [&a, &b] {
            std::fs::create_dir(path).unwrap();
        }
        let mut hint = super::OverlayHint {
            lower_dirs: vec![a.clone(), b.clone()],
            lower_mutability: vec![Immutable, Mutable],
            ..Default::default()
        };
        assert_eq!(
            super::validated_lower_mutability(&hint, &[a.clone(), b.clone()]).unwrap(),
            [Immutable, Mutable]
        );
        assert!(super::validated_lower_mutability(&hint, &[b.clone(), a.clone()]).is_err());
        assert!(super::validated_lower_mutability(&hint, std::slice::from_ref(&a)).is_err());
        hint.lower_mutability.pop();
        assert!(super::validated_lower_mutability(&hint, &[a.clone(), b.clone()]).is_err());
        hint.lower_mutability.clear();
        assert_eq!(
            super::validated_lower_mutability(&hint, &[b, a]).unwrap(),
            [Mutable, Mutable]
        );
    }

    #[cfg(feature = "lsm-stage")]
    #[test]
    fn stage_history_follows_confirmed_execution_and_never_changes_completion() -> anyhow::Result<()>
    {
        use pvisor_overlay_core::{OverlayCore, stage};
        use std::{fs, io::Write, path::Path, sync::Arc};

        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let target = root.join("project");
        let archive = root.join("archive");
        fs::create_dir(&target)?;
        let history = Arc::new(crate::StageHistory::create(&archive, &target)?);
        for (i, files) in [
            vec![("a", "one"), ("b", "kept")],
            vec![("a", "two")],
            vec![],
            vec![("lost", "no receipt")],
            vec![("broken", "changed after seal")],
            vec![("separate", "other workspace proposal")],
        ]
        .into_iter()
        .enumerate()
        {
            let storage = root.join(format!("run-{i}"));
            let owner = if i == 5 { "other" } else { "history" };
            let mut spec = pvisor_core::SessionSpec::process(owner, "test", "true");
            let preparation = crate::PVisor::builder()
                .stage_history(history.clone())
                .overlay(crate::OverlayHint {
                    lower_dirs: vec![target.clone()],
                    stage_dir: Some(storage.clone()),
                    ..Default::default()
                })
                .build()
                .resolve_session(spec.clone())?
                .preparation;
            let execution = pvisor_core::ExecutionId::new(format!("exec-{i}"));
            let mut session = super::prepare_local_execution(
                &mut spec,
                &preparation,
                &storage,
                &execution,
                None,
                super::LocalNetwork::None,
            )?;
            let record = crate::runtime::new_stage_record(owner, target.clone(), storage.clone());
            let journal = storage.join("preimages");
            stage::begin(&journal, stage::StageDurability::Checkpoint)?;
            fs::create_dir(journal.join("entries"))?;
            fs::write(
                journal.join("complete-v1"),
                b"pvisor-overlay-preimage-journal-v1\n",
            )?;
            fs::create_dir(record.upper.path())?;
            let core = OverlayCore::open_existing(
                vec![target.clone()],
                record.upper.path().to_owned(),
                None,
                vec![],
                Some(journal),
            )?
            .with_compact_preimages()?;
            for (name, data) in files {
                core.create_file(Path::new(name), 0o600, libc::O_WRONLY)?
                    .write_all(data.as_bytes())?;
            }
            drop(core);
            session.execution_record.project_apply_scope =
                Some(crate::session_service::ProjectApplyScope::capture(&target)?);
            session.execution_record.overlay_lowers = vec![target.clone()];
            session.execution_record.overlay = Some(record);
            let mut teardown = session.teardown(true, false);
            assert_eq!(teardown.error_message(), None);
            let mut result: pvisor_core::ExecutionResult =
                serde_json::from_value(serde_json::json!({
                    "run_id":spec.session_id, "execution_id":execution, "state":"completed",
                    "started_at_unix_ms":teardown.execution_record().started_at_unix_ms,
                    "finished_at_unix_ms":pvisor_core::unix_now_ms(), "exit_code":0
                }))?;
            teardown.persist(&mut result, false)?;
            if i == 3 {
                fs::create_dir(storage.join("completion.json"))?;
                assert!(teardown.complete(&result).is_err());
            } else {
                if i == 4 {
                    fs::write(storage.join("upper/broken"), b"tampered")?;
                }
                teardown.complete(&result)?;
                teardown.complete(&result)?;
                assert!(
                    crate::runtime::completion::Completion::load(teardown.execution_record())?
                        .is_some()
                );
            }
            assert_eq!(
                history.entries()?.len(),
                (i + 1).min(3) + usize::from(i == 5)
            );
        }
        drop(history);
        let reopened = crate::StageHistory::open(&archive)?;
        let entries = reopened.entries()?;
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].execution_id, "exec-0");
        assert_eq!(entries[1].session_id, "history");
        let [one, two, three] = [
            entries[0].revision,
            entries[1].revision,
            entries[2].revision,
        ];
        assert_eq!(reopened.read(one, Path::new("a"))?, Some(b"one".to_vec()));
        assert_eq!(reopened.read(two, Path::new("a"))?, Some(b"two".to_vec()));
        assert_eq!(reopened.diff(one, two)?, [Path::new("a"), Path::new("b")]);
        assert_eq!(reopened.diff(two, three)?, [Path::new("a")]);
        assert_eq!(reopened.paths(two)?, [Path::new("a")]);
        assert!(reopened.paths(three)?.is_empty());
        let views = root.join("views");
        fs::create_dir(&views)?;
        let view = reopened.checkout(one, &views)?;
        assert_eq!(fs::read(view.path().join("b"))?, b"kept");
        assert_eq!(reopened.resolve("history")?.revision, three);
        assert_eq!(reopened.resolve("history@1")?.revision, one);
        assert!(reopened.resolve("other@1").is_err());
        let other = reopened.resolve("other")?.revision;
        assert_eq!(reopened.paths(other)?, [Path::new("separate")]);
        assert!(reopened.resume_branch(other).is_err());
        assert!(
            reopened
                .resolve(&format!("history@{}", other.number()))
                .is_err()
        );
        assert!(reopened.resolve("history@0").is_err());
        assert!(reopened.resolve("history@").is_err());
        assert!(reopened.resolve("history@1970-01-01T00:00:00Z").is_err());
        let time = reopened.committed_at(three)?.unwrap();
        let instant = chrono::DateTime::from_timestamp_millis(time as i64)
            .unwrap()
            .to_rfc3339();
        assert_eq!(
            reopened.resolve(&format!("history@{instant}"))?.revision,
            three
        );
        assert!(reopened.compact_range("history@1", "other").is_err());
        assert!(reopened.compact_range("history@2", "history@1").is_err());
        let baseline = {
            let mut flat = reopened.compact_range("history@1", "history@2")?;
            let pack = flat.pack()?;
            assert_eq!(flat.paths()?, [Path::new("a")]);
            assert_eq!(flat.read(Path::new("a"))?, Some(b"two".to_vec()));
            flat.commit(&[crate::StageEdit::Put(Path::new("a"), b"squashed")])?;
            assert!(flat.pack().is_err());
            assert_eq!(pack.read(Path::new("a"))?, Some(b"two".to_vec()));
            flat.compact()?.head()
        };
        let nested_tip = {
            let mut branch = reopened.fork("history@1")?;
            let mut stale = reopened.resume_branch(branch.head())?;
            let revision = branch.commit(&[crate::StageEdit::Remove(Path::new("b"))])?;
            assert!(
                stale
                    .commit(&[crate::StageEdit::Remove(Path::new("a"))])
                    .is_err()
            );
            assert!(
                reopened
                    .resolve(&format!("history@{}", revision.number()))
                    .is_err()
            );
            let mut nested = branch.fork()?;
            nested.commit(&[crate::StageEdit::Put(Path::new("a"), b"private")])?
        };
        drop(reopened);
        let reopened = crate::StageHistory::open(&archive)?;
        let nested = reopened.resume_branch(nested_tip)?;
        let flat = reopened.resume_branch(baseline)?;
        assert_eq!(flat.read(Path::new("a"))?, Some(b"squashed".to_vec()));
        assert_eq!(reopened.resolve("history")?.revision, three);
        assert_eq!(nested.paths()?, [Path::new("a")]);
        assert_eq!(nested.read(Path::new("a"))?, Some(b"private".to_vec()));
        assert_eq!(reopened.entries()?, entries);
        assert_eq!(reopened.read(one, Path::new("b"))?, Some(b"kept".to_vec()));
        assert!(fs::read_dir(&target)?.next().is_none());
        Ok(())
    }

    #[rstest::rstest]
    #[case::exact(7, pvisor_core::ExecutionState::Completed)]
    #[case::over(6, pvisor_core::ExecutionState::Failed)]
    fn staged_size_uses_the_changeset_before_publishing_completion(
        #[case] limit: u64,
        #[case] expected: pvisor_core::ExecutionState,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("project");
        let storage = temp.path().join("stage");
        std::fs::create_dir(&target).unwrap();
        let overlay = crate::OverlayHint {
            lower_dirs: vec![target],
            stage_dir: Some(storage.clone()),
            stage_size_bytes: Some(limit),
            ..Default::default()
        };
        let mut spec = pvisor_core::SessionSpec::process("limited", "test", "true");
        let preparation = crate::PVisor::builder()
            .overlay(overlay)
            .build()
            .resolve_session(spec.clone())
            .unwrap()
            .preparation;
        let execution = pvisor_core::ExecutionId::new("limited-execution");
        let mut session = super::prepare_local_execution(
            &mut spec,
            &preparation,
            &storage,
            &execution,
            None,
            super::LocalNetwork::None,
        )
        .unwrap();
        // Supply the sealed upper that a successful unmount hands to completion.
        let mut record = crate::runtime::overlay::new_stage_record(
            "limited",
            temp.path().join("project"),
            storage.clone(),
        );
        record.state = pvisor_core::overlay::OverlayState::Staged;
        let upper = record.upper.path();
        std::fs::create_dir(upper).unwrap();
        std::fs::write(upper.join("one"), b"123").unwrap();
        std::fs::write(upper.join("two"), b"4567").unwrap();
        std::fs::write(storage.join("events.jsonl"), [0u8; 1024]).unwrap();
        session.execution_record.overlay_lowers = vec![record.target.clone()];
        session.execution_record.overlay = Some(record);
        let mut teardown = session.teardown(true, false);
        assert!(teardown.error_message().is_none());
        let mut result: pvisor_core::ExecutionResult = serde_json::from_value(serde_json::json!({
            "run_id":spec.session_id,"execution_id":execution,"state":"completed",
            "started_at_unix_ms":teardown.execution_record().started_at_unix_ms,
            "finished_at_unix_ms":pvisor_core::unix_now_ms(),"exit_code":0
        }))
        .unwrap();
        teardown.persist(&mut result, false).unwrap();
        teardown.complete(&result).unwrap();
        drop(teardown);
        assert_eq!(result.state, expected);
        let bundle = crate::ExecutionBundle::read(&storage).unwrap();
        assert_eq!(bundle.execution.state, expected);
        assert_eq!(bundle.execution.exit_code, Some(0));
        let record = crate::ExecutionRecord::read(&storage).unwrap();
        assert_eq!(
            record.state,
            super::super::execution::record_state(expected).unwrap()
        );
        assert_eq!(
            std::fs::read(record.overlay.unwrap().upper.path().join("two")).unwrap(),
            b"4567"
        );
        if expected == pvisor_core::ExecutionState::Failed {
            let failure = bundle.execution.failure.unwrap();
            assert!(!failure.retryable);
            assert!(failure.message.contains("7 bytes (limit 6)"));
        }
    }

    #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
    #[rstest::rstest]
    #[case::empty(b"")]
    #[case::truncated(b"{")]
    fn unconfirmed_vm_workspace_never_seals_or_applies(#[case] bytes: &[u8]) -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("project");
        let storage = dir.path().join("stage");
        std::fs::create_dir(&target)?;
        let mut spec = SessionSpec::process("unconfirmed", "test", "true");
        let mut preparation = crate::PVisor::new()
            .resolve_session(spec.clone())?
            .preparation;
        preparation.guest_workspace_overlay = true;
        let id = pvisor_core::ExecutionId::new("unconfirmed-execution");
        let mut session = super::prepare_local_execution(
            &mut spec,
            &preparation,
            &storage,
            &id,
            None,
            super::LocalNetwork::None,
        )?;
        let mut record = crate::runtime::overlay::new_stage_record(
            "unconfirmed",
            target.clone(),
            storage.clone(),
        );
        record.auto_apply = true;
        session.execution_record.overlay = Some(record);
        let path = session.prepare_workspace_receipt(dir.path())?.unwrap();
        std::fs::write(&path, bytes)?;
        // Replacing the temporary path cannot override the pinned runner receipt.
        std::fs::remove_file(&path)?;
        std::fs::write(path, br#""Native""#)?;
        let mut teardown = session.teardown(true, false);
        assert!(
            teardown
                .error_message()
                .unwrap()
                .contains("workspace receipt")
        );
        let result = serde_json::from_value(serde_json::json!({
            "run_id":spec.session_id, "execution_id":id, "state":"completed",
            "started_at_unix_ms":teardown.execution_record().started_at_unix_ms,
            "finished_at_unix_ms":pvisor_core::unix_now_ms(), "exit_code":0
        }))?;
        let err = teardown.complete(&result).unwrap_err();
        assert_eq!(
            err.publication,
            pvisor_core::CompletionPublication::Rejected
        );
        assert!(!storage.join("completion.json").exists());
        assert!(!storage.join("preimages/sealed-v1").exists());
        assert!(std::fs::read_dir(target)?.next().is_none());
        Ok(())
    }

    #[test]
    fn hibernation_retains_partial_workspace_without_auto_apply_or_discard() {
        for discard in [false, true] {
            let temporary = tempfile::tempdir().unwrap();
            let target = temporary.path().join("target");
            let storage = temporary.path().join("storage");
            std::fs::create_dir(&target).unwrap();
            std::fs::write(target.join("value"), b"original").unwrap();
            let mut spec = pvisor_core::SessionSpec::process("hibernated", "agent", "true");
            let preparation = crate::PVisor::new()
                .resolve_session(spec.clone())
                .unwrap()
                .preparation;
            let execution = pvisor_core::ExecutionId::new("hibernated-execution");
            let mut session = super::prepare_local_execution(
                &mut spec,
                &preparation,
                &storage,
                &execution,
                None,
                super::LocalNetwork::None,
            )
            .unwrap();
            let config = pvisor_core::overlay::OverlayConfig {
                enabled: true,
                target: Some(target.display().to_string()),
                stage_dir: Some(storage.display().to_string()),
                ..Default::default()
            };
            let record = super::resolve_overlay_workspace(&config, &storage, "hibernated")
                .unwrap()
                .unwrap();
            let mut record = super::prepare_overlay_record_mountless(
                &record,
                std::slice::from_ref(&target),
                Default::default(),
                "hibernated",
                super::StageStart::Fresh,
                Default::default(),
                Default::default(),
            )
            .unwrap();
            std::fs::write(record.upper.path().join("value"), b"partial").unwrap();
            record.auto_apply = !discard;
            record.auto_discard = discard;
            session.execution_record.overlay = Some(record);
            let mut teardown = session.teardown(true, true);
            assert!(teardown.error_message().is_none());
            teardown
                .commit_state(pvisor_core::ExecutionState::Hibernated)
                .unwrap();
            assert_eq!(
                crate::ExecutionRecord::read(&storage).unwrap().state,
                crate::ExecutionRecordState::Unknown
            );
            let mut result: pvisor_core::ExecutionResult =
                serde_json::from_value(serde_json::json!({
                    "run_id":spec.session_id, "execution_id":execution, "state":"hibernated",
                    "started_at_unix_ms":teardown.execution_record().started_at_unix_ms,
                    "finished_at_unix_ms":pvisor_core::unix_now_ms(),
                    "value":{"request_id":"suspend", "checkpoint":{
                        "snapshot_id":"a".repeat(64), "store":temporary.path(),
                        "source_run_id":spec.session_id, "source_execution_id":execution,
                        "created_at_unix_ms":1, "ram_storage":"compressed"
                    }}
                }))
                .unwrap();
            teardown.persist(&mut result, false).unwrap();
            teardown.complete(&result).unwrap();
            let record = crate::ExecutionRecord::read(&storage).unwrap();
            assert_eq!(record.state, crate::ExecutionRecordState::Hibernated);
            assert_eq!(
                record.overlay.as_ref().unwrap().state,
                pvisor_core::overlay::OverlayState::Staged
            );
            assert_eq!(std::fs::read(target.join("value")).unwrap(), b"original");
            assert_eq!(
                std::fs::read(record.overlay.unwrap().upper.path().join("value")).unwrap(),
                b"partial"
            );
        }
    }

    #[test]
    fn finalization_retains_backing_on_unmount_or_startup_failure() {
        let temporary = tempfile::tempdir().unwrap();
        let target = temporary.path().join("target");
        let stage = temporary.path().join("stage");
        let config = pvisor_core::overlay::OverlayConfig {
            enabled: true,
            target: Some(target.display().to_string()),
            stage_dir: Some(stage.display().to_string()),
            ..Default::default()
        };
        let record = super::resolve_overlay_workspace(&config, temporary.path(), "run-1")
            .unwrap()
            .unwrap();
        let mut record = super::prepare_overlay_record_mountless(
            &record,
            std::slice::from_ref(&target),
            Default::default(),
            "test-run",
            super::StageStart::Fresh,
            Default::default(),
            Default::default(),
        )
        .unwrap();
        std::fs::write(record.upper.path().join("value"), b"staged").unwrap();
        record.auto_discard = true;
        super::finalize_overlay(&mut record, false, true, None).unwrap();
        assert!(record.upper.path().join("value").exists());
        record.auto_discard = false;
        record.auto_apply = true;
        super::finalize_overlay(&mut record, true, false, None).unwrap();
        assert!(!target.join("value").exists());
        assert!(record.upper.path().join("value").exists());
        record.auto_discard = true;
        super::finalize_overlay(&mut record, true, false, None).unwrap();
        assert!(!record.upper.path().exists());
    }

    #[test]
    fn auto_apply_keeps_candidates_when_the_target_is_replaced() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let target = root.join("target");
        let stage = root.join("stage");
        let original = root.join("original");
        std::fs::create_dir(&target).unwrap();
        let config = pvisor_core::overlay::OverlayConfig {
            enabled: true,
            target: Some(target.display().to_string()),
            stage_dir: Some(stage.display().to_string()),
            auto_apply: true,
            ..Default::default()
        };
        let spec = pvisor_core::SessionSpec::process("auto-apply", "test", "true");
        let mut preparation = crate::PVisor::new()
            .resolve_session(spec.clone())
            .unwrap()
            .preparation;
        preparation.guest_workspace_overlay = true;
        let prepared = super::open_overlay(
            &config,
            &root,
            &crate::OverlayHint::default(),
            &preparation,
            &spec,
        )
        .unwrap();
        let mut record = prepared.record.unwrap();
        {
            let core = pvisor_overlay_core::OverlayCore::open_existing_for_layout(
                pvisor_overlay_core::OverlayLayout::new(vec![target.clone()], target.clone())
                    .unwrap(),
                record.upper.upper_dir.clone(),
                Some(record.upper.work_dir.clone()),
                Vec::new(),
                Some(stage.join("preimages")),
            )
            .unwrap();
            use std::io::Write;
            core.create_file(std::path::Path::new("candidate"), 0o600, libc::O_WRONLY)
                .unwrap()
                .write_all(b"staged")
                .unwrap();
        }
        super::stage_overlay_record(&mut record).unwrap();
        std::fs::rename(&target, &original).unwrap();
        std::fs::create_dir(&target).unwrap();
        let scope = prepared.target_scope.as_ref();
        assert!(
            super::finalize_overlay(&mut record, true, true, scope)
                .unwrap_err()
                .to_string()
                .contains("project apply root identity changed")
        );
        assert!(!target.join("candidate").exists());
        assert!(!stage.join("apply-ledger.json").exists());
        assert_eq!(
            std::fs::read(record.upper.path().join("candidate")).unwrap(),
            b"staged"
        );
        std::fs::remove_dir(&target).unwrap();
        std::fs::rename(&original, &target).unwrap();
        super::finalize_overlay(&mut record, true, true, scope).unwrap();
        assert_eq!(std::fs::read(target.join("candidate")).unwrap(), b"staged");
    }

    use super::rewrite_vm_gateway_implant;
    use pvisor_core::SessionSpec;

    #[test]
    fn teardown_holds_the_lease_and_preparation_errors_commit_failure() {
        let temporary = tempfile::tempdir().unwrap();
        let mut spec = SessionSpec::process("owned-run", "agent", "true");
        let preparation = crate::PVisor::new()
            .resolve_session(spec.clone())
            .unwrap()
            .preparation;
        let execution_id = pvisor_core::ExecutionId::new("execution-owned");
        let session = super::prepare_local_execution(
            &mut spec,
            &preparation,
            temporary.path(),
            &execution_id,
            None,
            super::LocalNetwork::None,
        )
        .unwrap();
        let mut teardown = session.teardown(false, false);
        assert!(
            teardown
                .commit_state(pvisor_core::ExecutionState::Running)
                .is_err()
        );
        assert!(crate::runtime::is_live(temporary.path()).unwrap());
        teardown
            .commit_state(pvisor_core::ExecutionState::Failed)
            .unwrap();
        assert!(crate::runtime::is_live(temporary.path()).unwrap());
        drop(teardown);
        assert!(!crate::runtime::is_live(temporary.path()).unwrap());

        let failed_storage = temporary.path().join("failed");
        let session = super::prepare_local_execution(
            &mut spec,
            &preparation,
            &failed_storage,
            &execution_id,
            None,
            super::LocalNetwork::None,
        )
        .unwrap();
        assert!(
            session
                .finish_preparation(&execution_id, false, |_| {
                    anyhow::bail!("injected preparation failure")
                })
                .is_err()
        );
        let record = crate::ExecutionRecord::read(&failed_storage).unwrap();
        assert_eq!(record.state, crate::ExecutionRecordState::Failed);
        assert!(record.finished_at_unix_ms.is_some());
        assert_eq!(
            crate::ExecutionBundle::read(&failed_storage)
                .unwrap()
                .execution
                .state,
            pvisor_core::ExecutionState::Failed
        );
        assert!(!crate::runtime::is_live(&failed_storage).unwrap());
    }

    #[test]
    fn safe_overlay_cwd_uses_original_path_only_on_linux() {
        let mut spec = SessionSpec::process("run-1", "agent", "sh");
        let preparation = crate::PVisor::new()
            .resolve_session(spec.clone())
            .unwrap()
            .preparation;
        spec.metadata.insert(
            crate::executor::sandbox::REQUIRED_SANDBOX_KEY.into(),
            true.into(),
        );
        let config = pvisor_core::overlay::OverlayConfig {
            enabled: true,
            target: Some("/workspace".into()),
            stage_dir: Some("/stage".into()),
            ..Default::default()
        };
        let record = super::super::overlay::resolve_overlay_workspace(
            &config,
            std::path::Path::new("/runs"),
            "run-1",
        )
        .unwrap()
        .unwrap();
        let overlay = super::OverlayHint {
            merged_dir: Some(record.merged_dir.clone()),
            ..Default::default()
        };
        let expected = if cfg!(target_os = "linux") {
            &record.target
        } else {
            &record.merged_dir
        };
        assert_eq!(
            super::overlay_cwd(&spec, &preparation, &overlay, Some(&record)).as_ref(),
            Some(expected)
        );
    }

    #[test]
    fn absent_overlay_hint_preserves_configured_file_policy() {
        let mut config = pvisor_core::overlay::OverlayConfig {
            access_policy: pvisor_core::FileAccessPolicy::new(vec!["**/.ssh".into()], vec![])
                .unwrap(),
            ..Default::default()
        };
        super::apply_overlay_override(&mut config, &super::OverlayHint::default());
        assert_eq!(config.access_policy.deny(), ["**/.ssh"]);
        super::apply_overlay_override(
            &mut config,
            &super::OverlayHint {
                stage_dir: Some("/stage".into()),
                ..Default::default()
            },
        );
        assert!(config.access_policy.deny().is_empty());
    }

    #[cfg(feature = "gateway")]
    #[rstest::rstest]
    #[case::proxy(false, "explicit-proxy", "intercepted proxy")]
    #[case::vm(true, "vm-smoltcp", "VM")]
    fn gateway_network_markers_match_preview(
        #[case] vm_network: bool,
        #[case] driver: &str,
        #[case] traffic: &str,
    ) {
        use pvisor_core::{NetworkAccessRule, NetworkBandwidthLimit, NetworkDefaultAction};

        let runtime = crate::PVisor::new();
        let mut spec = SessionSpec::process("network-markers", "agent", "true");
        spec.capabilities.network = super::NetworkCapability::Policy {
            default_action: NetworkDefaultAction::Allow,
            allow: vec![],
            deny: vec![NetworkAccessRule {
                host: "blocked.example".into(),
                ports: vec![443],
                transports: vec![],
                allow_private_ips: false,
            }],
            limits: vec![NetworkBandwidthLimit {
                host: None,
                port: None,
                bytes_per_second: 4096,
            }],
        };
        let preview = runtime.plan_for(&spec);
        let mut resolved = runtime.resolve_session(spec).unwrap();
        let root = tempfile::tempdir().unwrap();
        let plan = super::gateway_implant(
            &resolved.spec,
            super::SessionImplantOpts {
                preparation: &resolved.preparation,
                listen: "127.0.0.1:19081",
                overlay: super::OverlayHint::default(),
                overlay_record: None,
                run_storage: root.path(),
                gateway_enabled: false,
                vm_network,
                local_gateway_token: None,
            },
        );
        super::apply_implant(&mut resolved.spec, &plan);
        let process = &resolved.spec.invocation;
        for key in [
            "PVISOR_NETWORK_POLICY",
            "PVISOR_NETWORK_RULES",
            "PVISOR_NETWORK_DENY",
            "PVISOR_NETWORK_LIMITS",
        ] {
            assert_eq!(process.env[key], preview.env[key], "{key}");
        }
        assert_eq!(plan.env["PVISOR_OVERLAYNET_DRIVER"], driver);
        assert!(plan.notes.contains(&format!(
            "network: policy (0 allow, 1 deny, 1 bandwidth limits, applied to {traffic} traffic)"
        )));
    }

    #[test]
    fn gateway_loopback_urls_and_embedded_arguments_are_rewritten() {
        let mut spec = SessionSpec::process("run-1", "agent", "codex");
        let process = &mut spec.invocation;
        process
            .env
            .insert("OPENAI_BASE_URL".into(), "http://127.0.0.1:19081/v1".into());
        process
            .args
            .push("openai_base_url=\"http://127.0.0.1:19081/v1\"".into());

        rewrite_vm_gateway_implant(&mut spec, "127.0.0.1:19081");

        let process = &spec.invocation;
        assert_eq!(
            process.env.get("OPENAI_BASE_URL").map(String::as_str),
            Some("http://192.0.2.1:19081/v1")
        );
        assert_eq!(
            process.args.last().map(String::as_str),
            Some("openai_base_url=\"http://192.0.2.1:19081/v1\"")
        );
        assert!(process.env["NO_PROXY"].contains("192.0.2.1"));
    }
}

#[cfg(test)]
mod peer_attachment_tests {
    use super::*;

    #[test]
    fn peer_attachment_publishes_real_identity_address_and_coverage() {
        let peers = crate::PeerNetworkSettings {
            network: format!(
                "peer-test-{}",
                &uuid::Uuid::new_v4().simple().to_string()[..12]
            ),
            address: "192.0.2.11".parse().unwrap(),
            gateway: pvisor_overlaynet::api::ROUTER_IPV4,
            aliases: vec![],
        };
        let mut spec = SessionSpec::process("peer-attachment", "test", "/bin/true");
        let attachment = start_vm_network(
            &mut spec,
            VmNetworkPrepareOpts {
                peers: Some(peers.clone()),
                network: Default::default(),
                controller: Arc::new(pvisor_core::PolicyControlController),
                execution_id: "execution-peer-attachment".into(),
            },
            None,
            InterceptionMetrics::default(),
            BandwidthRegistry::default(),
        )
        .unwrap();
        assert_eq!(spec.metadata["pvisor.network.guest_ipv4"], "192.0.2.11");
        assert_eq!(
            spec.metadata["pvisor.network.peers"]["network"],
            peers.network
        );
        assert!(vm_network_profile(&spec).peer_ipv4);
        let directory = peers.resolve().unwrap().directory;
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(directory.join("11/peer.json")).unwrap())
                .unwrap();
        assert_eq!(record["instance"], "execution-peer-attachment");
        attachment
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .shutdown()
            .unwrap();
        assert!(!directory.join("11/net.sock").exists());
        std::fs::remove_dir_all(directory).unwrap();

        // Untrusted input metadata cannot claim peer coverage on an isolated link.
        let attachment = start_vm_network(
            &mut spec,
            VmNetworkPrepareOpts {
                peers: None,
                network: Default::default(),
                controller: Arc::new(pvisor_core::PolicyControlController),
                execution_id: "execution-isolated".into(),
            },
            None,
            InterceptionMetrics::default(),
            BandwidthRegistry::default(),
        )
        .unwrap();
        assert!(!vm_network_profile(&spec).peer_ipv4);
        assert_eq!(spec.metadata["pvisor.network.guest_ipv4"], "192.0.2.2");
        attachment
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .shutdown()
            .unwrap();
    }
}
