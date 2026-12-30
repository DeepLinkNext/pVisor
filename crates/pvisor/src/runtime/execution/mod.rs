//! Execution state, control admission and cancellation.
//!
//! Native effects run outside the state lock. The existing VM transition/idle
//! fences still order those effects; this owner records admission and results.
use crate::util::unix_now_ms;
use anyhow::{Context, ensure};
use pvisor_core::operation::{OperationKind, Value, VmState};
use pvisor_core::{
    ExecutionFailure, ExecutionFailureKind, ExecutionResult, ExecutionState, ExecutionStatus,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

const MAX_PENDING: usize = 32;
const MAX_STATUS_MESSAGE: usize = 1024 * 1024;

/// Bounded execution progress sampled with status.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionProgress {
    /// Accepted controls that have not entered the native exchange.
    pub queued: usize,
    /// Controls awaiting a native result; physical transitions remain serialized.
    pub in_flight: usize,
    /// A dispatched effect or an observation could not be confirmed. Blocks new controls.
    pub outcome_unknown: bool,
}

/// Status and control progress sampled under the same lock.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionSnapshot {
    /// Latest observed state, including confirmed effects during cancellation.
    pub status: ExecutionStatus,
    /// Pending controls and uncertainty sampled under the same lock as `status`.
    pub progress: ExecutionProgress,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ControlOrigin {
    Manual,
    ModelWait,
}

#[derive(Clone, Debug)]
enum Input {
    #[cfg(test)]
    Initialized {
        status: ExecutionStatus,
    },
    Lifecycle {
        state: ExecutionState,
        message: Option<String>,
        at: u64,
    },
    Queued {
        id: String,
        kind: OperationKind,
    },
    Dispatched {
        id: String,
    },
    Succeeded {
        id: String,
        value: Value,
        at: u64,
    },
    Failed {
        id: String,
        effect_unknown: bool,
        state: Option<VmState>,
        at: u64,
    },
    #[cfg(any(feature = "gateway", test))]
    WaitFailed {
        message: String,
        cancelling: bool,
        at: u64,
    },
    Finished {
        state: ExecutionState,
        message: Option<String>,
        at: u64,
    },
}

struct Operation {
    kind: OperationKind,
    dispatched: bool,
}

struct State {
    status: ExecutionStatus,
    pending: BTreeMap<String, Operation>,
    outcome_unknown: bool,
}

impl State {
    fn new(status: ExecutionStatus) -> Self {
        Self {
            status,
            pending: BTreeMap::new(),
            outcome_unknown: false,
        }
    }

    fn snapshot(&self) -> ExecutionSnapshot {
        let in_flight = self
            .pending
            .values()
            .filter(|operation| operation.dispatched)
            .count();
        ExecutionSnapshot {
            status: self.status.clone(),
            progress: ExecutionProgress {
                queued: self.pending.len() - in_flight,
                in_flight,
                outcome_unknown: self.outcome_unknown,
            },
        }
    }

    fn apply(&mut self, input: &Input) -> anyhow::Result<()> {
        if matches!(input, Input::Queued { .. } | Input::Dispatched { .. }) {
            ensure!(
                !self.outcome_unknown,
                "execution outcome requires reconciliation"
            );
            ensure!(
                matches!(
                    self.status.state,
                    ExecutionState::Running | ExecutionState::Suspended
                ),
                "execution is not running or suspended"
            );
        }
        match input {
            #[cfg(test)]
            Input::Initialized { .. } => anyhow::bail!("execution is already initialized"),
            Input::Queued { id, kind } => {
                ensure!(
                    self.status.execution.executor.kind
                        == pvisor_core::ExecutorKind::VirtualMachine,
                    "live VM controls require a VM executor"
                );
                kind.validate()?;
                ensure!(
                    matches!(
                        kind,
                        OperationKind::Pause
                            | OperationKind::Resume
                            | OperationKind::Offload { .. }
                            | OperationKind::Checkpoint { .. }
                            | OperationKind::Suspend { .. }
                    ),
                    "unsupported live VM control primitive"
                );
                ensure!(
                    self.pending.len() < MAX_PENDING,
                    "execution control queue is full"
                );
                ensure!(
                    !id.is_empty() && !self.pending.contains_key(id),
                    "duplicate execution operation"
                );
                self.pending.insert(
                    id.clone(),
                    Operation {
                        kind: kind.clone(),
                        dispatched: false,
                    },
                );
            }
            Input::Dispatched { id } => {
                let operation = self
                    .pending
                    .get_mut(id)
                    .context("execution operation is not queued")?;
                ensure!(
                    !operation.dispatched,
                    "execution operation was already dispatched"
                );
                operation.dispatched = true;
            }
            Input::Succeeded { id, value, at } => {
                let operation = self
                    .pending
                    .get(id)
                    .context("unknown execution operation result")?;
                ensure!(
                    operation.dispatched,
                    "execution operation was not dispatched"
                );
                match (&operation.kind, value) {
                    (
                        OperationKind::Checkpoint { .. } | OperationKind::Suspend { .. },
                        Value::ExecutionCheckpoint { checkpoint },
                    ) => {
                        checkpoint.validate()?;
                        ensure!(
                            checkpoint.source_session_id == self.status.session_id.as_str()
                                && checkpoint.source_execution_id
                                    == self.status.execution.execution_id.as_str(),
                            "checkpoint belongs to another execution"
                        );
                    }
                    (
                        OperationKind::Pause
                        | OperationKind::Resume
                        | OperationKind::Offload { .. },
                        Value::Vm { .. },
                    ) => {}
                    _ => anyhow::bail!("execution result does not match operation"),
                }
                if matches!(
                    self.status.state,
                    ExecutionState::Running | ExecutionState::Suspended
                ) {
                    if matches!(operation.kind, OperationKind::Suspend { .. }) {
                        self.status.state = ExecutionState::Checkpointing;
                        self.status.message =
                            Some("snapshot sealed; waiting for native termination".into());
                    } else if let Value::Vm { state, .. } = value {
                        self.status.state = if *state == VmState::Running {
                            ExecutionState::Running
                        } else {
                            ExecutionState::Suspended
                        };
                        self.status.message = Some(format!("VM {state:?}"));
                    }
                    self.status.updated_at_unix_ms = *at;
                }
                self.pending.remove(id);
            }
            Input::Failed {
                id,
                effect_unknown,
                state,
                at,
            } => {
                ensure!(
                    state.is_none_or(|state| matches!(state, VmState::Running | VmState::Paused)),
                    "invalid rejection state"
                );
                let operation = self
                    .pending
                    .remove(id)
                    .context("unknown execution operation failure")?;
                self.outcome_unknown |= operation.dispatched && *effect_unknown;
                if let Some(state) = state
                    && matches!(
                        self.status.state,
                        ExecutionState::Running | ExecutionState::Suspended
                    )
                {
                    self.status.state = if *state == VmState::Running {
                        ExecutionState::Running
                    } else {
                        ExecutionState::Suspended
                    };
                    self.status.updated_at_unix_ms = *at;
                    self.status.message = Some(format!("VM control rejected; VM {state:?}"));
                }
            }
            Input::Lifecycle { state, message, at } => {
                ensure!(
                    !state.is_terminal(),
                    "terminal state requires completion ownership"
                );
                ensure!(
                    matches!(
                        state,
                        ExecutionState::Starting
                            | ExecutionState::Running
                            | ExecutionState::Cancelling
                    ),
                    "lifecycle cannot change native VM state"
                );
                // Late startup notifications remain facts, but cannot undo a
                // native pause, cancellation or terminal publication.
                let advances = match state {
                    ExecutionState::Starting => {
                        matches!(
                            self.status.state,
                            ExecutionState::Created | ExecutionState::Starting
                        )
                    }
                    ExecutionState::Running => matches!(
                        self.status.state,
                        ExecutionState::Created
                            | ExecutionState::Starting
                            | ExecutionState::Running
                    ),
                    ExecutionState::Cancelling => !self.status.state.is_terminal(),
                    _ => false,
                };
                if advances {
                    self.status.state = *state;
                    self.status.message = message
                        .as_ref()
                        .filter(|message| message.len() < MAX_STATUS_MESSAGE)
                        .cloned();
                    self.status.updated_at_unix_ms = *at;
                    if matches!(state, ExecutionState::Starting | ExecutionState::Running)
                        && self.status.execution.started_at_unix_ms.is_none()
                    {
                        self.status.execution.started_at_unix_ms = Some(*at);
                    }
                }
                ensure!(
                    message
                        .as_ref()
                        .is_none_or(|s| s.len() < MAX_STATUS_MESSAGE),
                    "execution message too large"
                );
            }
            #[cfg(any(feature = "gateway", test))]
            Input::WaitFailed {
                message,
                cancelling,
                at,
            } => {
                if *cancelling {
                    self.apply(&Input::Lifecycle {
                        state: ExecutionState::Cancelling,
                        message: Some(message.clone()),
                        at: *at,
                    })?;
                }
            }
            Input::Finished { state, message, at } => {
                ensure!(state.is_terminal(), "completion must be terminal");
                if !self.status.state.is_terminal() {
                    self.status.state = *state;
                    self.status.message = message.clone();
                    self.status.updated_at_unix_ms = *at;
                    self.status.execution.finished_at_unix_ms = Some(*at);
                }
            }
        }
        Ok(())
    }
}

struct Owner {
    state: State,
    #[cfg(test)]
    inputs: Vec<Input>,
}

/// Execution-local owner for status, cancellation and native controls.
/// Clones share one state projection and the same native transition fence. Accepted
/// controls continue after a dropped waiter while the Tokio runtime remains alive.
/// Terminal publication follows resource teardown and completion evidence.
/// Unknown outcomes fence further controls without preventing cancellation.
#[derive(Clone)]
pub struct Execution {
    owner: Arc<Mutex<Owner>>,
    status: watch::Sender<ExecutionSnapshot>,
    vm_control: crate::executor::vm::control::VmControl,
    control_operation: pvisor_core::operation::Operation,
    #[cfg(test)]
    gate: Option<Arc<dyn TestGate>>,
    cancellation: CancellationToken,
    #[cfg(feature = "gateway")]
    pub(crate) wait_coordinator: Option<Arc<super::wait_coordinator::WaitCoordinator>>,
}

#[cfg(test)]
#[async_trait::async_trait]
pub(crate) trait TestGate: Send + Sync {
    async fn reach(&self, phase: &str) -> anyhow::Result<()>;
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestPhases(std::sync::Mutex<Vec<String>>);

#[cfg(test)]
impl TestPhases {
    pub(crate) fn phases(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl TestGate for TestPhases {
    async fn reach(&self, phase: &str) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(phase.to_owned());
        Ok(())
    }
}

impl Execution {
    #[cfg(test)]
    pub(crate) async fn test_boundary(&self, phase: &str) -> anyhow::Result<()> {
        if let Some(gate) = &self.gate {
            gate.reach(phase).await?;
        }
        Ok(())
    }
    pub(crate) fn normalize_result(
        &self,
        spec: &pvisor_core::SessionSpec,
        result: &mut pvisor_core::ExecutionResult,
    ) {
        use pvisor_core::{ExecutionFailure, ExecutionFailureKind, PolicyMode};
        if result.state == ExecutionState::Hibernated
            && let Err(error) = pvisor_core::operation::ExecutionSuspension::from_result(result)
        {
            fail_finalization(
                result,
                format!("invalid native suspension evidence: {error:#}"),
            );
        }
        if !result.state.is_terminal()
            || (result.state == ExecutionState::Completed && result.failure.is_some())
        {
            fail_finalization(
                result,
                "backend returned an inconsistent terminal outcome".into(),
            );
        } else if result.state == ExecutionState::Completed
            && result.exit_code.is_some_and(|code| code != 0)
        {
            result.state = ExecutionState::Failed;
            result.failure = Some(ExecutionFailure {
                kind: ExecutionFailureKind::ProcessExit,
                message: format!("workload exited with code {}", result.exit_code.unwrap()),
                retryable: false,
            });
        }
        // Cancellation leaves installation unknown without changing its terminal meaning.
        if spec.runtime.policy_mode == PolicyMode::Enforce
            && result.state != ExecutionState::Cancelled
        {
            let missing = result
                .executor_observations
                .enforcement
                .missing_dimensions(&spec.capabilities, &spec.runtime.resource_limits);
            if !missing.is_empty() {
                fail_finalization(
                    result,
                    format!(
                        "required controls lack executor observations: {}",
                        missing
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", "),
                    ),
                );
            }
        }
    }

    pub(crate) fn new(
        initial: ExecutionStatus,
        vm_control: crate::executor::vm::control::VmControl,
        control_operation: pvisor_core::operation::Operation,
        #[cfg(test)] gate: Option<Arc<dyn TestGate>>,
        cancellation: CancellationToken,
    ) -> anyhow::Result<Self> {
        #[cfg(test)]
        let inputs = vec![Input::Initialized {
            status: initial.clone(),
        }];
        let state = State::new(initial);
        let (status, _) = watch::channel(state.snapshot());
        Ok(Self {
            owner: Arc::new(Mutex::new(Owner {
                state,
                #[cfg(test)]
                inputs,
            })),
            status,
            vm_control,
            control_operation,
            #[cfg(test)]
            gate,
            cancellation,
            #[cfg(feature = "gateway")]
            wait_coordinator: None,
        })
    }

    /// Subscribe to coherent status and progress. Notifications may coalesce.
    pub fn subscribe(&self) -> watch::Receiver<ExecutionSnapshot> {
        self.status.subscribe()
    }

    /// Read the current projection without waiting for a native control exchange.
    pub fn status(&self) -> ExecutionStatus {
        self.status.borrow().status.clone()
    }

    /// Read the latest coherent projection without waiting for control I/O.
    /// Status, pending counts and uncertainty are published together after each transition.
    pub fn snapshot(&self) -> ExecutionSnapshot {
        self.status.borrow().clone()
    }

    async fn commit(&self, input: Input) -> anyhow::Result<()> {
        let execution = self.clone();
        // A dropped waiter cannot cancel an accepted native result.
        tokio::spawn(async move { execution.commit_owned(input).await }).await?
    }

    async fn commit_owned(&self, input: Input) -> anyhow::Result<()> {
        let mut owner = self.owner.lock().await;
        let result = owner.state.apply(&input);
        if result.is_err() {
            // Rejected admission has no native effect. Lost observations are different.
            owner.state.outcome_unknown |=
                !matches!(input, Input::Queued { .. } | Input::Dispatched { .. });
        } else {
            #[cfg(test)]
            owner.inputs.push(input);
        }
        self.status.send_replace(owner.state.snapshot());
        result
    }

    async fn observe(&self, input: Input) {
        if let Err(error) = self.commit(input).await {
            tracing::warn!(%error, "invalid execution observation");
        }
    }

    async fn transition(&self, state: ExecutionState, message: Option<String>) {
        if !state.is_terminal() {
            self.observe(Input::Lifecycle {
                state,
                message,
                at: crate::unix_now_ms(),
            })
            .await;
            log::debug!(target: "pvisor::execution", "execution.state_changed {state:?}");
        }
    }

    /// Observe executor startup. A late notification cannot undo cancellation or native state.
    pub async fn starting(&self, message: impl Into<Option<String>>) {
        self.transition(ExecutionState::Starting, message.into())
            .await;
    }

    /// Observe that the executor is ready. This does not resume a paused VM.
    pub async fn ready(&self) {
        self.transition(ExecutionState::Running, None).await;
    }

    pub(crate) async fn cancelling(&self) {
        self.transition(
            ExecutionState::Cancelling,
            Some("cancellation requested".into()),
        )
        .await;
    }

    pub(crate) async fn finish(&self, state: ExecutionState, message: Option<String>, at: u64) {
        self.observe(Input::Finished { state, message, at }).await;
    }

    async fn enqueue(&self, kind: OperationKind, origin: ControlOrigin) -> anyhow::Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        tracing::debug!(?origin, command = kind.name(), "queue VM control");
        self.commit(Input::Queued {
            id: id.clone(),
            kind,
        })
        .await?;
        Ok(id)
    }

    async fn mark_dispatched(&self, id: &str) -> anyhow::Result<()> {
        self.commit(Input::Dispatched { id: id.into() }).await
    }

    async fn succeeded(&self, id: &str, value: Value) -> anyhow::Result<()> {
        self.commit(Input::Succeeded {
            id: id.into(),
            value,
            at: crate::unix_now_ms(),
        })
        .await
        .context("invalid VM control result")
    }

    #[cfg(any(feature = "gateway", test))]
    async fn wait_failed(&self, error: &anyhow::Error) {
        let cancelling = {
            let owner = self.owner.lock().await;
            error
                .downcast_ref::<crate::executor::vm::control::ControlFailure>()
                .is_none()
                || owner.state.status.state != ExecutionState::Running
                || owner.state.outcome_unknown
        };
        if cancelling {
            self.cancellation.cancel();
        }
        self.observe(Input::WaitFailed {
            message: error_message(error),
            cancelling,
            at: crate::unix_now_ms(),
        })
        .await;
    }

    async fn control_error(&self, id: &str, error: &anyhow::Error, origin: ControlOrigin) {
        self.failed(id, error).await;
        let owner = self.owner.lock().await;
        if owner.state.outcome_unknown
            || (origin == ControlOrigin::ModelWait
                && owner.state.status.state == ExecutionState::Suspended)
        {
            self.cancellation.cancel();
        }
    }

    async fn failed(&self, id: &str, error: &anyhow::Error) {
        if !self.owner.lock().await.state.pending.contains_key(id) {
            return;
        }
        use crate::executor::vm::control::ControlFailure;
        let failure = error.downcast_ref::<ControlFailure>();
        self.observe(Input::Failed {
            id: id.into(),
            effect_unknown: failure.is_none(),
            state: match failure {
                Some(ControlFailure::Rejected { state, .. }) => Some(*state),
                _ => None,
            },
            at: crate::unix_now_ms(),
        })
        .await;
    }
}

fn error_message(error: &anyhow::Error) -> String {
    let mut message = format!("{error:#}");
    let mut end = message.len().min(1024);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    message.truncate(end);
    message
}

pub(crate) fn fail_finalization(result: &mut ExecutionResult, message: String) {
    result.warnings.push(message.clone());
    result.state = ExecutionState::Failed;
    result.executor_observations.origin = pvisor_core::Origin::Runtime;
    result.finished_at_unix_ms = unix_now_ms();
    result.failure = Some(ExecutionFailure {
        kind: ExecutionFailureKind::Infrastructure,
        message,
        retryable: true,
    });
}

#[cfg(test)]
mod tests;
mod vm;

mod session;
pub(crate) use session::SessionTransition;
pub use session::{Session, SessionKind, SessionState, TaskLaunch, TaskProfile, session_execution};

mod record;
pub use record::ExecutionRecordState;
pub(crate) use record::{project_record, record_state};

mod status;
pub use status::StatusState;
