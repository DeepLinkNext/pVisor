//! Internal sandbox and pressure scheduling contracts.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

pub(crate) use super::catalog::{E2bTemplate, PreparedCatalog, PreparedImage, RegistryUpdate};
pub(crate) use super::memory_pool::{PoolConfig, PoolMode};
pub(crate) use crate::daemon::runtime::NativeRuntime;
pub(crate) use crate::daemon::sandbox::Daemon;

/// One admitted launch; validation is required before creating native state.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuntimeSpec {
    /// Canonical lowercase, nonnil sb-UUID; never reuse an admitted ID.
    pub id: String,
    /// Trusted local prepared-image key, 1..128 ASCII alphanumeric/underscore/dot/hyphen bytes; no leading dot.
    pub image: String,
    /// Guest argv without shell interpolation; empty selects the prepared image command.
    pub entrypoint: Vec<String>,
    /// Guest environment overrides; valid POSIX keys, no NUL or reserved control names.
    /// Combined argv/environment encoding must fit 64 KiB; no host env inheritance.
    pub env: BTreeMap<String, String>,
    /// Hard aggregate CPU quota in thousandths of one CPU, not shares/vCPUs.
    pub cpu_millis: u64,
    /// Hard cgroup memory limit, including supervisor/VMM overhead; no swap.
    /// At least 6 MiB, with MiB count fitting u32 and bytes fitting i64.
    pub memory_bytes: u64,
    /// Selects real envd on port 49983 instead of OpenSandbox execd/egress.
    /// Omission preserves existing OpenSandbox identities across restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2b: Option<E2bTemplate>,
}

/// Confirmed live runtime observation; errors are distinct from absence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RuntimeState {
    /// Live VM with confirmed readiness and resource enforcement.
    Running,
    /// Acknowledged pause of the same live VM; resources and TTL remain charged.
    Paused,
    /// Workload terminated; explicit confirmed deletion still releases its reservation.
    Stopped,
    /// Confirmed absence of the owned native instance, never unavailable control.
    Missing,
}

/// Downcastable create failure. Unknown cleanup must retain admission/intent.
#[derive(Debug)]
pub(crate) struct CreateError {
    /// False only with verified absence and no cleanup pending; true retains admission.
    pub requires_reconciliation: bool,
    /// Diagnostic detail; must not contain credentials. Unknown error types also retain capacity.
    pub message: String,
}
/// All paths must be absolute and persist unchanged across daemon restarts.
#[derive(Clone)]
pub(crate) struct NativeRuntimeConfig {
    /// The daemon's private registry/runtime state directory. Construct inside
    /// Daemon::open's factory while Store holds its exclusive daemon.lock.
    pub state_dir: PathBuf,
    /// Durable node owner passed by the locked daemon factory; must match existing state.
    pub owner: String,
    /// Existing delegated cgroup v2 directory with cpu/memory/pids enabled.
    pub cgroup_root: PathBuf,
    /// Trusted local prepared-image repository; no network pull fallback.
    pub images_dir: PathBuf,
    /// Trusted daemon executable implementing the hidden command and VM reentry.
    pub executable: PathBuf,
}

/// One resource class in the native VM warm pool. No image is selected at boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WarmPoolProfile {
    /// Exact requested CPU quota in millicores.
    pub cpu_millis: u64,
    /// Exact requested hard memory limit in bytes.
    pub memory_bytes: u64,
}

/// Pinned OpenSandbox protocol version implemented by the HTTP adapter.
pub(crate) const OPENSANDBOX_VERSION: &str = "1.1.0";
/// Upstream source revision defining the supported OpenSandbox profile.
pub(crate) const OPENSANDBOX_COMMIT: &str = "b1a29cf93a823a95913f7943010febb3f29de05c";

/// Node-wide admission, authentication and durable registry configuration.
pub(crate) struct Config {
    /// Private, current-user-owned durable directory, exclusively locked for this owner.
    pub state_dir: PathBuf,
    /// Lifecycle secret of at least 32 bytes; authenticate ingress and keep records private.
    pub api_key: String,
    /// Externally reachable authority (host:port), without a scheme or path.
    pub public_endpoint: String,
    /// Positive slot budget, including paused, failed and uncertain launches.
    pub max_sandboxes: usize,
    /// Positive aggregate admitted hard CPU quota, in millicores.
    pub cpu_millis: u64,
    /// Positive aggregate admitted hard memory limits; excludes pool and API overhead.
    pub memory_bytes: u64,
    /// Maximum requested TTL, 60 seconds through 365 days; omission requests manual cleanup.
    pub max_timeout_seconds: u64,
}

/// Concurrent backend operations bound to the durable owner supplied at open.
/// Missing means confirmed absence; unavailable IPC must return an error.
/// Calls for different sandbox IDs may overlap. Never reuse an ID or replay a launch.
#[allow(clippy::double_must_use)]
#[async_trait::async_trait]
pub(crate) trait Runtime: Send + Sync {
    /// Check actual host capabilities before admission. Failure prevents service open.
    async fn preflight(&self) -> Result<()>;
    /// Launch once after durable admission; success confirms readiness and enforcement.
    /// Return CreateError with confirmed absence and no pending cleanup to release
    /// capacity; all other failures retain ownership/reservation until deletion is confirmed.
    async fn create(&self, spec: &RuntimeSpec) -> Result<()>;
    /// Authenticate the current instance and observe live state, never cached liveness.
    async fn inspect(&self, id: &str) -> Result<RuntimeState>;
    /// Return acknowledged live state; errors may follow an applied pause.
    async fn pause(&self, id: &str) -> Result<RuntimeState>;
    /// Confirm Running only after readiness/enforcement; errors may follow resume.
    async fn resume(&self, id: &str) -> Result<RuntimeState>;
    /// Fence late launch and tear down the owned instance. The daemon also
    /// requires inspect to confirm Missing before releasing its reservation.
    async fn delete(&self, id: &str) -> Result<()>;
    /// Resolve a live Running instance's authenticated HTTP loopback publication.
    /// Native supports only execd/egress or envd ports; unsupported ports error.
    async fn endpoint(&self, id: &str, port: u16) -> Result<String>;
    /// Read a trusted local E2B template key before admission, without launching.
    /// Unsupported backends must return an explicit error, never a fabricated profile.
    async fn e2b_template(&self, image: &str) -> Result<E2bTemplate>;
}

/// Frozen policy for already bound resident VMs; never changes their hard limits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PressureResidentMemoryAccounting {
    /// Preserve full execution reservations, with optional smaller wait margins.
    #[default]
    Reserved,
    /// After successful Bind, count resident VMs only through measured parent
    /// charge. Startup, native restore and uncertain controls still reserve
    /// capacity. This permits memory overcommit, not guaranteed burst capacity.
    Measured,
}

/// Fixed startup policy; changing it requires draining this instance first.
///
/// Omitted accounting options retain full resident reservations:
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PressureConfig {
    /// Logical memory budget in bytes, including measured non-VM usage.
    pub memory_bytes: u64,
    /// Measured memory high watermark in bytes; must not exceed the budget.
    pub high_bytes: u64,
    /// Stop pressure reclamation at this watermark, strictly below high.
    pub low_bytes: u64,
    /// Maximum offload calls in flight, including uncertain acknowledgements.
    /// Zero disables offload while keeping the same admission/request path.
    pub max_writebacks: usize,
    /// Defaults to Reserved for compatibility. Measured releases startup
    /// top-ups after successful Bind and does not reacquire them for resident
    /// tools. Cannot be combined with waiting_memory_margin_bytes. Requires
    /// fresh cgroup samples, external hard limits and room for workload growth;
    /// it does not guarantee that all guests can fill their configured memory.
    #[serde(default)]
    pub resident_memory_accounting: PressureResidentMemoryAccounting,
    /// In Measured mode, allow a VM leaf with memory.max=max when the node
    /// has a finite hard limit. The reservation sizes admission and restore.
    #[serde(default)]
    pub allow_uncapped_vm: bool,
    /// Reserved-mode opt-in allowance above measured charge for Waiting/Queued VMs
    /// and their in-flight offloads, capped by each VM's full reservation.
    /// Must be positive and no larger than the node budget. None (the default)
    /// preserves full resident reservations in Reserved mode. With Some, the owner must
    /// fence all guest work at Wait and reacquire a full execution permit even
    /// for resident VMs. This is accounting headroom, not a cgroup limit or a
    /// measured UKSM credit; uncooperative/background allocations remain unsafe.
    #[serde(default)]
    pub waiting_memory_margin_bytes: Option<u64>,
    /// Opt-in Linux cgroup reclaim for a budget-blocked native restore in Measured
    /// mode. Defaults false. At most three requests of at most 256 MiB per permit,
    /// with no swap and no accounting credit; grants require a fresh sample.
    #[serde(default)]
    pub recovery_reclaim: bool,
    /// Existing cgroup v2 subtree containing every managed VM and its helpers.
    /// The service reads it; it never installs or changes resource limits.
    pub cgroup_root: PathBuf,
}

/// An existing ordinary OCI execution, not instructions for creating a VM.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PressureBinding {
    /// Existing authenticated Session or ordinary-container host socket.
    pub socket: PathBuf,
    /// Exact owner identity; container launches are never labeled Sessions.
    pub target: PressureTarget,
    /// Private VM subtree below PressureConfig::cgroup_root, including all helpers.
    pub cgroup: PathBuf,
}

/// Native owner protocol selected by its exact identity, without changing startup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum PressureTarget {
    /// Existing Session/Execution HostVm protocol.
    Session(pvisor_core::host_protocol::AgentCtlTarget),
    /// Ordinary `pvisor run --managed-memory` launch generation.
    Container(pvisor::docker::managed::Target),
}

/// Client requests are individually bounded. Poll queued requests instead of
/// holding a tool HTTP request open; tool execution timeout starts after Ready.
/// Tokens are fresh UUIDs chosen by the owner and never reused for another tool.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum PressureRequest {
    /// Queue before ordinary OCI creation. A repeated identical ID is idempotent.
    Reserve {
        #[doc = "Owner-selected execution identity, never reused after release."]
        id: String,
        #[doc = "Full startup allowance in bytes, including helper overhead."]
        memory_bytes: u64,
    },
    /// Bind after admission and normal OCI startup; no image conversion occurs.
    Bind {
        #[doc = "Owner-selected execution identity, never reused after release."]
        id: String,
        #[doc = "Existing owner endpoint and independently bounded VM cgroup."]
        binding: PressureBinding,
    },
    /// Assert no tool/background process can access the VM until the next permit.
    /// Also finishes the previous Ready permit; stale tokens are rejected.
    /// With waiting_memory_margin_bytes configured, relinquishes unused full
    /// execution capacity in Reserved mode. A later Acquire must reserve it
    /// again before Ready. Measured mode already released that top-up at Bind;
    /// Wait still fences guest work and makes the VM eligible for offload.
    Wait {
        #[doc = "Owner-selected execution identity, never reused after release."]
        id: String,
        #[doc = "Owner-selected tool token; Wait may omit it before the first permit."]
        token: Option<String>,
    },
    /// Queue an actual tool request; recovery has priority over new VM creation.
    /// Measured-mode resident requests may pass an Offloading head if all
    /// commitments plus its recovery allowance fit. Native restores remain FIFO;
    /// Restoring/failed controls and missing measurements still fence grants.
    Acquire {
        #[doc = "Owner-selected execution identity, never reused after release."]
        id: String,
        #[doc = "Owner-selected tool token; Wait may omit it before the first permit."]
        token: String,
    },
    /// Release only after externally owned teardown is independently proven.
    /// The service checks the bound cgroup is empty, never kills or deletes it.
    Release {
        #[doc = "Owner-selected execution identity, never reused after release."]
        id: String,
    },
    /// Read current states and the most recent accounting/control error.
    Status {},
}

/// A Ready/Admitted permit is valid only when `error` is None and in this live
/// daemon instance. The cooperative
/// owner must stop sending requests on daemon loss, not create a new scheduler.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PressureSnapshot {
    /// Fresh service lifetime identity; clients must pin it.
    pub instance: String,
    /// Entries retained until proven teardown; finished IDs cannot be reused.
    pub entries: BTreeMap<String, PressureEntry>,
    /// In-flight plus uncertain writeback reservations.
    pub writebacks: usize,
    /// Last valid parent cgroup charge; absent until a complete sample succeeds.
    pub measured_bytes: Option<u64>,
    /// Most recent sampled FIFO native-recovery shortage, not a grant.
    #[serde(default)]
    pub recovery_blocked: Option<PressureRecoveryBlocked>,
    /// Latest bounded reclaim attempt, including errors and in-flight ownership.
    #[serde(default)]
    pub recovery_reclaim: Option<PressureRecoveryReclaim>,
    /// Latest accounting error. Grants stop while measurement is unavailable.
    pub error: Option<String>,
}

/// Public state, with logical reservations rather than claimed physical savings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PressureEntry {
    /// Full startup/restore allowance and per-VM hard-limit ceiling, including
    /// VMM/helper overhead. Reserved mode also retains it for execution. Waiting
    /// states may hold less when PressureConfig::waiting_memory_margin_bytes is set;
    /// this does not change guest capacity or the externally installed hard limit.
    pub memory_bytes: u64,
    /// Current state; only Ready authorizes tool dispatch.
    pub state: PressureState,
    /// The single current request token, if any.
    pub token: Option<String>,
    /// Control failure retained without retry or fabricated cleanup.
    pub error: Option<String>,
}

/// Startup reservations and recovery reservations are distinct from readiness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PressureState {
    /// Waiting for full creation capacity.
    AdmissionQueued,
    /// Owner may start its ordinary OCI VM using this reservation.
    Admitted,
    /// Identity probe in progress; no tool permit or release is allowed yet.
    Binding,
    /// Bound VM; initial startup request or a tool is owned by the caller.
    Active,
    /// Explicit safe model-wait boundary, eligible for pressure reclaim.
    Waiting,
    /// PressureRequest queued for a resident VM; safe to reclaim to unblock the head.
    Queued,
    /// Native writeback in progress; wake cannot interrupt it.
    Offloading,
    /// Acknowledged offload, no tool request pending.
    Offloaded,
    /// Acknowledged offload with a queued request.
    RestoreQueued,
    /// Full memory reserved; native resume is still in progress.
    Restoring,
    /// Resume acknowledged (or VM already resident); owner may dispatch token.
    Ready,
    /// Uncertain control; retains reservations and requires owner cleanup.
    Failed,
    /// Confirmed empty resources; ID remains fenced against reuse.
    Released,
}

/// Response wrapper pins mutations to a live service instance. Status may omit
/// instance; all mutations must echo PressureSnapshot::instance from that same service.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PressureEnvelope {
    /// Expected service instance, mandatory for mutations.
    pub instance: Option<String>,
    /// Requested transition.
    pub request: PressureRequest,
}

/// Sampled native recovery deficit. Invalid when the snapshot has an error.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PressureRecoveryBlocked {
    /// FIFO head execution identity.
    pub id: String,
    /// Existing tool permit identity; recovery never creates a replacement token.
    pub token: String,
    /// Additional measured relief required to grant the full restore allowance.
    pub deficit_bytes: u64,
    /// Whether all native controls and startup reservations have finished and
    /// no safe waiter remains available for offload.
    pub reclaim_eligible: bool,
}

/// Diagnostic only; requested bytes never count as physical memory savings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PressureRecoveryReclaim {
    /// Execution whose recovery caused this attempt.
    pub id: String,
    /// Permit retained across retries.
    pub token: String,
    /// Attempts started for this permit (maximum three).
    pub attempts: u8,
    /// Bytes requested by the most recent attempt (maximum 256 MiB).
    pub requested_bytes: u64,
    /// True until the kernel write finishes; a slow write is never duplicated.
    pub in_flight: bool,
    /// Last write error. EAGAIN may still have reclaimed some memory.
    pub error: Option<String>,
}
