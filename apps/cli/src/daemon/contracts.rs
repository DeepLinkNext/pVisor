//! Internal sandbox lifecycle and native runtime contracts.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

pub(crate) use super::memory_pool::{PoolConfig, PoolMode};
pub(crate) use crate::daemon::runtime::NativeRuntime;
pub(crate) use crate::daemon::sandbox::Daemon;
use crate::legacy_images::LegacyE2b;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Protocol {
    #[default]
    OpenSandbox,
    E2b,
    // Old records stored resource limits and the negotiated version under `e2b`.
    #[serde(untagged)]
    LegacyE2b(LegacyE2b),
}

impl Protocol {
    pub(crate) fn is_open(&self) -> bool {
        matches!(self, Self::OpenSandbox)
    }

    pub(crate) fn check_limits(&self, cpu: u64, memory: u64) -> Result<()> {
        if let Self::LegacyE2b(old) = self {
            old.validate()?;
            anyhow::ensure!(
                old.cpu_millis == cpu && old.memory_bytes == memory,
                "E2B template resources do not match admission"
            );
        }
        Ok(())
    }
}

/// One admitted launch; validation is required before creating native state.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuntimeSpec {
    /// Canonical lowercase, nonnil sb-UUID; never reuse an admitted ID.
    pub id: String,
    /// Operator-authorized local name or name:tag, never a remote pull request.
    pub image: String,
    /// Guest argv without shell interpolation; omitted for an idle E2B instance.
    pub entrypoint: Vec<String>,
    /// Guest environment overrides; valid POSIX keys, no NUL or reserved control names.
    /// Combined argv/environment encoding must fit 64 KiB; no host env inheritance.
    pub env: BTreeMap<String, String>,
    /// Hard aggregate CPU quota in thousandths of one CPU, not shares/vCPUs.
    pub cpu_millis: u64,
    /// Hard cgroup memory limit, including supervisor/VMM overhead; no swap.
    /// At least 6 MiB, with MiB count fitting u32 and bytes fitting i64.
    pub memory_bytes: u64,
    /// Selects the native E2B adapter on port 49983 instead of OpenSandbox.
    /// Omission preserves existing OpenSandbox identities across restart.
    #[serde(default, alias = "e2b", skip_serializing_if = "Protocol::is_open")]
    pub protocol: Protocol,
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
    /// Explicit compatibility catalog only; never consulted for ordinary images.
    pub legacy_dir: Option<PathBuf>,
    /// Trusted daemon executable implementing the hidden command and VM reentry.
    pub executable: PathBuf,
}

/// One resource class in the native VM warm pool. No image is selected at boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct WarmPoolProfile {
    /// Exact requested CPU quota in millicores.
    pub cpu_millis: u64,
    /// Exact requested hard memory limit in bytes.
    pub memory_bytes: u64,
}

/// Node-wide admission, authentication and durable registry configuration.
pub(crate) struct Config {
    pub e2b: super::sandbox::E2bAdmission,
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
    /// Check the operator's namespace before reserving capacity.
    fn allows_image(&self, name: &str) -> bool {
        pvisor::docker::Store::validate_image_key(name).is_ok()
    }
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
}
