//! Stable value types shared by pVisor, Gateway, and storage contracts.
//!
//! A Session uses a stable Run identity and a distinct Execution identity for each execution.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

pub const RUNTIME_SCHEMA_VERSION: u32 = 1;

/// Parse an integer Docker memory size in bytes or binary k/m/g units, optionally
/// followed by `b` or `ib` (case-insensitive). Round up to MiB; reject overflow and
/// budgets below 16 MiB. This is guest RAM, not a host cgroup quota.
pub fn parse_container_memory_mib(value: &str) -> anyhow::Result<u32> {
    use anyhow::{Context, bail, ensure};

    let split = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let number: u64 = value[..split].parse().context("invalid memory size")?;
    let scale = match value[split..].to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        _ => bail!("unsupported memory suffix"),
    };
    let bytes = number.checked_mul(scale).context("memory size overflow")?;
    let mib = bytes.div_ceil(1024 * 1024);
    ensure!(mib >= 16, "guest memory must be at least 16 MiB");
    u32::try_from(mib).context("memory size overflow")
}

macro_rules! string_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn is_empty(&self) -> bool {
                self.0.trim().is_empty()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_string())
            }
        }
    };
}

string_id!(SessionId);
string_id!(ExecutionId);

/// A versioned logical Agent reference. It describes identity, not placement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
}

impl AgentRef {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: None,
            adapter: None,
        }
    }
}

/// One semantic Agent execution submitted to pVisor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSpec {
    #[serde(default = "runtime_schema_version")]
    pub schema_version: u32,
    #[serde(rename = "run_id")]
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "parent_run_id")]
    pub parent_session_id: Option<SessionId>,
    pub agent: AgentRef,
    /// Process to run. The JSON request requires `invocation.kind = "process"`.
    #[serde(with = "process_wire")]
    pub invocation: ProcessInvocation,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub runtime: RuntimeConfig,
    #[serde(default)]
    pub capabilities: CapabilitySet,
    #[serde(default)]
    pub policies: crate::SessionPolicies,
    /// Typed guest process overrides, independent of extension metadata.
    #[serde(default, skip_serializing_if = "VmExecutionInputs::is_empty")]
    pub vm_inputs: VmExecutionInputs,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

impl SessionSpec {
    pub fn process(
        session_id: impl Into<SessionId>,
        agent: impl Into<String>,
        program: impl Into<String>,
    ) -> Self {
        Self {
            schema_version: RUNTIME_SCHEMA_VERSION,
            session_id: session_id.into(),
            task_id: None,
            parent_session_id: None,
            agent: AgentRef::new(agent),
            invocation: ProcessInvocation::new(program),
            input: Value::Null,
            runtime: RuntimeConfig::default(),
            capabilities: CapabilitySet::default(),
            policies: crate::SessionPolicies::default(),
            vm_inputs: VmExecutionInputs::default(),
            metadata: BTreeMap::new(),
        }
    }
}

/// VM launch overrides validated before preparing drivers.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct VmExecutionInputs {
    /// Absolute host workspace target. None keeps the default mount.
    pub overlay_target: Option<PathBuf>,
    /// Absolute guest Linux path. None uses the default working directory.
    pub guest_cwd: Option<PathBuf>,
    /// Names to remove after applying the explicit process environment.
    pub env_unset: Vec<String>,
    /// None uses ordinary session IO.
    pub stage_stdio: Option<VmStageStdio>,
}

/// Attached guest process IO. Terminal size is `[rows, columns]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VmStageStdio {
    /// Retain pipe input instead of supplying EOF.
    pub interactive: bool,
    /// Nonzero terminal dimensions, or None for pipes.
    pub tty: Option<[u16; 2]>,
}

impl VmExecutionInputs {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Reject invalid paths, environment names or terminal dimensions without performing IO.
    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(path) = &self.overlay_target {
            anyhow::ensure!(path.is_absolute(), "VM overlay_target must be absolute");
        }
        if let Some(path) = &self.guest_cwd {
            anyhow::ensure!(
                path.as_os_str().as_encoded_bytes().starts_with(b"/"),
                "VM guest_cwd must be an absolute Linux path"
            );
        }
        for path in self.overlay_target.iter().chain(&self.guest_cwd) {
            anyhow::ensure!(
                path.to_str().is_some_and(|s| !s.contains('\0')),
                "VM launch path must be UTF-8 without NUL"
            );
            anyhow::ensure!(
                !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
                "VM launch path contains parent traversal"
            );
        }
        anyhow::ensure!(
            self.env_unset
                .iter()
                .all(|name| !name.is_empty() && !name.contains(['=', '\0'])),
            "invalid VM env_unset name"
        );
        anyhow::ensure!(
            self.stage_stdio
                .as_ref()
                .and_then(|s| s.tty)
                .is_none_or(|size| !size.contains(&0)),
            "VM terminal dimensions must be nonzero"
        );
        Ok(())
    }

    /// Replace all VM overrides only after validation succeeds.
    pub fn apply_to(&self, spec: &mut SessionSpec) -> anyhow::Result<()> {
        self.validate()?;
        spec.vm_inputs.clone_from(self);
        Ok(())
    }
}

fn runtime_schema_version() -> u32 {
    RUNTIME_SCHEMA_VERSION
}

// Keep the required discriminator at the SessionSpec boundary, not in executor code.
mod process_wire {
    use super::ProcessInvocation;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum Tagged<T> {
        Process(T),
    }

    pub(super) fn serialize<S: Serializer>(
        process: &ProcessInvocation,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        Tagged::Process(process).serialize(s)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<ProcessInvocation, D::Error> {
        let Tagged::Process(process) = Tagged::deserialize(d)?;
        Ok(process)
    }
}

/// Local or container-hosted process invocation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessInvocation {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub inherit_env: bool,
    #[serde(default)]
    pub stdin: StdioMode,
    #[serde(default)]
    pub stdout: StdioMode,
    #[serde(default)]
    pub stderr: StdioMode,
}

impl ProcessInvocation {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            inherit_env: true,
            stdin: StdioMode::Inherit,
            stdout: StdioMode::Inherit,
            stderr: StdioMode::Inherit,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StdioMode {
    #[default]
    Inherit,
    Capture,
    Null,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfig {
    /// Requested execution profile, shared by all frontends and embedded callers.
    /// A safe profile requires filesystem confinement and a configured network
    /// boundary before execution. Selective host proxy policies remain cooperative;
    /// use `policy_mode = Enforce` to require non-bypassable controls.
    #[serde(default)]
    pub profile: ExecutionProfile,
    /// Explicit native Linux VM scheduling class. Unset inherits existing behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_qos: Option<CpuQosClass>,
    /// Wall-clock limit for one Execution. `None` means no pVisor deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Grace period between a cooperative process-tree termination request and
    /// forced termination.
    #[serde(default = "default_termination_grace_ms")]
    pub termination_grace_ms: u64,
    /// Maximum retained bytes for each captured stdout/stderr stream.
    #[serde(default = "default_max_output_bytes")]
    pub max_output_bytes: usize,
    /// Optional process-tree resource budget. Executors must report which
    /// fields they can enforce; an unset field is intentionally unlimited.
    #[serde(default)]
    pub resource_limits: ResourceLimits,
    #[serde(default)]
    pub policy_mode: PolicyMode,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            profile: ExecutionProfile::Default,
            cpu_qos: None,
            timeout_ms: None,
            termination_grace_ms: default_termination_grace_ms(),
            max_output_bytes: default_max_output_bytes(),
            resource_limits: ResourceLimits::default(),
            policy_mode: PolicyMode::Audit,
        }
    }
}

/// Execution requirements independent of CLI spelling or user metadata.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionProfile {
    /// Apply the explicitly requested capabilities without a sandbox preset.
    #[default]
    Default,
    /// Require the runtime's sandbox admission checks before starting a workload.
    /// Installed controls and remaining limitations are reported separately.
    Safe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuQosClass {
    BestEffort,
    LatencySensitive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CpuQosObservation {
    pub class: CpuQosClass,
    /// Linux scheduler policy: SCHED_OTHER=0, SCHED_IDLE=5.
    pub scheduler_policy: i32,
    pub core_cookie: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLimits {
    /// Aggregate resident-memory budget when the executor has a process-tree
    /// controller; otherwise an address-space limit may be used and reported.
    /// VM execution sizes guest RAM (rounded to MiB, capped by VM settings);
    /// it does not additionally cap the guest process's virtual address space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// Maximum number of processes/threads admitted for the Run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<u64>,
    /// CPU time budget in milliseconds. Native rlimit backends round this up
    /// to whole seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_time_ms: Option<u64>,
    /// Maximum number of open file descriptors inherited by descendants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_files: Option<u64>,
    /// Maximum size of a file created by the process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size_bytes: Option<u64>,
}

impl ResourceLimits {
    pub fn is_empty(&self) -> bool {
        self.memory_bytes.is_none()
            && self.processes.is_none()
            && self.cpu_time_ms.is_none()
            && self.open_files.is_none()
            && self.file_size_bytes.is_none()
    }
}

fn default_max_output_bytes() -> usize {
    1024 * 1024
}

fn default_termination_grace_ms() -> u64 {
    2_000
}

/// `Audit` records requested capabilities. `Enforce` requires an executor that
/// can actually prevent ambient access.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyMode {
    #[default]
    Audit,
    Enforce,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CapabilitySet {
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub filesystem: Vec<FilesystemCapability>,
    #[serde(default)]
    pub network: NetworkCapability,
    #[serde(default)]
    pub secrets: Vec<String>,
    #[serde(default)]
    pub allow_subprocess: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesystemCapability {
    pub path: String,
    pub access: FilesystemAccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesystemAccess {
    Read,
    ReadWrite,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum NetworkCapability {
    Scoped {
        layers: Vec<(crate::PolicyScope, crate::NetworkPolicyLayer)>,
        fallback: Box<NetworkCapability>,
    },
    /// Use the executor's ambient network. Only valid for audit/compatibility runs.
    #[default]
    Ambient,
    Deny,
    AllowList {
        /// Legacy host-only rules. Empty port/transport constraints mean any.
        #[serde(default)]
        hosts: Vec<String>,
        /// Structured rules for protocol- and port-scoped access.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rules: Vec<NetworkAccessRule>,
    },
    /// Ordered policy surface: explicit denies win, then the default action
    /// determines whether an allow rule is required.
    Policy {
        default_action: NetworkDefaultAction,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allow: Vec<NetworkAccessRule>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        deny: Vec<NetworkAccessRule>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        limits: Vec<NetworkBandwidthLimit>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkDefaultAction {
    Allow,
    Deny,
}

/// One declarative network grant. `host` accepts an exact hostname,
/// `*.suffix`, an IP literal, or a CIDR. Empty `ports` or `transports` mean
/// unrestricted for that dimension. Hostname rules reject private and
/// loopback resolved addresses unless `allow_private_ips` is enabled; other
/// special-purpose addresses still require an explicit IP or CIDR grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkAccessRule {
    pub host: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transports: Vec<NetworkTransport>,
    #[serde(default)]
    pub allow_private_ips: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NetworkBandwidthLimit {
    /// Absent means all intercepted destinations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub bytes_per_second: u64,
}

/// Runtime-neutral network request presented to pVisor for authorization.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkAccessRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "run_id")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<ExecutionId>,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub transport: NetworkTransport,
    /// Address selected from the request hostname's current DNS result. This
    /// is absent only during a pre-resolution policy check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_ip: Option<std::net::IpAddr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkTransport {
    Http,
    Https,
    TcpTunnel,
}

/// Model invocation metadata. Request/response bodies intentionally stay in
/// Capture; pVisor receives only the information needed for policy and audit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCallRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "run_id")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<ExecutionId>,
    pub call_id: String,
    pub client_model: String,
    pub upstream_model: String,
    pub provider: String,
    pub protocol: String,
    pub upstream_host: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelAccessPolicy {
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub allowed_providers: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessEffect {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessReason {
    AmbientNetwork,
    TrustedLocal,
    NetworkAllowList,
    NetworkDenied,
    NetworkAllowListEmpty,
    HostNotAllowed,
    PortNotAllowed,
    TransportNotAllowed,
    ResolvedAddressNotAllowed,
    ExplicitlyDenied,
    ModelAllowed,
    ModelNotAllowed,
    ProviderNotAllowed,
}

impl AccessReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::AmbientNetwork => "ambient-network",
            Self::TrustedLocal => "trusted-local",
            Self::NetworkAllowList => "network-allowlist",
            Self::NetworkDenied => "network-denied",
            Self::NetworkAllowListEmpty => "network-allowlist-empty",
            Self::HostNotAllowed => "host-not-allowed",
            Self::PortNotAllowed => "port-not-allowed",
            Self::TransportNotAllowed => "transport-not-allowed",
            Self::ResolvedAddressNotAllowed => "resolved-address-not-allowed",
            Self::ExplicitlyDenied => "explicitly-denied",
            Self::ModelAllowed => "model-allowed",
            Self::ModelNotAllowed => "model-not-allowed",
            Self::ProviderNotAllowed => "provider-not-allowed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionState {
    Created,
    Starting,
    Running,
    Checkpointing,
    Suspended,
    /// Native execution has exited after sealing a full continuation checkpoint.
    /// Unlike Suspended (live pause), this Execution owns no running VM.
    Hibernated,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
}

impl ExecutionState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Hibernated
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutorKind {
    Process,
    /// Execution delegated to an external OCI runtime, not a VM running an OCI image.
    Container,
    VirtualMachine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationKind {
    HostProcess,
    /// Unprivileged process isolated by a user namespace and host-kernel policy.
    RootlessProcess,
    /// Host process constrained by a platform sandbox such as macOS Seatbelt.
    SandboxedProcess,
    Container,
    VirtualMachine,
}

/// Strength of the boundary claimed for one capability dimension.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnforcementLevel {
    #[default]
    Unenforced,
    Cooperative,
    Enforced,
}

/// Independently enforceable dimensions of a Run policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityDimension {
    Models,
    Tools,
    FilesystemRead,
    FilesystemWrite,
    Network,
    Secrets,
    Subprocess,
    Resources,
}

impl fmt::Display for CapabilityDimension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Models => "models",
            Self::Tools => "tools",
            Self::FilesystemRead => "filesystem_read",
            Self::FilesystemWrite => "filesystem_write",
            Self::Network => "network",
            Self::Secrets => "secrets",
            Self::Subprocess => "subprocess",
            Self::Resources => "resources",
        };
        f.write_str(name)
    }
}

/// Auditable claim for one dimension. `mechanisms` names the concrete boundary
/// rather than inferring enforcement from an executor or isolation label.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnforcementEvidence {
    #[serde(default)]
    pub level: EnforcementLevel,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mechanisms: Vec<String>,
}

impl EnforcementEvidence {
    pub fn new(level: EnforcementLevel, mechanism: impl Into<String>) -> Self {
        Self {
            level,
            mechanisms: vec![mechanism.into()],
        }
    }

    pub fn is_enforced(&self) -> bool {
        self.level == EnforcementLevel::Enforced
    }
}

/// Observed controls returned by an executor after setup and teardown.
/// Admission plans must never be converted into this type.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityEnforcementEvidence {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dimensions: BTreeMap<CapabilityDimension, EnforcementEvidence>,
}

impl CapabilityEnforcementEvidence {
    pub fn record(
        &mut self,
        dimension: CapabilityDimension,
        level: EnforcementLevel,
        mechanism: impl Into<String>,
    ) {
        let mechanism = mechanism.into();
        let evidence = self.dimensions.entry(dimension).or_default();
        if level > evidence.level {
            evidence.level = level;
        }
        if !evidence.mechanisms.contains(&mechanism) {
            evidence.mechanisms.push(mechanism);
        }
    }

    pub fn enforced(
        mut self,
        dimension: CapabilityDimension,
        mechanism: impl Into<String>,
    ) -> Self {
        self.record(dimension, EnforcementLevel::Enforced, mechanism);
        self
    }

    pub fn cooperative(
        mut self,
        dimension: CapabilityDimension,
        mechanism: impl Into<String>,
    ) -> Self {
        self.record(dimension, EnforcementLevel::Cooperative, mechanism);
        self
    }

    pub fn evidence(&self, dimension: CapabilityDimension) -> Option<&EnforcementEvidence> {
        self.dimensions.get(&dimension)
    }

    pub fn is_enforced(&self, dimension: CapabilityDimension) -> bool {
        self.evidence(dimension)
            .is_some_and(EnforcementEvidence::is_enforced)
    }

    pub fn missing_dimensions(
        &self,
        capabilities: &CapabilitySet,
        resources: &ResourceLimits,
    ) -> Vec<CapabilityDimension> {
        requested_enforcement_dimensions(capabilities, resources)
            .into_iter()
            .filter(|dimension| !self.is_enforced(*dimension))
            .collect()
    }
}

/// Expected controls at admission. A plan is never proof of installation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnforcementPlanLevel {
    #[default]
    Unsupported,
    Cooperative,
    Planned,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnforcementPlan {
    pub level: EnforcementPlanLevel,
    #[serde(default)]
    pub mechanisms: Vec<String>,
}
impl EnforcementPlan {
    pub fn is_planned(&self) -> bool {
        self.level == EnforcementPlanLevel::Planned
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityEnforcementPlan {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dimensions: BTreeMap<CapabilityDimension, EnforcementPlan>,
}

impl CapabilityEnforcementPlan {
    pub fn record(
        &mut self,
        dimension: CapabilityDimension,
        level: EnforcementPlanLevel,
        mechanism: impl Into<String>,
    ) {
        let mechanism = mechanism.into();
        let evidence = self.dimensions.entry(dimension).or_default();
        if level > evidence.level {
            evidence.level = level;
        }
        if !evidence.mechanisms.contains(&mechanism) {
            evidence.mechanisms.push(mechanism);
        }
    }

    pub fn planned(mut self, dimension: CapabilityDimension, mechanism: impl Into<String>) -> Self {
        self.record(dimension, EnforcementPlanLevel::Planned, mechanism);
        self
    }

    pub fn cooperative(
        mut self,
        dimension: CapabilityDimension,
        mechanism: impl Into<String>,
    ) -> Self {
        self.record(dimension, EnforcementPlanLevel::Cooperative, mechanism);
        self
    }

    pub fn plan(&self, dimension: CapabilityDimension) -> Option<&EnforcementPlan> {
        self.dimensions.get(&dimension)
    }

    pub fn is_planned(&self, dimension: CapabilityDimension) -> bool {
        self.plan(dimension)
            .is_some_and(EnforcementPlan::is_planned)
    }

    pub fn missing_dimensions(
        &self,
        capabilities: &CapabilitySet,
        resources: &ResourceLimits,
    ) -> Vec<CapabilityDimension> {
        requested_enforcement_dimensions(capabilities, resources)
            .into_iter()
            .filter(|dimension| !self.is_planned(*dimension))
            .collect()
    }
}

/// Component responsible for the observed outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Backend,
    Policy,
    Replay,
    Runtime,
}

/// Executor-owned observations carried to the sole authoritative Run Bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutorObservations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_usage: Option<crate::cpu::TerminalCpuUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_qos: Option<CpuQosObservation>,
    /// Executor-observed Unix termination signal (1..=127), never inferred from
    /// a numeric exit code or a runtime cancellation request.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_termination_signal"
    )]
    pub termination_signal: Option<i32>,
    pub origin: Origin,
    pub enforcement: CapabilityEnforcementEvidence,
}
impl Default for ExecutorObservations {
    fn default() -> Self {
        Self {
            cpu_usage: None,
            cpu_qos: None,
            termination_signal: None,
            origin: Origin::Runtime,
            enforcement: Default::default(),
        }
    }
}

fn deserialize_termination_signal<'de, D>(deserializer: D) -> Result<Option<i32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let signal = Option::<i32>::deserialize(deserializer)?;
    if signal.is_some_and(|signal| !(1..=127).contains(&signal)) {
        return Err(serde::de::Error::custom(
            "termination_signal must be a Unix wait-status signal in 1..=127",
        ));
    }
    Ok(signal)
}

/// Selection identity recorded by the runtime; contains no enforcement claim.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutorIdentity {
    pub name: String,
    pub kind: ExecutorKind,
    pub isolation: IsolationKind,
}
impl From<&ExecutorPlan> for ExecutorIdentity {
    fn from(plan: &ExecutorPlan) -> Self {
        Self {
            name: plan.name.clone(),
            kind: plan.kind,
            isolation: plan.isolation,
        }
    }
}

/// Dimensions that require non-bypassable evidence when `PolicyMode::Enforce`
/// is selected. Network is always included because `Ambient` is explicitly an
/// audit/compatibility mode, not an enforceable boundary.
pub fn requested_enforcement_dimensions(
    capabilities: &CapabilitySet,
    resources: &ResourceLimits,
) -> Vec<CapabilityDimension> {
    use std::collections::BTreeSet;

    let mut requested = BTreeSet::new();
    if !capabilities.models.is_empty() {
        requested.insert(CapabilityDimension::Models);
    }
    if !capabilities.tools.is_empty() {
        requested.insert(CapabilityDimension::Tools);
    }
    for filesystem in &capabilities.filesystem {
        requested.insert(CapabilityDimension::FilesystemRead);
        if filesystem.access == FilesystemAccess::ReadWrite {
            requested.insert(CapabilityDimension::FilesystemWrite);
        }
    }
    // Ambient access does not prove socket confinement in Enforce mode.
    requested.insert(CapabilityDimension::Network);
    if !capabilities.secrets.is_empty() {
        requested.insert(CapabilityDimension::Secrets);
    }
    // `false` requires non-bypassable fork/exec denial in Enforce mode.
    if !capabilities.allow_subprocess {
        requested.insert(CapabilityDimension::Subprocess);
    }
    if !resources.is_empty() {
        requested.insert(CapabilityDimension::Resources);
    }
    requested.into_iter().collect()
}

/// Admission-only executor plan. Installed controls are ExecutorObservations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutorPlan {
    pub name: String,
    pub kind: ExecutorKind,
    pub isolation: IsolationKind,
    #[serde(default)]
    pub capability_plan: CapabilityEnforcementPlan,
    pub supports_checkpoint: bool,
    pub supports_migration: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionInfo {
    pub execution_id: ExecutionId,
    pub number: u32,
    /// Admission-time plan, never runtime enforcement evidence.
    pub executor: ExecutorPlan,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionStatus {
    #[serde(rename = "run_id")]
    pub session_id: SessionId,
    pub state: ExecutionState,
    pub execution: ExecutionInfo,
    pub updated_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionFailureKind {
    InvalidSpec,
    Unsupported,
    Spawn,
    ProcessExit,
    Workload,
    DeadlineExceeded,
    Infrastructure,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionFailure {
    pub kind: ExecutionFailureKind,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(default)]
    pub stdout_truncated: bool,
    #[serde(default)]
    pub stderr_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub name: String,
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// The completion publication step whose acknowledgement was not obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionPhase {
    /// Updating the non-authoritative Run projection, before receipt publication.
    ExecutionProjection,
    /// Validating or publishing the receipt that binds the result to its Bundle.
    Receipt,
    /// The completion owner task ended without returning its publication outcome.
    CommitTask,
}

/// Publication outcome, independent of the already observed workload outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionPublication {
    /// This write did not replace its destination; earlier steps may have succeeded.
    Rejected,
    /// Publication or its durability cannot be established. Visibility is not durability.
    Unknown,
}

/// Completion persistence failed after execution. Reconcile the retained execution;
/// this error never authorizes repeating the workload or its external effects.
#[derive(Debug, Clone, Serialize, Deserialize, thiserror::Error)]
#[error("completion {phase:?} {publication:?}: {message}")]
pub struct CompletionError {
    /// Failed persistence step, not the workload's execution phase.
    pub phase: CompletionPhase,
    /// Whether this step was rejected or has an uncertain outcome.
    pub publication: CompletionPublication,
    /// Original persistence diagnostic, including any underlying I/O error.
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionResult {
    #[serde(rename = "run_id")]
    pub session_id: SessionId,
    pub execution_id: ExecutionId,
    pub state: ExecutionState,
    pub started_at_unix_ms: u64,
    pub finished_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<ExecutionFailure>,
    /// Return-time completion diagnostic, separate from the observed workload
    /// state/exit/failure. Not written back into a possibly published receipt.
    /// When present, do not retry the workload even if `failure.retryable` is true;
    /// reconcile retained storage. Absence alone is not a durability receipt
    /// (executions without retained storage also omit it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_error: Option<CompletionError>,
    #[serde(default)]
    pub output: ProcessOutput,
    /// Small structured workload result. Large outputs belong in `artifacts`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default)]
    pub metrics: BTreeMap<String, f64>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactRef>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub executor_observations: ExecutorObservations,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_profile_defaults_and_safe_roundtrip_are_typed() {
        let mut spec = SessionSpec::process("profile", "agent", "true");
        assert_eq!(spec.runtime.profile, ExecutionProfile::Default);
        spec.runtime.profile = ExecutionProfile::Safe;
        let wire = serde_json::to_value(&spec).unwrap();
        assert_eq!(wire["runtime"]["profile"], "safe");
        assert_eq!(
            serde_json::from_value::<SessionSpec>(wire)
                .unwrap()
                .runtime
                .profile,
            ExecutionProfile::Safe
        );
    }

    #[test]
    fn executor_observations_signal_is_optional_and_roundtrips() {
        let old = serde_json::json!({"origin": "runtime", "enforcement": {}});
        let observations: ExecutorObservations = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(observations.termination_signal, None);
        assert_eq!(serde_json::to_value(&observations).unwrap(), old);

        for signal in [1, 2, 15, 127] {
            let mut json = old.clone();
            json["termination_signal"] = serde_json::json!(signal);
            let observations: ExecutorObservations = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(observations.termination_signal, Some(signal));
            assert_eq!(serde_json::to_value(observations).unwrap(), json);
        }
        let mut json = old;
        json["termination_signal"] = serde_json::Value::Null;
        let observations: ExecutorObservations = serde_json::from_value(json).unwrap();
        assert_eq!(observations.termination_signal, None);
        assert!(
            serde_json::to_value(observations)
                .unwrap()
                .get("termination_signal")
                .is_none()
        );
    }

    #[test]
    fn executor_observations_reject_invalid_termination_signals() {
        for signal in [
            serde_json::json!(-1),
            serde_json::json!(0),
            serde_json::json!(128),
            serde_json::json!(130),
            serde_json::json!(2.5),
            serde_json::json!("2"),
        ] {
            let json = serde_json::json!({
                "origin": "backend", "enforcement": {}, "termination_signal": signal
            });
            assert!(serde_json::from_value::<ExecutorObservations>(json).is_err());
        }
    }

    #[test]
    fn process_run_spec_json_roundtrips() {
        let mut spec = SessionSpec::process("run-1", "codex", "codex");
        spec.invocation.args = vec!["exec".into(), "review".into()];
        spec.invocation.stdout = StdioMode::Capture;
        spec.capabilities.network = NetworkCapability::AllowList {
            hosts: vec!["api.openai.com".into()],
            rules: Vec::new(),
        };

        let json = serde_json::to_string(&spec).unwrap();
        let decoded: SessionSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.session_id.as_str(), "run-1");
        assert_eq!(decoded.schema_version, RUNTIME_SCHEMA_VERSION);
        assert_eq!(decoded.invocation.args, ["exec", "review"]);
        assert_eq!(decoded.invocation.stdout, StdioMode::Capture);
        assert!(matches!(
            decoded.capabilities.network,
            NetworkCapability::AllowList { .. }
        ));
    }

    #[test]
    fn local_request_and_result_wire_shapes_use_run_and_execution_identity() {
        let request = serde_json::json!({
            "run_id": "local-run", "execution_id": "local-execution", "host": "api.example.com",
            "port": 443, "transport": "https", "resolved_ip": "203.0.113.1"
        });
        let decoded: NetworkAccessRequest = serde_json::from_value(request.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), request);
        let request = serde_json::json!({
            "run_id": "local-run", "execution_id": "local-execution", "call_id": "call-1",
            "client_model": "model", "upstream_model": "model", "provider": "provider",
            "protocol": "openai", "upstream_host": "api.example.com"
        });
        let decoded: ModelCallRequest = serde_json::from_value(request.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), request);
        let result = serde_json::json!({
            "run_id": "local-run", "execution_id": "local-execution", "state": "completed",
            "started_at_unix_ms": 1, "finished_at_unix_ms": 2,
            "output": {"stdout_truncated": false, "stderr_truncated": false},
            "metrics": {}, "artifacts": [], "warnings": [],
            "executor_observations": {"origin": "backend", "enforcement": {}}
        });
        let decoded: ExecutionResult = serde_json::from_value(result.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), result);
    }

    #[test]
    fn network_policy_roundtrips_deny_and_bandwidth_limits() {
        let capability = NetworkCapability::Policy {
            default_action: NetworkDefaultAction::Deny,
            allow: vec![NetworkAccessRule {
                host: "api.example.com".into(),
                ports: vec![443],
                transports: vec![NetworkTransport::TcpTunnel],
                allow_private_ips: false,
            }],
            deny: vec![NetworkAccessRule {
                host: "169.254.0.0/16".into(),
                ports: Vec::new(),
                transports: Vec::new(),
                allow_private_ips: false,
            }],
            limits: vec![NetworkBandwidthLimit {
                host: None,
                port: None,
                bytes_per_second: 1_250_000,
            }],
        };
        let json = serde_json::to_string(&capability).unwrap();
        assert_eq!(
            serde_json::from_str::<NetworkCapability>(&json).unwrap(),
            capability
        );
    }

    #[test]
    fn enforcement_evidence_checks_only_requested_dimensions() {
        let capabilities = CapabilitySet {
            filesystem: vec![FilesystemCapability {
                path: "/workspace".into(),
                access: FilesystemAccess::ReadWrite,
            }],
            network: NetworkCapability::Deny,
            ..CapabilitySet::default()
        };
        let evidence = CapabilityEnforcementEvidence::default()
            .enforced(CapabilityDimension::FilesystemRead, "mount-namespace")
            .enforced(CapabilityDimension::FilesystemWrite, "mount-namespace");

        assert_eq!(
            evidence.missing_dimensions(&capabilities, &ResourceLimits::default()),
            vec![
                CapabilityDimension::Network,
                CapabilityDimension::Subprocess
            ]
        );
    }

    #[test]
    fn subprocess_deny_requires_evidence_but_explicit_allow_does_not() {
        let denied = CapabilitySet::default();
        assert!(
            requested_enforcement_dimensions(&denied, &ResourceLimits::default())
                .contains(&CapabilityDimension::Subprocess)
        );

        let allowed = CapabilitySet {
            allow_subprocess: true,
            ..CapabilitySet::default()
        };
        assert!(
            !requested_enforcement_dimensions(&allowed, &ResourceLimits::default())
                .contains(&CapabilityDimension::Subprocess)
        );
    }

    #[test]
    fn executor_descriptor_cannot_claim_observed_enforcement() {
        let descriptor = ExecutorPlan {
            name: "process".into(),
            kind: ExecutorKind::Process,
            isolation: IsolationKind::HostProcess,
            capability_plan: CapabilityEnforcementPlan::default()
                .planned(CapabilityDimension::Resources, "posix-rlimit"),
            supports_checkpoint: false,
            supports_migration: false,
        };
        let mut json = serde_json::to_value(descriptor).unwrap();
        assert_eq!(
            json["capability_plan"]["dimensions"]["resources"]["level"],
            "planned"
        );
        json["capability_plan"]["dimensions"]["resources"]["level"] = "enforced".into();
        assert!(serde_json::from_value::<ExecutorPlan>(json).is_err());
    }
}
