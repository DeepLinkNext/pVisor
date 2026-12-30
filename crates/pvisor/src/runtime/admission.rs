//! Session admission and execution dispatch.
//!
//! Embedded callers configure a [`PVisor`] and invoke [`PVisor::start_session`]. CLI Session
//! execution enters directly through a per-Session owner.

#[cfg(test)]
use pvisor_journal::api::JournalStore;

#[cfg(feature = "gateway")]
use crate::GatewayDriverConfig;
#[cfg(feature = "gateway")]
use crate::TrajectoryEventSink;
use crate::config::{NetworkDriverConfig, PVisorConfig};
use crate::executor::Executor;
use crate::executor::process::ProcessExecutor;
use crate::runtime::event::{EventSink, ExecutionEventPublisher, NoopEventSink};
use crate::runtime::{
    ImplantPlan, OverlayHint, RuntimeCapabilities, RuntimeSupervisor, RuntimeSupervisorBuilder,
};

use pvisor_core::ControlController;
use pvisor_core::event::Event;
#[cfg(test)]
use pvisor_core::event::Receipt;
use pvisor_core::{
    CapabilityDimension, CapabilityEnforcementPlan, EnforcementPlanLevel, ExecutionId,
    ExecutionResult, ExecutorPlan, Invocation, IsolationKind, NetworkCapability, PolicyMode,
    RUNTIME_SCHEMA_VERSION, SessionSpec,
};
use std::sync::Arc;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

#[derive(Debug, thiserror::Error)]
pub enum PVisorError {
    #[error("invalid SessionSpec: {0}")]
    InvalidSpec(String),
    #[error("runtime prepare failed: {0}")]
    Prepare(#[source] anyhow::Error),
    #[error(
        "executor `{executor}` lacks enforced evidence for requested capability dimensions: {dimensions}"
    )]
    UnsupportedPolicy {
        executor: String,
        dimensions: String,
    },
    #[error("event sink rejected run creation: {0}")]
    EventSink(#[source] anyhow::Error),
    #[error("run task failed to join: {0}")]
    Join(#[from] tokio::task::JoinError),
}

/// Session-filtered post-commit events, including its embedded Gateway observations.
pub struct ExecutionEventStream {
    pub(crate) trace_id: String,
    pub(crate) receiver: broadcast::Receiver<Event>,
}
impl ExecutionEventStream {
    pub async fn recv(&mut self) -> Result<Event, broadcast::error::RecvError> {
        loop {
            let event = self.receiver.recv().await?;
            if event.trace_id == self.trace_id {
                return Ok(event);
            }
        }
    }
    pub fn try_recv(&mut self) -> Result<Event, broadcast::error::TryRecvError> {
        loop {
            let event = self.receiver.try_recv()?;
            if event.trace_id == self.trace_id {
                return Ok(event);
            }
        }
    }
}

/// Completion and retained-artifact handle for one Execution.
/// Select [`Self::execution`] for status, subscriptions, cancellation and controls.
pub struct ExecutionHandle {
    pub(crate) session_id: pvisor_core::SessionId,
    pub(crate) execution_id: ExecutionId,
    pub(crate) execution: super::execution::Execution,
    pub(crate) events: ExecutionEventPublisher,
    pub(crate) record: Option<crate::runtime::ExecutionRecord>,
    pub(crate) join: JoinHandle<ExecutionResult>,
    pub(crate) instance_control: Option<JoinHandle<()>>,
}

impl ExecutionHandle {
    /// Host Unix endpoint for this live VM execution; never forwarded to the
    /// guest. Non-VM and terminal executions return explicit errors.
    #[cfg(unix)]
    pub fn control_socket(&self) -> anyhow::Result<std::path::PathBuf> {
        super::instance_control::socket(self)
    }

    /// Execution owner for status, subscriptions, cancellation and live VM controls.
    pub fn execution(&self) -> &super::execution::Execution {
        &self.execution
    }

    pub fn session_id(&self) -> &pvisor_core::SessionId {
        &self.session_id
    }

    pub fn execution_id(&self) -> &ExecutionId {
        &self.execution_id
    }

    pub fn subscribe_events(&self) -> ExecutionEventStream {
        self.events.subscribe()
    }

    pub async fn wait(self) -> Result<ExecutionResult, PVisorError> {
        let result = self.join.await?;
        if let Some(server) = self.instance_control {
            server.await?;
        }
        Ok(result)
    }
}

/// Builder for a configured [`PVisor`].
#[derive(Clone)]
pub struct PVisorBuilder {
    runtime: RuntimeSupervisorBuilder,
    event_sink: Option<Arc<dyn EventSink>>,
    executor: Option<Arc<dyn Executor>>,
    control_socket: Option<std::path::PathBuf>,
    instance_control: bool,
    workspace_base: Option<Arc<super::owned_workspace::OwnedWorkspace>>,
    output_observer: Option<ExecutorOutputObserver>,
}

pub(crate) type ExecutorOutputObserver = Arc<dyn Fn(&crate::ExecutorOutput) + Send + Sync>;

impl Default for PVisorBuilder {
    fn default() -> Self {
        Self {
            runtime: RuntimeSupervisorBuilder::default(),
            event_sink: None,
            executor: None,
            control_socket: None,
            instance_control: true,
            workspace_base: None,
            output_observer: None,
        }
    }
}

impl std::fmt::Debug for PVisorBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PVisorBuilder")
            .field("runtime", &self.runtime)
            .field(
                "event_sink",
                &self.event_sink.as_ref().map(|_| "<EventSink>"),
            )
            .field("executor", &self.executor.as_ref().map(|_| "<Executor>"))
            .field("instance_control", &self.instance_control)
            .field("owned_workspace", &self.workspace_base.is_some())
            .field("output_observer", &self.output_observer.is_some())
            .finish()
    }
}

impl PVisorBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply the top-level pVisor configuration.
    pub fn config(mut self, config: PVisorConfig) -> Self {
        #[cfg(feature = "gateway")]
        if let Some(gateway) = config.gateway {
            self.runtime = self.runtime.gateway(gateway);
        }
        self.runtime = self.runtime.overlay(config.overlay);
        self.runtime = self.runtime.network(config.network);
        self
    }

    /// Enable pVisor's built-in Agent protocol Gateway driver.
    #[cfg(feature = "gateway")]
    pub fn gateway(mut self, gateway: GatewayDriverConfig) -> Self {
        self.runtime = self.runtime.gateway(gateway);
        self
    }

    /// Configure the Execution network policy and interception-driver selection.
    pub fn network(mut self, network: NetworkDriverConfig) -> Self {
        self.runtime = self.runtime.network(network);
        self
    }

    /// Inject the structured trajectory output port used by the Gateway driver.
    #[cfg(feature = "gateway")]
    pub fn trajectory_sink(mut self, sink: Arc<dyn TrajectoryEventSink>) -> Self {
        self.runtime = self.runtime.trajectory_sink(sink);
        self
    }

    pub fn overlay(mut self, mut overlay: OverlayHint) -> Self {
        if let Some(owner) = &self.workspace_base
            && overlay.lower_dirs.is_empty()
        {
            overlay.lower_dirs.push(owner.target.clone());
        }
        self.runtime = self.runtime.overlay(overlay);
        self
    }

    /// Bind a new workspace to a durably prepared immutable baseline.
    ///
    /// Consumes the workspace owner's lease, authenticates its workspace catalog
    /// and the supplied native executor's actual prepared-rootfs owner, and
    /// selects that exact executor. Both private stores must be independent of
    /// each other and the existing live directory `target`, which remains the
    /// apply destination. Ordinary/host-root/restored executors are unsupported.
    ///
    /// Configure durable storage and a fresh mountless stage with `storage` and
    /// `overlay`; an empty lower list defaults to `target`, while compose or a
    /// different lower is rejected at Session admission. Replacing/wrapping the bound
    /// executor later is rejected before stage writes. Clones and admitted
    /// Executions retain the owner through native teardown. No existing stage is
    /// restored, no CLI selector or VM cache switch is implied, and failed
    /// admission leaves the prepared generations intact. External store writes
    /// are unsupported. Use `on_executor_output` for observation without wrapping
    /// the native executor.
    pub fn with_workspace_base(
        mut self,
        base: crate::environment_snapshot::SnapshotBase,
        target: std::path::PathBuf,
        executor: Arc<crate::VmExecutor>,
    ) -> anyhow::Result<Self> {
        let owner = Arc::new(super::owned_workspace::OwnedWorkspace::new(
            base, target, executor,
        )?);
        self.runtime = self.runtime.workspace_target(&owner.target);
        self.executor = Some(owner.executor());
        self.workspace_base = Some(owner);
        Ok(self)
    }

    /// Observe the executor's immutable output before any driver teardown.
    ///
    /// The most recently registered observer runs synchronously once after an
    /// invoked executor returns, before stage sealing/teardown. It receives no
    /// mutable output or ExecutionContext authority. It must not block, panic or reenter
    /// runtime operations. Clones retain the callback. A task
    /// rejected before execution or cancelled before invocation does not call it.
    pub fn on_executor_output<F>(mut self, observer: F) -> Self
    where
        F: Fn(&crate::ExecutorOutput) + Send + Sync + 'static,
    {
        self.output_observer = Some(Arc::new(observer));
        self
    }

    /// Set durable Session storage independently of the optional Gateway.
    pub fn storage(mut self, storage: impl Into<std::path::PathBuf>) -> Self {
        self.runtime = self.runtime.storage(storage.into());
        self
    }

    pub fn control_controller(mut self, controller: Arc<dyn ControlController>) -> Self {
        self.runtime = self.runtime.control_controller(controller);
        self
    }

    pub fn event_sink(mut self, event_sink: Arc<dyn EventSink>) -> Self {
        self.event_sink = Some(event_sink);
        self
    }

    /// Override the VM host control endpoint. Its existing parent must be a
    /// private, same-effective-user, non-symlink directory with mode 0700.
    pub fn control_socket(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.control_socket = Some(path.into());
        self
    }

    /// Enable the host-only VM listener (default true). Supervisors providing
    /// their own endpoint can disable it without changing native control authority.
    /// A custom control_socket combined with false is rejected at run admission.
    pub fn instance_control(mut self, enabled: bool) -> Self {
        self.instance_control = enabled;
        self
    }

    /// Bind the single executor used by this runtime. Defaults to a local process.
    /// Managed launches must specify the same kind in their continuation config.
    /// Replacing an owned workspace's bound executor fails admission.
    pub fn executor(mut self, executor: Arc<dyn Executor>) -> Self {
        self.executor = Some(executor);
        self
    }

    pub fn build(self) -> PVisor {
        let (event_sink, runtime) = match self.event_sink {
            Some(sink) => (sink, self.runtime),
            None => {
                let sink = Arc::new(NoopEventSink::default());
                #[cfg(feature = "gateway")]
                let runtime = self.runtime.live_events(Arc::clone(&sink));
                #[cfg(not(feature = "gateway"))]
                let runtime = self.runtime;
                (sink as Arc<dyn EventSink>, runtime)
            }
        };
        #[cfg(feature = "gateway")]
        let runtime = match event_sink.journal() {
            Some(journal) => runtime.journal(journal),
            None => runtime,
        };
        PVisor {
            executor: self
                .executor
                .unwrap_or_else(|| Arc::new(ProcessExecutor::default())),
            event_sink,
            runtime: runtime.build(),
            control_socket: self.control_socket,
            instance_control: self.instance_control,
            workspace_base: self.workspace_base,
            output_observer: self.output_observer,
        }
    }
}

/// Portable Agent execution runtime.
///
/// Use [`Self::session`] for validation without starting drivers or
/// [`Self::start_session`] to start the admitted task immediately.
#[derive(Clone)]
pub struct PVisor {
    executor: Arc<dyn Executor>,
    event_sink: Arc<dyn EventSink>,
    runtime: RuntimeSupervisor,
    control_socket: Option<std::path::PathBuf>,
    instance_control: bool,
    workspace_base: Option<Arc<super::owned_workspace::OwnedWorkspace>>,
    output_observer: Option<ExecutorOutputObserver>,
}

/// Typed preparation inputs resolved before any runtime side effects.
/// Legacy caller metadata is decoded once at admission, never reinterpreted by drivers.
#[derive(Clone)]
pub(crate) struct ExecutionPreparation {
    pub live_control: Option<super::host_transport::LiveControlRecord>,
    pub vm_inputs: crate::VmExecutionInputs,
    pub executor: ExecutorPlan,
    pub operation: pvisor_core::operation::Operation,
    pub lineage: Option<crate::runtime::SessionLineage>,
    pub environment: crate::runtime::EnvironmentProjection,
    pub stage_size_bytes: Option<u64>,
    pub workspace: Option<std::path::PathBuf>,
    pub guest_workspace_overlay: bool,
    pub network: pvisor_core::NetworkConfig,
    pub workspace_base: Option<Arc<super::owned_workspace::OwnedWorkspace>>,
    pub output_observer: Option<ExecutorOutputObserver>,
    pub foreground_logs: bool,
}

impl ExecutionPreparation {
    pub(crate) fn new(
        spec: &SessionSpec,
        executor: ExecutorPlan,
        operation: pvisor_core::operation::Operation,
        guest_workspace_overlay: bool,
        network: pvisor_core::NetworkConfig,
    ) -> anyhow::Result<Self> {
        let lineage = spec
            .metadata
            .get("pvisor.lineage")
            .map(|value| serde_json::from_value(value.clone()))
            .transpose()?;
        let Invocation::Process(process) = &spec.invocation;
        let environment = crate::runtime::EnvironmentProjection {
            inherits_host: process.inherit_env,
            projected_keys: process.env.keys().cloned().collect(),
            runtime_injected_keys: Vec::new(),
        };
        let workspace = spec
            .metadata
            .get("pvisor.workspace")
            .map(|value| serde_json::from_value(value.clone()))
            .transpose()?;
        Ok(Self {
            vm_inputs: crate::VmExecutionInputs::from_spec(spec)?,
            executor,
            operation,
            lineage,
            environment,
            stage_size_bytes: None,
            workspace,
            guest_workspace_overlay,
            network,
            live_control: None,
            workspace_base: None,
            output_observer: None,
            foreground_logs: false,
        })
    }
}

pub(crate) struct AdmittedExecution {
    pub(crate) preparation: ExecutionPreparation,
    pub(crate) spec: SessionSpec,
    pub(crate) executor: Arc<dyn Executor>,
    pub(crate) vm_network_executor: bool,
    pub(crate) requested_operation: pvisor_core::operation::Operation,
    pub(crate) network_policy: pvisor_core::NetworkPolicy,
}

impl Default for PVisor {
    fn default() -> Self {
        Self::new()
    }
}

impl PVisor {
    /// Shared fact journal, when the configured sink provides durable storage.
    pub fn journal(&self) -> Option<crate::trace::Journal> {
        self.event_sink.journal()
    }
    pub fn new() -> Self {
        Self::builder().build()
    }

    pub fn builder() -> PVisorBuilder {
        PVisorBuilder::new()
    }

    pub fn capabilities(&self) -> RuntimeCapabilities {
        self.runtime.capabilities()
    }

    /// Dry-run implant plan (env / network markers) without starting capture.
    pub fn plan_for(&self, spec: &SessionSpec) -> ImplantPlan {
        self.runtime.plan_for(spec)
    }

    /// Resolve the same Operation used by execution, without starting
    /// an Execution or mounting filesystems.
    pub fn resolve_operation(
        &self,
        spec: SessionSpec,
    ) -> Result<pvisor_core::operation::Operation, PVisorError> {
        Ok(self.resolve_session(spec)?.preparation.operation)
    }

    pub(crate) fn resolve_session(
        &self,
        mut spec: SessionSpec,
    ) -> Result<AdmittedExecution, PVisorError> {
        validate_spec(&spec)?;
        if spec.metadata.contains_key("pvisor.vm.workspace_overlay") {
            return Err(PVisorError::InvalidSpec("workspace overlays are runtime-owned attachments; configure the runtime overlay instead".into()));
        }

        spec.metadata.remove("pvisor.executor");
        spec.metadata.remove("pvisor.operation");
        spec.metadata.remove("pvisor.environment");
        spec.metadata.remove("pvisor.stage");
        let requested_spec = spec.clone();
        let executor = Arc::clone(&self.executor);
        let mut descriptor = executor.descriptor();
        if let Some(owner) = &self.workspace_base {
            owner
                .check_executor(&executor)
                .map_err(PVisorError::Prepare)?;
            let storage = self.runtime.storage_path().ok_or_else(|| {
                PVisorError::InvalidSpec(
                    "owned workspace requires explicit durable Session storage".into(),
                )
            })?;
            owner
                .validate_overlay(self.runtime.overlay_hint(), storage)
                .map_err(PVisorError::Prepare)?;
            owner
                .check_paths(self.runtime.write_paths())
                .map_err(PVisorError::Prepare)?;
            if let Some(path) = &self.control_socket {
                owner
                    .check_paths([path.as_path()])
                    .map_err(PVisorError::Prepare)?;
            }
            spec.metadata.insert(
                "pvisor.workspace".into(),
                serde_json::to_value(&owner.target).map_err(|e| PVisorError::Prepare(e.into()))?,
            );
            spec.metadata.insert(
                "pvisor.vm.overlay_target".into(),
                serde_json::to_value(&owner.target).map_err(|e| PVisorError::Prepare(e.into()))?,
            );
            spec.metadata.insert(
                "pvisor.vm.guest_cwd".into(),
                serde_json::to_value(&owner.target).map_err(|e| PVisorError::Prepare(e.into()))?,
            );
            // Execution-restore metadata cannot override a fresh owned source.
            if spec
                .metadata
                .contains_key("pvisor.orchestration.execution_restore")
                || spec
                    .metadata
                    .keys()
                    .any(|key| key.starts_with("pvisor.vm.restore"))
            {
                return Err(PVisorError::InvalidSpec(
                    "owned workspace cannot use execution restore metadata".into(),
                ));
            }
        }
        if spec.runtime.profile == pvisor_core::ExecutionProfile::Safe {
            if spec
                .metadata
                .get("pvisor.filesystem.mode")
                .and_then(serde_json::Value::as_str)
                == Some("host")
            {
                return Err(PVisorError::InvalidSpec(
                    "safe profile requires filesystem confinement".into(),
                ));
            }
            spec.metadata.insert(
                crate::executor::sandbox::REQUIRED_SANDBOX_KEY.into(),
                true.into(),
            );
            spec.metadata.insert(
                crate::executor::sandbox::LANDLOCK_SANDBOX_KEY.into(),
                true.into(),
            );
        }
        let vm_executor = descriptor.kind == pvisor_core::ExecutorKind::VirtualMachine;
        if spec.runtime.cpu_qos.is_some()
            && !(cfg!(target_os = "linux") && vm_executor && executor.supports_cpu_qos())
        {
            return Err(PVisorError::InvalidSpec(
                "CPU QoS requires a Linux VM executor".into(),
            ));
        }
        let vm_network_executor = vm_executor && executor.supports_vm_network_attachment();
        if self.runtime.vm_network_is_requested()
            && descriptor.isolation == pvisor_core::IsolationKind::VirtualMachine
            && !vm_network_executor
        {
            return Err(PVisorError::InvalidSpec(format!(
                "executor `{}` reports virtual-machine isolation but does not support pVisor VM network attachments",
                descriptor.name
            )));
        }
        let has_file_policy = spec
            .policies
            .scopes()
            .iter()
            .any(|(_, layer)| layer.filesystem.is_some());
        let overlay = self.runtime.overlay_hint();
        if overlay.stage_size_bytes.is_some()
            && (overlay.stage_dir.is_none() || overlay.auto_apply || overlay.auto_discard)
        {
            return Err(PVisorError::InvalidSpec(
                "overlayfs.max_size requires a retained stage with manual apply/drop".into(),
            ));
        }
        if has_file_policy
            && overlay.lower_dirs.is_empty()
            && overlay.stage_dir.is_none()
            && overlay.upper_dir.is_none()
            && overlay.merged_dir.is_none()
        {
            return Err(PVisorError::InvalidSpec(
                "ExecutionContext file policy requires a configured OverlayFS view".into(),
            ));
        }
        if spec
            .policies
            .scopes()
            .iter()
            .any(|(_, layer)| layer.network.is_some())
            && !vm_executor
            && !self.runtime.proxy_network_is_configured()
        {
            return Err(PVisorError::InvalidSpec(
                "ExecutionContext network policy requires a configured network driver".into(),
            ));
        }
        let (network, capability) = self.runtime.effective_network(&spec);
        spec.capabilities.network = capability;
        let network_policy =
            pvisor_core::NetworkPolicy::compile(&network).map_err(PVisorError::Prepare)?;
        // Runtime preparation supplies this capability from the bound listener.
        spec.metadata
            .remove(crate::executor::sandbox::SANDBOX_PROXY_KEY);
        let capability_plan = effective_capability_plan(
            &descriptor,
            executor.capability_plan(&spec, self.runtime.proxy_network_is_configured()),
            &spec,
            self.runtime.proxy_network_is_configured(),
            vm_network_executor && self.runtime.vm_network_is_enforcing(),
        );
        if crate::executor::sandbox::sandbox_required(&spec) {
            for dimension in [
                CapabilityDimension::FilesystemRead,
                CapabilityDimension::FilesystemWrite,
                CapabilityDimension::Network,
            ] {
                let cooperative_linux_proxy = cfg!(target_os = "linux")
                    && dimension == CapabilityDimension::Network
                    && self.runtime.proxy_network_is_configured()
                    && !matches!(spec.capabilities.network, NetworkCapability::Deny);
                let cooperative_rootless_chroot = cfg!(target_os = "linux")
                    && descriptor.isolation == IsolationKind::RootlessProcess
                    && !crate::executor::sandbox::landlock_required(&spec)
                    && matches!(
                        dimension,
                        CapabilityDimension::FilesystemRead | CapabilityDimension::FilesystemWrite
                    );
                if !capability_plan.is_planned(dimension)
                    && !cooperative_linux_proxy
                    && !cooperative_rootless_chroot
                {
                    return Err(PVisorError::UnsupportedPolicy {
                        executor: descriptor.name,
                        dimensions: format!("required sandbox: {dimension}"),
                    });
                }
            }
        }
        if spec.runtime.policy_mode == PolicyMode::Enforce {
            let missing = capability_plan
                .missing_dimensions(&spec.capabilities, &spec.runtime.resource_limits);
            if !missing.is_empty() {
                return Err(PVisorError::UnsupportedPolicy {
                    executor: descriptor.name,
                    dimensions: missing
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                });
            }
        }
        let operation = crate::runtime::operation::compile(
            &spec,
            &descriptor,
            &capability_plan,
            self.runtime.overlay_hint(),
        )
        .map_err(PVisorError::Prepare)?;
        let mut requested_operation = crate::runtime::operation::compile(
            &requested_spec,
            &descriptor,
            &capability_plan,
            self.runtime.overlay_hint(),
        )
        .map_err(PVisorError::Prepare)?;
        requested_operation.placements.clear();
        // Plans stay typed; caller metadata cannot supply trusted runtime decisions.
        descriptor.capability_plan = capability_plan;
        let mut preparation = ExecutionPreparation::new(
            &spec,
            descriptor,
            operation,
            vm_executor && executor.supports_guest_workspace_overlay(),
            network,
        )
        .map_err(PVisorError::Prepare)?;
        preparation.workspace_base = self.workspace_base.clone();
        preparation.stage_size_bytes = overlay.stage_size_bytes;
        preparation.output_observer = self.output_observer.clone();
        Ok(AdmittedExecution {
            preparation,
            spec,
            executor,
            vm_network_executor,
            requested_operation,
            network_policy,
        })
    }

    /// Admit a task without binding control endpoints or starting a workload.
    /// Starting the returned Session consumes the prepared executor and policy once.
    pub fn session(
        &self,
        spec: SessionSpec,
    ) -> Result<crate::Session<crate::TaskLaunch<'_>>, PVisorError> {
        Ok(crate::Session::prepare_task(
            self,
            self.resolve_session(spec)?,
            (),
        ))
    }

    /// Start a Session whose caller owns completion and any external registration.
    pub async fn start_session(&self, spec: SessionSpec) -> Result<ExecutionHandle, PVisorError> {
        self.session(spec)?.start().await
    }

    pub(crate) fn continuation_drivers(&self, config: &mut crate::SessionConfig) {
        self.runtime.continuation_drivers(config);
    }

    pub(crate) fn storage_path(&self) -> Option<&std::path::Path> {
        self.runtime.storage_path()
    }
}
impl crate::Session<crate::TaskLaunch<'_>> {
    /// Start an admitted Session with caller-owned completion and no discovery entry.
    pub async fn start(self) -> Result<ExecutionHandle, PVisorError> {
        let (handle, _, ()) = self.dispatch_execution().await?;
        Ok(handle)
    }
}

impl<C> crate::Session<crate::TaskLaunch<'_, C>> {
    pub(super) async fn dispatch_execution(
        self,
    ) -> Result<(ExecutionHandle, pvisor_core::SessionLifecycle, C), PVisorError> {
        let (
            lifecycle,
            crate::TaskLaunch {
                visor,
                mut resolved,
                config,
            },
        ) = self.begin_execution()?;
        if !visor.instance_control && visor.control_socket.is_some() {
            return Err(PVisorError::InvalidSpec(
                "custom control socket conflicts with disabled instance control".into(),
            ));
        }
        #[cfg(unix)]
        resolved
            .spec
            .metadata
            .remove(super::instance_control::INSTANCE_CONTROL_DIRECTORY_METADATA);
        let execution_id = ExecutionId::new(format!("execution-{}", uuid::Uuid::new_v4()));
        // Bind and persist before starting any execution task.
        #[cfg(unix)]
        let control_server = if visor.instance_control {
            if visor.control_socket.is_some()
                && resolved.preparation.executor.kind != pvisor_core::ExecutorKind::VirtualMachine
            {
                return Err(PVisorError::InvalidSpec(
                    "control socket requires a VM executor".into(),
                ));
            }
            Some(
                super::instance_control::InstanceControlServer::bind(
                    visor.control_socket.as_deref(),
                    &lifecycle.id,
                    execution_id.as_str(),
                )
                .map_err(PVisorError::Prepare)?,
            )
        } else {
            None
        };
        #[cfg(unix)]
        if let Some(server) = &control_server {
            resolved.preparation.live_control =
                Some(server.record().map_err(PVisorError::Prepare)?);
            resolved.spec.metadata.insert(
                super::instance_control::INSTANCE_CONTROL_DIRECTORY_METADATA.into(),
                serde_json::to_value(server.directory())
                    .map_err(|error| PVisorError::Prepare(error.into()))?,
            );
        }
        let (mut handle, owner) = crate::ExecutionContext::start(
            &visor.runtime,
            Arc::clone(&visor.event_sink),
            resolved,
            execution_id,
        )
        .await?;
        #[cfg(unix)]
        if let Some(server) = control_server {
            handle.instance_control = Some(server.start(&handle, owner));
        }
        Ok((handle, lifecycle, config))
    }
}

fn effective_capability_plan(
    descriptor: &ExecutorPlan,
    mut plan: CapabilityEnforcementPlan,
    spec: &SessionSpec,
    proxy_network_configured: bool,
    vm_network_enforcing: bool,
) -> CapabilityEnforcementPlan {
    if matches!(
        descriptor.isolation,
        IsolationKind::RootlessProcess | IsolationKind::SandboxedProcess
    ) && spec
        .metadata
        .get("pvisor.filesystem.mode")
        .and_then(serde_json::Value::as_str)
        == Some("host")
    {
        plan.dimensions.remove(&CapabilityDimension::FilesystemRead);
        plan.dimensions
            .remove(&CapabilityDimension::FilesystemWrite);
    }
    if proxy_network_configured {
        plan.record(
            CapabilityDimension::Network,
            EnforcementPlanLevel::Cooperative,
            "explicit-proxy-environment",
        );
    }
    if vm_network_enforcing {
        plan.record(
            CapabilityDimension::Network,
            EnforcementPlanLevel::Planned,
            "vm-smoltcp-network-boundary",
        );
    }
    plan
}

pub(super) fn validate_spec(spec: &SessionSpec) -> Result<(), PVisorError> {
    if spec.schema_version != RUNTIME_SCHEMA_VERSION {
        return Err(PVisorError::InvalidSpec(format!(
            "unsupported schema_version {}; expected {}",
            spec.schema_version, RUNTIME_SCHEMA_VERSION
        )));
    }
    // Silently ignoring an old restriction could broaden the sandbox.
    for key in ["pvisor.sandbox.hidden_paths", "pvisor.sandbox.no_gpu"] {
        if spec.metadata.contains_key(key) {
            return Err(PVisorError::InvalidSpec(format!(
                "unsupported sandbox metadata `{key}`; review the requested isolation before launching"
            )));
        }
    }
    if spec.session_id.is_empty() {
        return Err(PVisorError::InvalidSpec("run_id must not be empty".into()));
    }
    let session_id = spec.session_id.as_str().trim();
    if session_id == "."
        || session_id == ".."
        || session_id.contains('/')
        || session_id.contains('\\')
    {
        return Err(PVisorError::InvalidSpec(
            "run_id must be one non-empty path-safe segment".into(),
        ));
    }
    if spec.agent.name.trim().is_empty() {
        return Err(PVisorError::InvalidSpec(
            "agent.name must not be empty".into(),
        ));
    }
    let pvisor_core::Invocation::Process(process) = &spec.invocation;
    if process.program.trim().is_empty() {
        return Err(PVisorError::InvalidSpec(
            "process program must not be empty".into(),
        ));
    }
    if process.stdin == pvisor_core::StdioMode::Capture {
        return Err(PVisorError::InvalidSpec(
            "captured stdin is not supported in pVisor v1".into(),
        ));
    }
    if spec.runtime.max_output_bytes == 0 {
        return Err(PVisorError::InvalidSpec(
            "runtime.max_output_bytes must be greater than zero".into(),
        ));
    }
    let limits = &spec.runtime.resource_limits;
    if [
        limits.memory_bytes,
        limits.processes,
        limits.cpu_time_ms,
        limits.open_files,
        limits.file_size_bytes,
    ]
    .into_iter()
    .flatten()
    .any(|value| value == 0)
    {
        return Err(PVisorError::InvalidSpec(
            "runtime resource limits must be greater than zero when configured".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EventSink, ExecutionContext, MemoryEventSink};
    use async_trait::async_trait;
    use pvisor_core::{
        ExecutionFailureKind, ExecutionState, ExecutorKind, Invocation, NetworkCapability,
        StdioMode,
    };
    use std::sync::Mutex;

    #[test]
    #[cfg(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    fn owned_workspace_fresh_preparation_uses_run_lease_and_retains_owner_through_teardown() {
        use crate::environment_snapshot::SnapshotStore;
        use pvisor_vm::api::RuntimeSupport;
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let root_source = temp.path().join("root-source");
        std::fs::create_dir(&target).unwrap();
        std::fs::create_dir(&root_source).unwrap();
        std::fs::write(target.join("file"), b"fixed baseline").unwrap();
        let store_path = temp.path().join("workspace-store");
        let store = SnapshotStore::new(&store_path).unwrap();
        let base = store.prepare_workspace(&target).unwrap();
        let reference = base.reference().clone();
        let baseline = base.root();
        let root_store = temp.path().join("rootfs-store");
        let root_base = SnapshotStore::new(&root_store)
            .unwrap()
            .prepare_rootfs(&root_source)
            .unwrap();
        let mut settings = crate::VmSettings {
            prepared_rootfs: Some(crate::PreparedRootfs {
                store: root_store,
                base: root_base.reference().clone(),
            }),
            ..Default::default()
        };
        if pvisor_vm::api::VmPlatform::embedded_kernel().is_none() {
            std::fs::write(
                temp.path()
                    .join(pvisor_vm::api::VmPlatform::firmware_name()),
                b"fixture firmware, never executed",
            )
            .unwrap();
            settings.library_dir = Some(temp.path().to_owned());
        }
        let vm = Arc::new(crate::VmExecutor::new(settings).unwrap());
        let stage = temp.path().join("stage");
        let runtime = PVisor::builder()
            .storage(&stage)
            .overlay(OverlayHint {
                stage_dir: Some(stage.clone()),
                ..Default::default()
            })
            .network(crate::NetworkDriverConfig {
                mode: crate::OverlayNetMode::Off,
                ..Default::default()
            })
            .with_workspace_base(base, target.clone(), vm.clone())
            .unwrap()
            .build();
        // Admission canonicalizes the target, including macOS's /var alias.
        let target = target.canonicalize().unwrap();
        let mut spec = SessionSpec::process("owned-workspace-stage", "sh", "/bin/true");
        spec.metadata
            .insert("pvisor.vm.overlay_target".into(), "/".into());
        spec.metadata
            .insert("pvisor.vm.guest_cwd".into(), "/wrong".into());
        let mut resolved = runtime.resolve_session(spec).unwrap();
        assert_eq!(
            resolved.spec.metadata["pvisor.vm.overlay_target"],
            serde_json::to_value(&target).unwrap()
        );
        assert_eq!(
            resolved.spec.metadata["pvisor.vm.guest_cwd"],
            serde_json::to_value(&target).unwrap()
        );
        let execution_id = ExecutionId::new("owned-stage-execution");
        let held = super::super::registry::StageLease::acquire_new(&stage).unwrap();
        let blocked = runtime.runtime.prepare(
            &mut resolved.spec,
            &resolved.preparation,
            &[],
            false,
            &execution_id,
        );
        assert!(blocked.is_err());
        assert!(!stage.join("upper").exists() && !stage.join("preimages").exists());
        drop(held);
        let session = runtime
            .runtime
            .prepare(
                &mut resolved.spec,
                &resolved.preparation,
                &[],
                false,
                &execution_id,
            )
            .unwrap()
            .unwrap();
        let record = session.record();
        let Invocation::Process(process) = &resolved.spec.invocation;
        assert_eq!(
            process.env["PVISOR_NETWORK_POLICY"],
            runtime.plan_for(&resolved.spec).env["PVISOR_NETWORK_POLICY"]
        );
        assert!(
            record
                .environment
                .runtime_injected_keys
                .iter()
                .any(|k| k == "PVISOR_NETWORK_POLICY")
        );
        assert_eq!(record.overlay.as_ref().unwrap().target, target);
        assert_eq!(
            record.overlay.as_ref().unwrap().baseline_lower.as_ref(),
            Some(&baseline)
        );
        assert_eq!(
            record.overlay_lowers.as_slice(),
            std::slice::from_ref(&baseline)
        );
        let attachments = session.attachments();
        let workspace = attachments.workspace_overlay.as_ref().unwrap();
        assert_eq!(
            workspace.lower_mutability(),
            &[pvisor_core::overlay::LayerMutability::Immutable]
        );
        assert_eq!(workspace.apply_target(), Some(target.as_path()));
        assert!(
            !resolved
                .spec
                .metadata
                .contains_key("pvisor.vm.workspace_overlay")
        );
        drop(attachments);
        assert!(stage.join("workspace-baseline.json").is_file());
        let workspace = stage.join("preimages");
        assert!(workspace.join("workspace-v1").is_file());
        assert!(!workspace.join("log-v2").exists());
        assert!(!workspace.join("entries").exists());
        let owner = resolved.preparation.workspace_base.as_ref().unwrap();
        owner
            .check_handoff(
                &[vm.settings().rootfs.clone().unwrap()],
                std::slice::from_ref(&baseline),
                Some(&baseline),
                Some(&target),
                &[pvisor_overlay_core::LayerMutability::Immutable],
            )
            .unwrap();
        assert!(
            owner
                .check_handoff(
                    std::slice::from_ref(&baseline),
                    std::slice::from_ref(&baseline),
                    Some(&baseline),
                    Some(&target),
                    &[pvisor_overlay_core::LayerMutability::Immutable]
                )
                .is_err()
        );
        drop(resolved);
        drop(runtime);
        // Fault injection proves Execution ownership independently of the builder
        // and durable pin. Production does not expose catalog removal.
        std::fs::remove_file(
            store_path
                .join("prepared-workspace")
                .join(&reference.id)
                .join("reference"),
        )
        .unwrap();
        store.collect_abandoned().unwrap();
        assert!(store.open_base(&reference).is_ok());
        let teardown = session.teardown(Some(0), true, false);
        assert!(
            teardown.error_message().is_none(),
            "{:?}",
            teardown.error_message()
        );
        pvisor_overlay_core::stage::require_sealed(&workspace).unwrap();
        assert!(!workspace.join("sealed-v1").exists());
        assert!(!workspace.join("baseline-v1").exists());
        store.collect_abandoned().unwrap();
        assert!(store.open_base(&reference).is_err());
    }

    struct PreparationExecutor(&'static str, ExecutorKind, bool);
    #[async_trait]
    impl Executor for PreparationExecutor {
        fn descriptor(&self) -> ExecutorPlan {
            let mut plan = ProcessExecutor::default().descriptor();
            plan.name = self.0.into();
            plan.kind = self.1;
            if self.1 == ExecutorKind::VirtualMachine {
                plan.isolation = IsolationKind::VirtualMachine;
            }
            plan
        }
        fn supports_guest_workspace_overlay(&self) -> bool {
            self.2
        }
        async fn execute(&self, _: &ExecutionContext) -> crate::ExecutorOutput {
            panic!("preparation tests must not execute workloads")
        }
    }

    #[test]
    fn guest_workspace_overlay_requires_vm_kind_and_opt_in_not_name() {
        for (name, kind, opt_in, expected) in [
            ("renamed-vm", ExecutorKind::VirtualMachine, true, true),
            ("libkrun-process", ExecutorKind::Process, false, false),
            ("libkrun-process", ExecutorKind::Process, true, false),
            ("libkrun-vm", ExecutorKind::VirtualMachine, false, false),
        ] {
            let runtime = PVisor::builder()
                .network(NetworkDriverConfig::new(
                    crate::config::OverlayNetMode::Off,
                    Default::default(),
                ))
                .executor(Arc::new(PreparationExecutor(name, kind, opt_in)))
                .build();
            let resolved = runtime
                .resolve_session(SessionSpec::process("overlay-preparation", "agent", "true"))
                .unwrap();
            assert_eq!(
                resolved.preparation.guest_workspace_overlay, expected,
                "{name}"
            );
        }
    }

    #[test]
    fn prepared_network_preserves_configured_ambient_and_session_deny() {
        use pvisor_core::{
            NetworkAccessRequest, NetworkAccessRule, NetworkDefaultAction, NetworkPolicy,
            NetworkPolicyLayer, NetworkTransport,
        };
        let runtime = PVisor::builder()
            .network(NetworkDriverConfig::new(
                crate::config::OverlayNetMode::Proxy,
                pvisor_core::NetworkConfig {
                    capability: Some(NetworkCapability::Ambient),
                    ..Default::default()
                },
            ))
            .build();
        let mut spec = SessionSpec::process("network-preparation", "agent", "true");
        spec.capabilities.network = NetworkCapability::Deny;
        assert_eq!(
            runtime.plan_for(&spec).env["PVISOR_NETWORK_POLICY"],
            "ambient"
        );
        spec.policies.session.network = Some(NetworkPolicyLayer {
            default_action: Some(NetworkDefaultAction::Allow),
            deny: vec![NetworkAccessRule {
                host: "blocked.example".into(),
                ports: vec![],
                transports: vec![],
                allow_private_ips: false,
            }],
            ..Default::default()
        });
        let expected = spec.policies.network(NetworkCapability::Ambient);
        assert_eq!(
            runtime.plan_for(&spec).env["PVISOR_NETWORK_POLICY"],
            "scoped"
        );
        let resolved = runtime.resolve_session(spec).unwrap();
        assert_eq!(resolved.spec.capabilities.network, expected);
        assert_eq!(
            resolved.preparation.network.capability.as_ref(),
            Some(&expected)
        );
        let driver_config = resolved.preparation.network.clone();
        let driver_policy = NetworkPolicy::compile(&driver_config).unwrap();
        for policy in [&resolved.network_policy, &driver_policy] {
            for (host, allowed) in [("blocked.example", false), ("allowed.example", true)] {
                let request = NetworkAccessRequest {
                    session_id: None,
                    execution_id: None,
                    host: host.into(),
                    port: Some(443),
                    transport: NetworkTransport::TcpTunnel,
                    resolved_ip: None,
                };
                assert_eq!(policy.preflight(&request).is_ok(), allowed, "{host}");
            }
        }
    }

    #[test]
    fn preparation_rejects_malformed_provenance_and_ignores_metadata_plans() {
        for key in ["pvisor.lineage", "pvisor.workspace"] {
            let mut spec = SessionSpec::process("admission", "agent", "true");
            spec.metadata.insert(key.into(), serde_json::json!(42));
            assert!(PVisor::new().resolve_session(spec).is_err(), "{key}");
        }
        let mut spec = SessionSpec::process("admission", "agent", "true");
        spec.metadata.insert(
            "pvisor.executor".into(),
            serde_json::json!({"name": "libkrun-forged"}),
        );
        spec.metadata
            .insert("pvisor.operation".into(), serde_json::Value::Null);
        spec.metadata.insert("pvisor.environment".into(), serde_json::json!({
            "inherits_host": true, "projected_keys": ["STALE"], "runtime_injected_keys": ["FAKE"]
        }));
        spec.metadata
            .insert("pvisor.stage".into(), serde_json::json!("/stale"));
        let Invocation::Process(process) = &mut spec.invocation;
        process.inherit_env = false;
        process.env.insert("ADDED".into(), "value".into());
        let resolved = PVisor::new().resolve_session(spec).unwrap();
        assert!(!resolved.spec.metadata.contains_key("pvisor.environment"));
        assert!(!resolved.spec.metadata.contains_key("pvisor.stage"));
        let environment = &resolved.preparation.environment;
        assert!(!environment.inherits_host);
        assert_eq!(environment.projected_keys, ["ADDED"]);
        assert!(environment.runtime_injected_keys.is_empty());
        assert!(!resolved.preparation.guest_workspace_overlay);
        assert!(!resolved.spec.metadata.contains_key("pvisor.executor"));
        assert!(!resolved.spec.metadata.contains_key("pvisor.operation"));
        assert_eq!(
            resolved.preparation.operation.session_id,
            resolved.spec.session_id.as_str()
        );
        assert_eq!(
            resolved.preparation.executor.name,
            resolved.executor.descriptor().name
        );
    }

    #[tokio::test]
    async fn cancellation_finishes_the_execution() {
        let runtime = PVisor::builder().build();
        let mut spec = SessionSpec::process("cancellation", "agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec!["-c".into(), "sleep 30".into()];
        let handle = runtime.start_session(spec).await.unwrap();
        assert!(handle.execution().pause().await.is_err());
        assert!(handle.execution().resume().await.is_err());
        assert!(handle.execution().offload(None).await.is_err());
        assert!(!handle.execution().cancellation().is_cancelled());
        handle.execution().cancel();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), handle.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.state, ExecutionState::Cancelled);
    }

    #[rstest::rstest]
    #[case::storage(false, None)]
    #[case::standalone_proxy(true, None)]
    #[case::explicit_value(true, Some("caller"))]
    fn prepared_network_defaults_and_injected_keys(
        #[case] proxy: bool,
        #[case] explicit: Option<&str>,
    ) {
        let storage = tempfile::tempdir().unwrap();
        let mut builder = PVisor::builder().storage(storage.path());
        if proxy {
            builder = builder.network(NetworkDriverConfig::new(
                crate::OverlayNetMode::Proxy,
                pvisor_core::NetworkConfig {
                    mode: pvisor_core::network::NetworkMode::NoNetwork,
                    ..Default::default()
                },
            ));
        }
        let runtime = builder.build();
        let mut spec = SessionSpec::process("prepared-markers", "agent", "/bin/true");
        let key = "PVISOR_NETWORK_POLICY";
        if let Some(value) = explicit {
            let Invocation::Process(process) = &mut spec.invocation;
            process.env.insert(key.into(), value.into());
        }
        let preview = runtime.plan_for(&spec);
        let mut resolved = runtime.resolve_session(spec).unwrap();
        let session = runtime
            .runtime
            .prepare(
                &mut resolved.spec,
                &resolved.preparation,
                &[],
                false,
                &ExecutionId::new("markers"),
            )
            .unwrap()
            .unwrap();
        let Invocation::Process(process) = &resolved.spec.invocation;
        assert_eq!(preview.env[key], if proxy { "deny" } else { "ambient" });
        assert_eq!(process.env[key], explicit.unwrap_or(&preview.env[key]));
        assert_eq!(process.env.contains_key("HTTP_PROXY"), proxy);
        let env = session.record().environment;
        let injected = |name: &str| env.runtime_injected_keys.iter().any(|k| k == name);
        assert!(injected("PVISOR_STORAGE"));
        assert_eq!(injected(key), explicit.is_none());
        assert_eq!(injected("HTTP_PROXY"), proxy);
        assert_eq!(
            env.projected_keys.iter().any(|k| k == key),
            explicit.is_some()
        );
        assert!(
            session
                .teardown(None, false, false)
                .error_message()
                .is_none()
        );
    }

    #[tokio::test]
    async fn plain_proxy_execution_commits_results_and_releases_resources() {
        let storage = tempfile::tempdir().unwrap();
        let sink = Arc::new(MemoryEventSink::default());
        let runtime = PVisor::builder()
            .event_sink(sink.clone())
            .storage(storage.path())
            .network(NetworkDriverConfig::new(
                crate::OverlayNetMode::Proxy,
                pvisor_core::network::NetworkConfig {
                    mode: pvisor_core::network::NetworkMode::NoNetwork,
                    ..Default::default()
                },
            ))
            .build();
        let mut spec = SessionSpec::process("proxy-execution", "agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.inherit_env = false;
        process.args = vec![
            "-c".into(),
            r#"test -n "$HTTP_PROXY" && test "$PVISOR_NETWORK_POLICY" = deny &&
               test "$PVISOR_OVERLAYNET_DRIVER" = explicit-proxy &&
               test "$PVISOR_OVERLAYNET_STRENGTH" = cooperative"#
                .into(),
        ];
        process
            .env
            .insert("PRIVATE_KEY".into(), "operation-secret-value".into());
        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Completed, "{result:?}");
        assert_eq!(
            crate::ExecutionBundle::read(storage.path())
                .unwrap()
                .execution
                .state,
            ExecutionState::Completed
        );
        let events = sink.events();
        let phases = events
            .iter()
            .filter(|event| event.operation.is_some())
            .collect::<Vec<_>>();
        assert_eq!(
            phases.iter().map(|event| event.name()).collect::<Vec<_>>(),
            [
                "requested",
                "rewritten",
                "placed",
                "dispatched",
                "completed"
            ]
        );
        let pvisor_core::event::Fact::Requested {
            operation: requested,
        } = &phases[0].data
        else {
            panic!("requested");
        };
        let pvisor_core::event::Fact::Rewritten { before, after } = &phases[1].data else {
            panic!("rewritten");
        };
        assert_eq!(requested, before);
        assert_eq!(
            requested
                .rules
                .iter()
                .find(|rule| rule.id == "net.aggregate")
                .unwrap()
                .action,
            "ambient"
        );
        assert_eq!(
            after
                .rules
                .iter()
                .find(|rule| rule.id == "net.aggregate")
                .unwrap()
                .action,
            "deny"
        );
        assert!(
            !serde_json::to_string(&events)
                .unwrap()
                .contains("operation-secret-value")
        );
        for pair in events.windows(2) {
            assert_eq!(pair[1].caused_by, [pair[0].id.clone()]);
        }
        let record = crate::ExecutionRecord::read(storage.path()).unwrap();
        assert!(record.network_interception_metrics.is_some());
        assert!(!storage.path().join("control.sock").exists());
        let _lease = crate::runtime::registry::StageLease::acquire(storage.path()).unwrap();
    }

    #[test]
    fn isolation_labels_cannot_promote_uninstalled_network_controls() {
        let mut spec = SessionSpec::process("deny", "agent", "/bin/true");
        spec.capabilities.network = NetworkCapability::Deny;
        spec.metadata.insert(
            crate::executor::sandbox::REQUIRED_SANDBOX_KEY.into(),
            true.into(),
        );
        for isolation in [
            IsolationKind::SandboxedProcess,
            IsolationKind::RootlessProcess,
        ] {
            let descriptor = ExecutorPlan {
                name: "external-filesystem-only".into(),
                kind: ExecutorKind::Process,
                isolation,
                capability_plan: Default::default(),
                supports_checkpoint: false,
                supports_migration: false,
            };
            for proxy in [false, true] {
                let plan =
                    effective_capability_plan(&descriptor, Default::default(), &spec, proxy, false);
                assert!(!plan.is_planned(CapabilityDimension::Network));
                assert!(!plan.is_planned(CapabilityDimension::FilesystemRead));
            }
        }
    }

    #[test]
    fn host_filesystem_mode_only_removes_local_process_filesystem_evidence() {
        let mut process = ExecutorPlan {
            name: "local-rootless-v1".into(),
            kind: ExecutorKind::Process,
            isolation: IsolationKind::RootlessProcess,
            capability_plan: CapabilityEnforcementPlan::default()
                .planned(CapabilityDimension::FilesystemRead, "test-read")
                .planned(CapabilityDimension::FilesystemWrite, "test-write"),
            supports_checkpoint: false,
            supports_migration: false,
        };
        let mut process_spec = SessionSpec::process("host-fs", "agent", "/bin/true");
        process_spec.metadata.insert(
            "pvisor.filesystem.mode".into(),
            serde_json::Value::String("host".into()),
        );
        let process_evidence = effective_capability_plan(
            &process,
            process.capability_plan.clone(),
            &process_spec,
            false,
            false,
        );
        assert!(!process_evidence.is_planned(CapabilityDimension::FilesystemRead));
        assert!(!process_evidence.is_planned(CapabilityDimension::FilesystemWrite));

        process.isolation = IsolationKind::VirtualMachine;
        process.kind = ExecutorKind::VirtualMachine;
        let vm_evidence = effective_capability_plan(
            &process,
            process.capability_plan.clone(),
            &process_spec,
            false,
            false,
        );
        assert!(vm_evidence.is_planned(CapabilityDimension::FilesystemRead));
        assert!(vm_evidence.is_planned(CapabilityDimension::FilesystemWrite));
    }

    #[derive(Default)]
    struct RejectCompletedSink {
        kinds: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl EventSink for RejectCompletedSink {
        async fn append(&self, event: &Event) -> anyhow::Result<Receipt> {
            if event.name() == "execution.completed" {
                anyhow::bail!("simulated terminal commit failure");
            }
            self.kinds.lock().unwrap().push(event.name().to_string());
            Ok(JournalStore::append(
                &crate::trace::Journal::memory(),
                event.clone(),
            )?)
        }

        fn classify_append_error(&self, _error: &anyhow::Error) -> crate::EventAppendErrorKind {
            crate::EventAppendErrorKind::Rejected
        }
    }

    #[derive(Default)]
    struct CommitThenLoseAcknowledgementSink {
        kinds: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl EventSink for CommitThenLoseAcknowledgementSink {
        async fn append(&self, event: &Event) -> anyhow::Result<Receipt> {
            self.kinds.lock().unwrap().push(event.name().to_string());
            if event.name() == "execution.completed" {
                anyhow::bail!("simulated acknowledgement loss after commit");
            }
            Ok(JournalStore::append(
                &crate::trace::Journal::memory(),
                event.clone(),
            )?)
        }
    }

    struct RejectAllTerminalEventsSink;

    #[async_trait]
    impl EventSink for RejectAllTerminalEventsSink {
        async fn append(&self, event: &Event) -> anyhow::Result<Receipt> {
            if matches!(
                event.name(),
                "execution.completed" | "execution.cancelled" | "execution.failed"
            ) {
                anyhow::bail!("simulated terminal rejection");
            }
            Ok(JournalStore::append(
                &crate::trace::Journal::memory(),
                event.clone(),
            )?)
        }

        fn classify_append_error(&self, _error: &anyhow::Error) -> crate::EventAppendErrorKind {
            crate::EventAppendErrorKind::Rejected
        }
    }

    struct RejectCompletionFact(std::path::PathBuf);
    #[async_trait]
    impl EventSink for RejectCompletionFact {
        async fn append(&self, event: &Event) -> anyhow::Result<Receipt> {
            if matches!(event.name(), "completed" | "execution.completed") {
                // Both completion notifications must already have a readable,
                // receipt-validated Bundle, even when the fact sink rejects.
                let bundle = crate::ExecutionBundle::read(&self.0)?;
                anyhow::ensure!(bundle.execution.state == ExecutionState::Completed);
                anyhow::ensure!(
                    !bundle
                        .execution
                        .warnings
                        .iter()
                        .any(|warning| warning.contains("execution completion audit gap")),
                    "post-commit audit failure rewrote the immutable Bundle"
                );
            }
            if event.name() == "completed" {
                anyhow::bail!("completion audit unavailable");
            }
            Ok(JournalStore::append(
                &crate::trace::Journal::memory(),
                event.clone(),
            )?)
        }
    }

    #[tokio::test]
    async fn completion_receipt_precedes_both_notifications_and_fact_failure_preserves_bundle() {
        let storage = tempfile::tempdir().unwrap();
        let runtime = PVisor::builder()
            .storage(storage.path())
            .event_sink(Arc::new(RejectCompletionFact(storage.path().to_path_buf())))
            .build();
        let mut spec = SessionSpec::process("audit-gap", "agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec!["-c".into(), "exit 0".into()];
        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Completed);
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("execution completion audit gap"))
        );
        let bundle = crate::ExecutionBundle::read(storage.path()).unwrap();
        assert_eq!(bundle.execution.state, result.state);
        assert!(
            !bundle
                .execution
                .warnings
                .iter()
                .any(|warning| warning.contains("execution completion audit gap"))
        );
        let receipt: serde_json::Value =
            serde_json::from_slice(&std::fs::read(storage.path().join("completion.json")).unwrap())
                .unwrap();
        assert_eq!(receipt["result"]["state"], "completed");
        assert_eq!(
            receipt["result"]["warnings"],
            serde_json::json!(bundle.execution.warnings)
        );
    }

    struct FailCommittedTerminal {
        stage: std::path::PathBuf,
        kind: crate::EventAppendErrorKind,
        executions: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl EventSink for FailCommittedTerminal {
        async fn append(&self, event: &Event) -> anyhow::Result<Receipt> {
            if matches!(
                event.name(),
                "completed" | "execution.completed" | "execution.failed"
            ) {
                assert_eq!(
                    crate::ExecutionBundle::read(&self.stage)?.execution.state,
                    ExecutionState::Completed
                );
                self.executions
                    .lock()
                    .unwrap()
                    .push(event.name().to_owned());
                if event.name() == "execution.completed" {
                    anyhow::bail!("simulated terminal publication failure");
                }
            }
            Ok(JournalStore::append(
                &crate::trace::Journal::memory(),
                event.clone(),
            )?)
        }
        fn classify_append_error(&self, _: &anyhow::Error) -> crate::EventAppendErrorKind {
            self.kind
        }
    }

    #[tokio::test]
    async fn committed_completion_survives_rejected_or_unknown_terminal_append() {
        for kind in [
            crate::EventAppendErrorKind::Rejected,
            crate::EventAppendErrorKind::Unknown,
        ] {
            let storage = tempfile::tempdir().unwrap();
            let sink = Arc::new(FailCommittedTerminal {
                stage: storage.path().to_path_buf(),
                kind,
                executions: Mutex::new(Vec::new()),
            });
            let runtime = PVisor::builder()
                .storage(storage.path())
                .event_sink(sink.clone())
                .build();
            let result = runtime
                .start_session(SessionSpec::process(
                    "committed-terminal",
                    "agent",
                    "/usr/bin/true",
                ))
                .await
                .unwrap()
                .wait()
                .await
                .unwrap();
            assert_eq!(result.state, ExecutionState::Completed);
            assert!(result.failure.is_none());
            assert!(
                result
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("terminal event audit gap"))
            );
            assert_eq!(
                sink.executions.lock().unwrap().as_slice(),
                ["completed", "execution.completed"]
            );
            assert_eq!(
                crate::ExecutionRecord::read(storage.path()).unwrap().state,
                crate::ExecutionRecordState::Completed
            );
            let bundle = crate::ExecutionBundle::read(storage.path()).unwrap();
            assert_eq!(bundle.execution.state, ExecutionState::Completed);
            assert!(
                !bundle
                    .execution
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("terminal event audit gap"))
            );
        }
    }

    #[tokio::test]
    async fn completion_publication_fault_preserves_workload_and_recovery() {
        use pvisor_core::{CompletionPhase, CompletionPublication};
        for filename in ["run.json", "completion.json"] {
            for (published, code) in [false, true]
                .into_iter()
                .flat_map(|published| [0, 7].map(|code| (published, code)))
            {
                let expected = if code == 0 {
                    ExecutionState::Completed
                } else {
                    ExecutionState::Failed
                };
                let expected_record = if code == 0 {
                    crate::ExecutionRecordState::Completed
                } else {
                    crate::ExecutionRecordState::Failed
                };
                let storage = tempfile::tempdir().unwrap();
                let effect = storage.path().join("effect-count");
                let fault = crate::util::publication_fault::Guard::install(
                    storage.path().join(filename),
                    published,
                );
                let sink = Arc::new(MemoryEventSink::default());
                let runtime = PVisor::builder()
                    .storage(storage.path())
                    .event_sink(sink.clone())
                    .build();
                let mut spec =
                    SessionSpec::process("completion-publication-fault", "test", "/bin/sh");
                let Invocation::Process(process) = &mut spec.invocation;
                process.args = vec![
                    "-c".into(),
                    format!("printf x >> \"$1\"; exit {code}"),
                    "sh".into(),
                    effect.to_string_lossy().into_owned(),
                ];
                let result = runtime
                    .start_session(spec)
                    .await
                    .unwrap()
                    .wait()
                    .await
                    .unwrap();
                assert_eq!(fault.hits(), 1);
                drop(fault);
                assert_eq!(
                    result.state, expected,
                    "{filename}, published={published}: {result:?}"
                );
                assert!(
                    !sink.events().iter().any(|event| matches!(
                        event.name(),
                        "completed" | "execution.completed" | "execution.failed"
                    )),
                    "unconfirmed persistence must suppress completion notifications"
                );
                assert_eq!(result.exit_code, Some(code));
                assert_eq!(result.failure.is_none(), code == 0);
                if let Some(failure) = &result.failure {
                    assert_eq!(failure.kind, ExecutionFailureKind::ProcessExit);
                    assert!(!failure.retryable);
                }
                let error = result
                    .completion_error
                    .as_ref()
                    .expect("typed persistence failure");
                assert_eq!(
                    error.phase,
                    if filename == "run.json" {
                        CompletionPhase::ExecutionProjection
                    } else {
                        CompletionPhase::Receipt
                    }
                );
                assert_eq!(
                    error.publication,
                    if published {
                        CompletionPublication::Unknown
                    } else {
                        CompletionPublication::Rejected
                    }
                );
                assert_eq!(std::fs::read(&effect).unwrap(), b"x");
                let receipt = storage.path().join("completion.json");
                let visible = filename == "completion.json" && published;
                assert_eq!(receipt.exists(), visible);
                let before = visible.then(|| std::fs::read(&receipt).unwrap());
                if let Some(bytes) = &before {
                    let stored: serde_json::Value = serde_json::from_slice(bytes).unwrap();
                    let observed = serde_json::to_value(&result).unwrap();
                    for key in [
                        "state",
                        "exit_code",
                        "failure",
                        "started_at_unix_ms",
                        "finished_at_unix_ms",
                        "executor_observations",
                        "output",
                    ] {
                        assert_eq!(stored["result"][key], observed[key], "{key}");
                    }
                }
                let bundle_path = crate::ExecutionBundle::path(storage.path());
                let bundle = std::fs::read(&bundle_path).unwrap();
                let mut record = crate::ExecutionRecord::read(storage.path()).unwrap();
                assert_eq!(
                    record.state,
                    if visible {
                        expected_record
                    } else {
                        crate::ExecutionRecordState::Unknown
                    }
                );
                let _lease = crate::runtime::registry::StageLease::acquire(storage.path()).unwrap();
                for _ in 0..2 {
                    crate::runtime::completion::reconcile(&mut record).unwrap();
                    assert_eq!(
                        record.state,
                        if visible {
                            expected_record
                        } else {
                            crate::ExecutionRecordState::Unknown
                        }
                    );
                }
                assert_eq!(std::fs::read(&bundle_path).unwrap(), bundle);
                if let Some(before) = before {
                    assert_eq!(std::fs::read(&receipt).unwrap(), before);
                }
                assert_eq!(std::fs::read(&effect).unwrap(), b"x");
            }
        }
    }

    struct RejectCreatedSink;

    #[async_trait]
    impl EventSink for RejectCreatedSink {
        async fn append(&self, event: &Event) -> anyhow::Result<Receipt> {
            if event.name() == "execution.created" {
                anyhow::bail!("simulated creation rejection");
            }
            Ok(JournalStore::append(
                &crate::trace::Journal::memory(),
                event.clone(),
            )?)
        }

        fn classify_append_error(&self, _error: &anyhow::Error) -> crate::EventAppendErrorKind {
            crate::EventAppendErrorKind::Rejected
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejected_creation_finalizes_prepared_run_storage() {
        let temporary = tempfile::tempdir().unwrap();
        let storage = temporary.path().join("storage");
        let runtime = PVisor::builder()
            .storage(&storage)
            .event_sink(Arc::new(RejectCreatedSink))
            .build();
        let spec = SessionSpec::process("run-created-rejected", "test-agent", "/bin/true");

        let error = match runtime.start_session(spec).await {
            Ok(_) => panic!("run creation unexpectedly succeeded"),
            Err(error) => error,
        };
        assert!(matches!(error, PVisorError::EventSink(_)));

        let record = crate::runtime::ExecutionRecord::read(&storage).unwrap();
        assert_eq!(record.state, crate::ExecutionRecordState::Failed);
        assert!(record.finished_at_unix_ms.is_some());
        let bundle = crate::ExecutionBundle::read(&storage).unwrap();
        assert_eq!(bundle.execution.state, ExecutionState::Failed);
        assert_eq!(
            bundle
                .execution
                .failure
                .as_ref()
                .map(|failure| failure.kind),
            Some(ExecutionFailureKind::Infrastructure)
        );
        assert!(
            bundle
                .execution
                .failure
                .as_ref()
                .unwrap()
                .message
                .contains("event sink rejected run creation")
        );
        assert!(!storage.join("control.sock").exists());
        let _lease = crate::runtime::registry::StageLease::acquire(&storage).unwrap();
    }

    struct InconsistentExecutor;
    #[async_trait]
    impl Executor for InconsistentExecutor {
        fn descriptor(&self) -> ExecutorPlan {
            ProcessExecutor::default().descriptor()
        }
        async fn execute(&self, context: &ExecutionContext) -> crate::ExecutorOutput {
            let mut output = ProcessExecutor::default().execute(context).await;
            // Backends cannot publish a terminal state or declare a nonzero exit successful.
            assert!(!context.execution().status().state.is_terminal());
            output.state = ExecutionState::Completed;
            output.exit_code = Some(7);
            output.failure = None;
            output
        }
    }
    #[tokio::test]
    async fn session_normalizes_exit_before_terminal_and_bundle_commit() {
        let storage = tempfile::tempdir().unwrap();
        let runtime = PVisor::builder()
            .storage(storage.path())
            .executor(Arc::new(InconsistentExecutor))
            .build();
        let spec = SessionSpec::process("session-outcome", "agent", "/bin/true");
        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Failed);
        assert_eq!(result.exit_code, Some(7));
        assert_eq!(
            result.failure.unwrap().kind,
            ExecutionFailureKind::ProcessExit
        );
        let bundle = crate::ExecutionBundle::read(storage.path()).unwrap();
        assert_eq!(bundle.execution.state, ExecutionState::Failed);
    }

    struct PlannedNetworkExecutor;
    #[async_trait]
    impl Executor for PlannedNetworkExecutor {
        fn descriptor(&self) -> ExecutorPlan {
            let mut plan = ProcessExecutor::default().descriptor();
            plan.capability_plan = plan
                .capability_plan
                .planned(CapabilityDimension::Network, "uninstalled-test-control");
            plan
        }
        async fn execute(&self, context: &ExecutionContext) -> crate::ExecutorOutput {
            ProcessExecutor::default().execute(context).await
        }
    }

    #[tokio::test]
    async fn prestart_cancellation_skips_workload_and_keeps_unknown_evidence() {
        let storage = tempfile::tempdir().unwrap();
        let marker = storage.path().join("must-not-start");
        let runtime = PVisor::builder()
            .storage(storage.path())
            .executor(Arc::new(PlannedNetworkExecutor))
            .build();
        let mut spec = SessionSpec::process("cancel-session", "agent", "/bin/sh");
        spec.runtime.policy_mode = PolicyMode::Enforce;
        spec.capabilities.network = NetworkCapability::Deny;
        spec.capabilities.allow_subprocess = true;
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec!["-c".into(), format!("touch {}", marker.display())];
        let handle = runtime.start_session(spec).await.unwrap();
        handle.execution().cancel();
        let result = handle.wait().await.unwrap();
        assert_eq!(result.state, ExecutionState::Cancelled);
        assert!(!marker.exists());
        assert!(
            !result
                .executor_observations
                .enforcement
                .is_enforced(CapabilityDimension::Network)
        );
        assert_eq!(
            crate::ExecutionBundle::read(storage.path())
                .unwrap()
                .execution
                .state,
            ExecutionState::Cancelled
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn enforcement_plan_never_substitutes_for_executor_observations() {
        let storage = tempfile::tempdir().unwrap();
        let runtime = PVisor::builder()
            .storage(storage.path())
            .executor(Arc::new(PlannedNetworkExecutor))
            .build();
        let mut spec = SessionSpec::process("missing-proof", "agent", "/bin/true");
        spec.runtime.policy_mode = PolicyMode::Enforce;
        spec.capabilities.network = NetworkCapability::Deny;
        spec.capabilities.allow_subprocess = true;
        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Failed);
        assert!(
            result
                .failure
                .unwrap()
                .message
                .contains("lack executor observations")
        );
        let bundle = crate::ExecutionBundle::read(storage.path()).unwrap();
        assert!(!bundle.safety.network_non_bypassable);
        assert!(
            bundle
                .executor_plan
                .unwrap()
                .capability_plan
                .is_planned(CapabilityDimension::Network)
        );
        assert!(
            !bundle
                .executor_observations
                .enforcement
                .is_enforced(CapabilityDimension::Network)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn startup_failure_has_runtime_origin_and_no_enforced_claims() {
        let sink = Arc::new(MemoryEventSink::default());
        let runtime = PVisor::builder().event_sink(sink.clone()).build();
        let result = runtime
            .start_session(SessionSpec::process(
                "startup-observations",
                "agent",
                "/missing/pvisor-agent",
            ))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Failed);
        assert!(
            result
                .executor_observations
                .enforcement
                .dimensions
                .is_empty()
        );
        assert!(sink.events().iter().any(|event| matches!(
            event.data,
            pvisor_core::event::Fact::Completed {
                origin: pvisor_core::event::Origin::Runtime,
                ..
            }
        )));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn process_run_completes_and_emits_lifecycle() {
        let sink = Arc::new(MemoryEventSink::default());
        let runtime = PVisor::builder().event_sink(sink.clone()).build();
        let mut spec = SessionSpec::process("run-success", "test-agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec!["-c".into(), "printf pvisor".into()];
        process.stdout = StdioMode::Capture;
        process.stderr = StdioMode::Capture;

        let handle = runtime.start_session(spec).await.unwrap();
        assert_eq!(handle.execution().status().state, ExecutionState::Created);
        let result = handle.wait().await.unwrap();
        assert_eq!(result.state, ExecutionState::Completed);
        assert_eq!(result.output.stdout.as_deref(), Some("pvisor"));
        assert_eq!(
            result.executor_observations.origin,
            pvisor_core::event::Origin::Backend
        );

        let emitted = sink.events();
        assert!(emitted.iter().all(|event| {
            !event.id.is_empty()
                && event.trace_id == "run-success"
                && event.scope.len() == 4
                && event.producer == "pvisor"
        }));
        let phases: Vec<_> = emitted
            .iter()
            .filter(|event| event.operation.is_some())
            .collect();
        assert!(matches!(
            &phases[0].data,
            pvisor_core::event::Fact::Requested { operation }
                if operation.session_id == "run-success" && operation.placements.is_empty()
        ));
        assert!(matches!(
            &phases.iter().find(|event| event.name() == "dispatched").unwrap().data,
            pvisor_core::event::Fact::Dispatched { session_id, .. } if session_id == "run-success"
        ));
        assert!(matches!(
            phases.last().unwrap().data,
            pvisor_core::event::Fact::Completed { .. }
        ));
        assert!(
            phases
                .iter()
                .all(|event| event.operation == phases[0].operation
                    && event.context == phases[0].context)
        );
        for pair in emitted.windows(2) {
            assert_eq!(pair[1].caused_by, vec![pair[0].id.clone()]);
        }
        let kinds: Vec<_> = emitted
            .into_iter()
            .map(|event| event.name().to_string())
            .collect();
        assert_eq!(kinds.first().map(String::as_str), Some("execution.created"));
        assert_eq!(
            kinds.last().map(String::as_str),
            Some("execution.completed")
        );
        assert!(kinds.iter().any(|kind| kind == "execution.state_changed"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn process_has_no_cooperative_control_channel() {
        let runtime = PVisor::new();
        let mut spec = SessionSpec::process("session-only", "test-agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec![
            "-c".into(),
            r#"test -z "$(env | grep ^PVISOR_AGENTCTL_)" "#.into(),
        ];

        let handle = runtime.start_session(spec).await.unwrap();
        let result = handle.wait().await.unwrap();
        assert_eq!(result.state, ExecutionState::Completed);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn terminal_sink_failure_prevents_completed_result() {
        let sink = Arc::new(RejectCompletedSink::default());
        let runtime = PVisor::builder().event_sink(sink.clone()).build();
        let mut spec = SessionSpec::process("run-terminal-failure", "test-agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec!["-c".into(), "exit 0".into()];

        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Failed);
        assert_eq!(
            result.failure.as_ref().map(|failure| failure.kind),
            Some(ExecutionFailureKind::Infrastructure)
        );
        assert!(
            result
                .failure
                .as_ref()
                .unwrap()
                .message
                .contains("terminal event sink failed")
        );
        let kinds = sink.kinds.lock().unwrap().clone();
        assert!(!kinds.iter().any(|kind| kind == "execution.completed"));
        assert_eq!(kinds.last().map(String::as_str), Some("execution.failed"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unknown_terminal_append_does_not_publish_a_conflicting_terminal() {
        let sink = Arc::new(CommitThenLoseAcknowledgementSink::default());
        let runtime = PVisor::builder().event_sink(sink.clone()).build();
        let mut spec = SessionSpec::process("run-terminal-unknown", "test-agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec!["-c".into(), "exit 0".into()];

        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Failed);
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("outcome is unknown"))
        );
        let terminal_kinds = sink
            .kinds
            .lock()
            .unwrap()
            .iter()
            .filter(|kind| {
                matches!(
                    kind.as_str(),
                    "execution.completed" | "execution.cancelled" | "execution.failed"
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(terminal_kinds, vec!["execution.completed"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn replacement_terminal_failure_is_reported_in_the_result() {
        let runtime = PVisor::builder()
            .event_sink(Arc::new(RejectAllTerminalEventsSink))
            .build();
        let mut spec = SessionSpec::process("run-terminal-double-reject", "test-agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec!["-c".into(), "exit 0".into()];

        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Failed);
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("publish finalization failure event failed"))
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bundle_failure_retains_unknown_and_suppresses_completion_notifications() {
        let temporary = tempfile::tempdir().unwrap();
        let storage = temporary.path().join("storage");
        let sink = Arc::new(MemoryEventSink::default());
        let runtime = PVisor::builder()
            .storage(&storage)
            .event_sink(sink.clone())
            .build();
        let mut spec = SessionSpec::process("run-bundle-failure", "test-agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec![
            "-c".into(),
            "mkdir -p \"$1\" && mkdir \"$1/run-bundle.json\"".into(),
            "sh".into(),
            storage.display().to_string(),
        ];

        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Failed);
        assert!(
            result
                .failure
                .as_ref()
                .unwrap()
                .message
                .contains("write durable Run Bundle failed")
        );
        let terminal_kinds = sink
            .events()
            .into_iter()
            .map(|event| event.name().to_string())
            .filter(|kind| {
                matches!(
                    kind.as_str(),
                    "execution.completed" | "execution.cancelled" | "execution.failed"
                )
            })
            .collect::<Vec<_>>();
        assert!(terminal_kinds.is_empty());
        assert!(
            !sink
                .events()
                .iter()
                .any(|event| event.name() == "completed")
        );
        assert!(!storage.join("completion.json").exists());
        let record = crate::ExecutionRecord::read(&storage).unwrap();
        assert_eq!(record.state, crate::ExecutionRecordState::Unknown);
        assert!(record.require_stopped().is_err());
        assert!(storage.is_dir());
    }

    #[tokio::test]
    async fn explicit_cpu_qos_rejects_unsupported_executor_before_execution() {
        let runtime = PVisor::builder()
            .executor(std::sync::Arc::new(crate::ProcessExecutor::default()))
            .build();
        for class in [
            pvisor_core::CpuQosClass::BestEffort,
            pvisor_core::CpuQosClass::LatencySensitive,
        ] {
            let mut spec = SessionSpec::process("unsupported-qos", "test-agent", "/bin/true");
            spec.runtime.cpu_qos = Some(class);
            let error = match runtime.start_session(spec).await {
                Ok(_) => panic!("unsupported executor accepted explicit CPU QoS"),
                Err(error) => error,
            };
            assert!(matches!(error, PVisorError::InvalidSpec(_)));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn storage_only_run_persists_a_bundle_without_network_drivers() {
        let temporary = tempfile::tempdir().unwrap();
        let storage = temporary.path().join("storage");
        let runtime = PVisor::builder().storage(&storage).build();
        let mut spec = SessionSpec::process("run-storage-only", "test-agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.inherit_env = false;
        process.args = vec![
            "-c".into(),
            r#"test "$PVISOR_NETWORK_POLICY" = ambient && test -z "$PVISOR_OVERLAYNET_DRIVER""#
                .into(),
        ];

        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Completed);
        assert_eq!(
            crate::ExecutionBundle::read(&storage)
                .unwrap()
                .execution
                .state,
            ExecutionState::Completed
        );
        assert_eq!(
            crate::runtime::ExecutionRecord::read(&storage)
                .unwrap()
                .state,
            crate::runtime::ExecutionRecordState::Completed
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn durable_run_metadata_records_environment_keys_without_secret_values() {
        const SECRET: &str = "pvisor-secret-value-must-not-be-persisted";
        let temporary = tempfile::tempdir().unwrap();
        let storage = temporary.path().join("storage");
        let runtime = PVisor::builder().storage(&storage).build();
        let mut spec = SessionSpec::process("run-secret-projection", "test-agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec!["-c".into(), "exit 0".into()];
        process.inherit_env = false;
        process
            .env
            .insert("PRIVATE_API_TOKEN".into(), SECRET.into());

        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Completed);

        let bundle_raw =
            std::fs::read_to_string(storage.join(crate::EXECUTION_BUNDLE_FILENAME)).unwrap();
        let record_raw = std::fs::read_to_string(storage.join("run.json")).unwrap();
        assert!(!bundle_raw.contains(SECRET));
        assert!(!record_raw.contains(SECRET));
        let bundle = crate::ExecutionBundle::read(&storage).unwrap();
        assert!(!bundle.environment.inherits_host);
        assert!(
            bundle
                .environment
                .projected_keys
                .iter()
                .any(|key| key == "PRIVATE_API_TOKEN")
        );
    }

    #[tokio::test]
    async fn required_sandbox_refuses_an_unsandboxed_executor_before_launch() {
        let mut spec = SessionSpec::process("required-no-fallback", "test", "/bin/true");
        spec.metadata.insert(
            crate::executor::sandbox::REQUIRED_SANDBOX_KEY.into(),
            true.into(),
        );
        let error = match PVisor::new().start_session(spec).await {
            Ok(_) => panic!("required sandbox silently fell back"),
            Err(error) => error,
        };
        assert!(matches!(error, PVisorError::UnsupportedPolicy { .. }));
    }

    #[tokio::test]
    async fn run_id_must_be_a_capture_safe_path_segment() {
        for invalid in ["../escape", "nested/run", r"nested\run", ".", ".."] {
            let spec = SessionSpec::process(invalid, "agent", "echo");
            let error = match PVisor::new().start_session(spec).await {
                Ok(_) => panic!("invalid run id was accepted: {invalid}"),
                Err(error) => error,
            };
            assert!(matches!(error, PVisorError::InvalidSpec(_)));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn process_run_cancels_the_process_tree() {
        let runtime = PVisor::new();
        let mut spec = SessionSpec::process("run-cancel", "test-agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec!["-c".into(), "sleep 30 & wait".into()];
        process.stdout = StdioMode::Capture;
        process.stderr = StdioMode::Capture;

        let handle = runtime.start_session(spec).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        handle.execution().cancel();
        let result = tokio::time::timeout(std::time::Duration::from_secs(3), handle.wait())
            .await
            .expect("process tree did not terminate")
            .unwrap();
        assert_eq!(result.state, ExecutionState::Cancelled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn process_deadline_is_a_typed_failure() {
        let runtime = PVisor::new();
        let mut spec = SessionSpec::process("run-timeout", "test-agent", "/bin/sleep");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec!["30".into()];
        process.stdout = StdioMode::Null;
        process.stderr = StdioMode::Null;
        spec.runtime.timeout_ms = Some(20);

        let result = runtime
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Failed);
        assert_eq!(
            result.failure.unwrap().kind,
            ExecutionFailureKind::DeadlineExceeded
        );
    }

    #[tokio::test]
    async fn host_process_refuses_enforced_policy() {
        let runtime = PVisor::new();
        let mut spec = SessionSpec::process("run-enforce", "test-agent", "echo");
        spec.runtime.policy_mode = PolicyMode::Enforce;
        spec.capabilities.network = NetworkCapability::Deny;
        let error = match runtime.start_session(spec).await {
            Ok(_) => panic!("host process must not claim capability enforcement"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            PVisorError::UnsupportedPolicy { dimensions, .. }
                if dimensions == "network, subprocess"
        ));
    }

    #[tokio::test]
    async fn typed_safe_profile_rejects_an_unconfined_embedded_executor_before_start() {
        let marker = tempfile::tempdir().unwrap();
        let mut spec = SessionSpec::process("safe-embedded", "agent", "/bin/sh");
        spec.runtime.profile = pvisor_core::ExecutionProfile::Safe;
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec![
            "-c".into(),
            format!("touch {}/started", marker.path().display()),
        ];
        assert!(matches!(
            PVisor::new().start_session(spec).await,
            Err(PVisorError::UnsupportedPolicy { .. })
        ));
        assert!(!marker.path().join("started").exists());
    }

    #[test]
    fn ambient_network_requires_an_enforced_boundary() {
        let spec = SessionSpec::process("run-ambient", "test-agent", "echo");
        assert_eq!(
            pvisor_core::requested_enforcement_dimensions(
                &spec.capabilities,
                &spec.runtime.resource_limits,
            ),
            vec![
                CapabilityDimension::Network,
                CapabilityDimension::Subprocess
            ]
        );
    }

    #[tokio::test]
    #[cfg(feature = "gateway")]
    async fn gateway_driver_does_not_elevate_host_process_enforcement() {
        let proxy = pvisor_gateway::config::ProxyConfig::from_toml_str(
            r#"
listen = "127.0.0.1:19081"
admin_listen = "127.0.0.1:9876"
agent_id = "test"

[[models]]
name = "*"
upstream = "https://example.com"
"#,
        )
        .unwrap();
        let runtime = PVisor::builder()
            .gateway(GatewayDriverConfig::new(proxy))
            .build();
        let mut spec = SessionSpec::process("run-enforce-capture", "test-agent", "echo");
        spec.runtime.policy_mode = PolicyMode::Enforce;
        spec.capabilities.network = NetworkCapability::Deny;
        let plan = runtime.plan_for(&spec);
        assert_eq!(
            plan.env.get("PVISOR_OVERLAYNET_DRIVER").map(String::as_str),
            Some("explicit-proxy")
        );
        assert_eq!(
            plan.env
                .get("PVISOR_OVERLAYNET_STRENGTH")
                .map(String::as_str),
            Some("cooperative")
        );
        let error = match runtime.start_session(spec).await {
            Ok(_) => panic!("explicit proxy capture cannot enforce host process capabilities"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            PVisorError::UnsupportedPolicy { dimensions, .. }
                if dimensions == "network, subprocess"
        ));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires Linux FUSE"]
    async fn overlay_run_does_not_require_gateway() {
        let temporary = tempfile::tempdir().unwrap();
        let target = temporary.path().join("target");
        let storage = temporary.path().join("storage");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("base.txt"), b"base").unwrap();

        let pvisor = PVisor::builder()
            .storage(&storage)
            .overlay(OverlayHint {
                lower_dirs: vec![target.clone()],
                ..OverlayHint::default()
            })
            .build();
        let mut spec = SessionSpec::process("run-overlay-only", "agent", "/bin/sh");
        let Invocation::Process(process) = &mut spec.invocation;
        process.args = vec![
            "-c".into(),
            "test \"$(cat base.txt)\" = base && printf changed > base.txt && printf new > new.txt"
                .into(),
        ];

        let result = pvisor
            .start_session(spec)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.state, ExecutionState::Completed);
        assert_eq!(std::fs::read(target.join("base.txt")).unwrap(), b"base");
        assert!(!target.join("new.txt").exists());

        let record = crate::runtime::resolve_session(
            Some(std::path::Path::new("run-overlay-only")),
            &storage,
        )
        .unwrap();
        assert!(record.gateway_listen.is_none());
        let mut overlay = record.overlay.unwrap();
        assert_eq!(format!("{:?}", overlay.state), "Staged");
        super::super::overlay::apply_overlay(&mut overlay).unwrap();
        assert_eq!(std::fs::read(target.join("base.txt")).unwrap(), b"changed");
        assert_eq!(std::fs::read(target.join("new.txt")).unwrap(), b"new");
    }

    #[test]
    fn builder_injects_runtime_and_network_markers() {
        let pvisor = PVisor::builder().build();
        let mut spec = SessionSpec::process("run-implant", "agent", "echo");
        spec.capabilities.network = NetworkCapability::Deny;
        let plan = pvisor.plan_for(&spec);
        assert_eq!(
            plan.env.get("PVISOR_RUNTIME").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            plan.env.get("PVISOR_NETWORK_POLICY").map(String::as_str),
            Some("deny")
        );
        assert!(plan.notes.iter().any(|note| note.contains("network")));
    }
}
